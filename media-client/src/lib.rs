use std::{
    env::VarError,
    error::Error,
    io::{Error as IoError, ErrorKind},
    net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs},
    sync::Arc,
};

use media_protocol::{ArtworkHeader, AuthRequest, ClientCommand, ServerMessage};
use quinn::{ClientConfig, Connection, Endpoint, RecvStream, SendStream};
use rustls::{
    CertificateError, DigitallySignedStruct, Error as TlsError, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use serde::Serialize;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, BufReader, Lines};

mod session;

pub use session::{MediaSession, SessionEvent};

pub type ClientResult<T> = Result<T, Box<dyn Error + Send + Sync + 'static>>;

// The media server negotiates this application protocol over TLS.
const ALPN_PROTOCOL: &[u8] = b"tf790-media/2";
// Port zero asks the operating system to allocate an ephemeral local UDP port.
const CLIENT_BIND_PORT: u16 = 0;
const HOST_ENV: &str = "TF790_HOST";
const TOKEN_ENV: &str = "TF790_TOKEN";
const CERTIFICATE_SHA256_ENV: &str = "TF790_QUIC_CERT_SHA256";
const LEGACY_HOST_ENV: &str = "MEDIA_HOST";
const LEGACY_TOKEN_ENV: &str = "MEDIA_TOKEN";
const LEGACY_CERTIFICATE_SHA256_ENV: &str = "MEDIA_CERT_SHA256";
// The target protocol uses a small JSON metadata line before each artwork payload.
const MAX_ARTWORK_HEADER_BYTES: usize = 4096;
// Bound decoded artwork transfer size to the target host's two-megabyte limit.
const MAX_ARTWORK_BYTES: usize = 2_000_000;

#[derive(Clone)]
pub struct ConnectionConfig {
    pub remote_addr: SocketAddr,
    pub server_name: String,
    pub token: String,
    pub certificate_sha256: [u8; 32],
    pub artwork_width: u32,
    pub artwork_height: u32,
}

impl ConnectionConfig {
    pub fn from_env(artwork_width: u32, artwork_height: u32) -> ClientResult<Self> {
        let host = required_env_from(HOST_ENV, LEGACY_HOST_ENV)?;
        Self::from_env_with_host(&host, artwork_width, artwork_height)
    }

    pub fn from_env_with_host(
        host: &str,
        artwork_width: u32,
        artwork_height: u32,
    ) -> ClientResult<Self> {
        let token = required_env_from(TOKEN_ENV, LEGACY_TOKEN_ENV)?;
        if token.is_empty() {
            return Err(
                IoError::new(ErrorKind::InvalidInput, format!("{TOKEN_ENV} is empty")).into(),
            );
        }
        let fingerprint = required_env_from(CERTIFICATE_SHA256_ENV, LEGACY_CERTIFICATE_SHA256_ENV)?;
        let (remote_addr, server_name) = parse_host(host)?;
        let certificate_sha256 = parse_fingerprint(&fingerprint)?;

        Ok(Self {
            remote_addr,
            server_name,
            token,
            certificate_sha256,
            artwork_width,
            artwork_height,
        })
    }

    pub fn with_host(&self, host: &str) -> ClientResult<Self> {
        let (remote_addr, server_name) = parse_host(host)?;
        Ok(Self {
            remote_addr,
            server_name,
            token: self.token.clone(),
            certificate_sha256: self.certificate_sha256,
            artwork_width: self.artwork_width,
            artwork_height: self.artwork_height,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtworkFrame {
    pub key: String,
    pub bytes: Vec<u8>,
}

pub struct ArtworkReceiver {
    connection: Connection,
}

pub struct MediaClient {
    receive: Lines<BufReader<RecvStream>>,
    send: SendStream,
    connection: Connection,
    _endpoint: Endpoint,
}

impl MediaClient {
    pub async fn connect(config: ConnectionConfig) -> ClientResult<Self> {
        let tls_config = pinned_client_config(config.certificate_sha256)?;
        let local_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), CLIENT_BIND_PORT);
        let mut endpoint = Endpoint::client(local_addr)?;
        endpoint.set_default_client_config(tls_config);

        let connection = endpoint
            .connect(config.remote_addr, &config.server_name)?
            .await?;
        let (mut send, receive) = connection.open_bi().await?;
        let auth = AuthRequest::new(config.token, config.artwork_width, config.artwork_height);
        write_json_line(&mut send, &auth).await?;

        Ok(Self {
            receive: BufReader::new(receive).lines(),
            send,
            connection,
            _endpoint: endpoint,
        })
    }

    pub async fn send_command(&mut self, command: &ClientCommand) -> ClientResult<()> {
        write_json_line(&mut self.send, command).await
    }

    pub async fn receive_message(&mut self) -> ClientResult<Option<ServerMessage>> {
        match self.receive.next_line().await? {
            Some(line) => Ok(Some(serde_json::from_str(&line)?)),
            None => Ok(None),
        }
    }

    pub fn artwork_receiver(&self) -> ArtworkReceiver {
        ArtworkReceiver {
            connection: self.connection.clone(),
        }
    }
}

impl ArtworkReceiver {
    pub async fn receive_next(&mut self) -> ClientResult<ArtworkFrame> {
        let stream = self.connection.accept_uni().await?;
        let mut reader = BufReader::new(stream);
        let header_line = read_bounded_line(&mut reader, MAX_ARTWORK_HEADER_BYTES).await?;
        let header_line = header_line.ok_or_else(|| {
            IoError::new(ErrorKind::UnexpectedEof, "artwork stream has no header")
        })?;
        let header_line = std::str::from_utf8(&header_line)?;
        let ArtworkHeader::Artwork { key, length } = serde_json::from_str(header_line)?;
        let length = usize::try_from(length).map_err(|_| {
            IoError::new(
                ErrorKind::InvalidData,
                "artwork length exceeds platform limits",
            )
        })?;
        if length > MAX_ARTWORK_BYTES {
            return Err(IoError::new(ErrorKind::InvalidData, "artwork exceeds size limit").into());
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(length)?;
        bytes.resize(length, 0);
        reader.read_exact(&mut bytes).await?;

        Ok(ArtworkFrame { key, bytes })
    }
}

async fn read_bounded_line<R>(reader: &mut R, max_bytes: usize) -> Result<Option<Vec<u8>>, IoError>
where
    R: AsyncBufRead + Unpin,
{
    let mut line = Vec::new();
    loop {
        let (consumed, terminated) = {
            let available = reader.fill_buf().await?;
            if available.is_empty() {
                if line.is_empty() {
                    return Ok(None);
                }
                return Err(IoError::new(
                    ErrorKind::UnexpectedEof,
                    "artwork header is incomplete",
                ));
            }
            let newline = available.iter().position(|byte| *byte == b'\n');
            let consumed = newline.map_or(available.len(), |index| index + 1);
            if line
                .len()
                .checked_add(consumed)
                .is_none_or(|length| length > max_bytes)
            {
                return Err(IoError::new(
                    ErrorKind::InvalidData,
                    "artwork header exceeds size limit",
                ));
            }
            line.extend_from_slice(&available[..consumed]);
            (consumed, newline.is_some())
        };
        reader.consume(consumed);
        if terminated {
            return Ok(Some(line));
        }
    }
}

fn required_env_from(primary: &str, legacy: &str) -> ClientResult<String> {
    let value = match std::env::var(primary) {
        Ok(value) => value,
        Err(VarError::NotPresent) => match std::env::var(legacy) {
            Ok(value) => value,
            Err(VarError::NotPresent) => {
                return Err(
                    IoError::new(ErrorKind::NotFound, format!("{primary} is not set")).into(),
                );
            }
            Err(VarError::NotUnicode(_)) => {
                return Err(IoError::new(
                    ErrorKind::InvalidData,
                    format!("{legacy} must be valid UTF-8"),
                )
                .into());
            }
        },
        Err(VarError::NotUnicode(_)) => {
            return Err(IoError::new(
                ErrorKind::InvalidData,
                format!("{primary} must be valid UTF-8"),
            )
            .into());
        }
    };
    Ok(value)
}

fn parse_host(value: &str) -> ClientResult<(SocketAddr, String)> {
    let authority = value.strip_prefix("quic://").ok_or_else(|| {
        IoError::new(
            ErrorKind::InvalidInput,
            format!("{HOST_ENV} must use the quic://HOST:PORT form"),
        )
    })?;
    if authority.is_empty()
        || authority.contains('/')
        || authority.contains('?')
        || authority.contains('#')
    {
        return Err(IoError::new(
            ErrorKind::InvalidInput,
            format!("{HOST_ENV} must use the quic://HOST:PORT form"),
        )
        .into());
    }

    let (host, _) = authority.rsplit_once(':').ok_or_else(|| {
        IoError::new(
            ErrorKind::InvalidInput,
            format!("{HOST_ENV} must include a port"),
        )
    })?;
    let server_name = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    if server_name.is_empty() {
        return Err(IoError::new(ErrorKind::InvalidInput, "host name is empty").into());
    }

    let remote_addr = authority
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| IoError::new(ErrorKind::NotFound, "host did not resolve"))?;
    Ok((remote_addr, server_name.to_owned()))
}

fn parse_fingerprint(value: &str) -> ClientResult<[u8; 32]> {
    if value.len() != 64 {
        return Err(IoError::new(
            ErrorKind::InvalidInput,
            format!("{CERTIFICATE_SHA256_ENV} must contain 64 hexadecimal characters"),
        )
        .into());
    }

    let mut fingerprint = [0; 32];
    for (index, pair) in value.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let pair = std::str::from_utf8(pair)?;
        fingerprint[index] = u8::from_str_radix(pair, 16)?;
    }
    Ok(fingerprint)
}

async fn write_json_line<T: Serialize>(stream: &mut SendStream, value: &T) -> ClientResult<()> {
    let mut frame = serde_json::to_vec(value)?;
    frame.push(b'\n');
    stream.write_all(&frame).await?;
    Ok(())
}

fn pinned_client_config(fingerprint: [u8; 32]) -> ClientResult<ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = Arc::new(PinnedCertVerifier {
        fingerprint,
        provider: Arc::clone(&provider),
    });
    let mut tls_config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    tls_config.alpn_protocols = vec![ALPN_PROTOCOL.to_vec()];

    let crypto_config = quinn::crypto::rustls::QuicClientConfig::try_from(tls_config)?;
    Ok(ClientConfig::new(Arc::new(crypto_config)))
}

#[derive(Debug)]
struct PinnedCertVerifier {
    fingerprint: [u8; 32],
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let actual = ring::digest::digest(&ring::digest::SHA256, end_entity.as_ref());
        if actual.as_ref() == self.fingerprint {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(TlsError::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(
            message,
            cert,
            signature,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(
            message,
            cert,
            signature,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
