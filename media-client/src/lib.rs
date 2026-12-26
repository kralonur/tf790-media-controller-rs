use std::{
    env::{self, VarError},
    error::Error,
    io::{Error as IoError, ErrorKind},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use media_protocol::{
    ArtworkHeader, AuthRequest, ClientCommand, ServerMessage,
    framing::{
        ALPN_PROTOCOL, HOST_STOPPED, JsonReader, MAX_ARTWORK_BYTES, MAX_ARTWORK_HEADER_BYTES,
        write_json,
    },
};
use quinn::{ClientConfig, Connection, ConnectionError, Endpoint, RecvStream, SendStream};
use rustls::{
    AlertDescription, CertificateError, DigitallySignedStruct, Error as TlsError, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use tokio::io::{AsyncReadExt, BufReader};

mod search;
mod session;
mod update;

pub use session::{MediaSession, SessionEvent};
pub use update::FirmwareUpdate;

pub type ClientResult<T> = Result<T, Box<dyn Error + Send + Sync + 'static>>;

// Give up after fifteen seconds without a reply; keep quiet, healthy sessions alive every five. The
// first unanswered keep-alive restarts the timeout, so a broken link is noticed within twenty.
const IDLE_TIMEOUT: Duration = Duration::from_secs(15);
const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(5);
/// Enough for a host on bad Wi-Fi, and for one that has moved to another address.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
// Port zero asks the operating system to allocate an ephemeral local UDP port.
const CLIENT_BIND_PORT: u16 = 0;
const HOST_ENV: &str = "TF790_HOST";
const TOKEN_ENV: &str = "TF790_TOKEN";
const CERTIFICATE_SHA256_ENV: &str = "TF790_QUIC_CERT_SHA256";
const FIND_HOST_ENV: &str = "TF790_FIND_HOST";
const LEGACY_HOST_ENV: &str = "MEDIA_HOST";
const LEGACY_TOKEN_ENV: &str = "MEDIA_TOKEN";
const LEGACY_CERTIFICATE_SHA256_ENV: &str = "MEDIA_CERT_SHA256";

#[derive(Clone)]
pub struct ConnectionConfig {
    pub host: String,
    pub port: u16,
    pub token: String,
    pub certificate_sha256: [u8; 32],
    pub artwork_width: u32,
    pub artwork_height: u32,
    /// Whether to look for the host elsewhere on the network when it is not at this address.
    pub search: bool,
    /// How long to wait for an answer.
    pub connect_timeout: Duration,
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
        let (host, port) = parse_host(host)?;
        let certificate_sha256 = parse_fingerprint(&fingerprint)?;

        Ok(Self {
            host,
            port,
            token,
            certificate_sha256,
            artwork_width,
            artwork_height,
            search: env::var(FIND_HOST_ENV).ok().as_deref() != Some("0"),
            connect_timeout: CONNECT_TIMEOUT,
        })
    }

    pub fn with_host(&self, host: &str) -> ClientResult<Self> {
        let (host, port) = parse_host(host)?;
        Ok(Self {
            host,
            port,
            ..self.clone()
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
    receive: JsonReader<RecvStream>,
    send: SendStream,
    connection: Connection,
    _endpoint: Endpoint,
}

impl MediaClient {
    pub async fn connect(config: ConnectionConfig) -> ClientResult<Self> {
        let mut client = Self::open(config.clone()).await?;
        client.authenticate(config, false).await?;
        Ok(client)
    }

    // Discovery may race several addresses. Only authenticate the winner, or a discarded
    // connection could take the host's one-shot update offer.
    async fn open(config: ConnectionConfig) -> ClientResult<Self> {
        let tls_config = pinned_client_config(config.certificate_sha256)?;
        let remote_addr = resolve(&config.host, config.port).await?;
        let local_ip = if remote_addr.is_ipv6() {
            IpAddr::V6(Ipv6Addr::UNSPECIFIED)
        } else {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        };
        let local_addr = SocketAddr::new(local_ip, CLIENT_BIND_PORT);
        let mut endpoint = Endpoint::client(local_addr)?;
        endpoint.set_default_client_config(tls_config);

        let connection = endpoint
            .connect(remote_addr, &config.host)?
            .await
            .map_err(explain)?;
        let (send, receive) = connection.open_bi().await?;

        Ok(Self {
            receive: JsonReader::new(receive),
            send,
            connection,
            _endpoint: endpoint,
        })
    }

    async fn authenticate(&mut self, config: ConnectionConfig, ota: bool) -> ClientResult<()> {
        let mut auth = AuthRequest::new(config.token, config.artwork_width, config.artwork_height);
        auth.ota = ota;
        write_json(&mut self.send, &auth).await?;
        Ok(())
    }

    pub async fn send_command(&mut self, command: &ClientCommand) -> ClientResult<()> {
        write_json(&mut self.send, command).await?;
        Ok(())
    }

    pub async fn receive_message(&mut self) -> ClientResult<Option<ServerMessage>> {
        Ok(self.receive.receive().await?)
    }

    /// Why the connection has ended, for whoever looks at the panel.
    pub fn ending(&self) -> Option<&'static str> {
        Some(match self.connection.close_reason()? {
            ConnectionError::ApplicationClosed(close) if close.reason == HOST_STOPPED => {
                "the media host on the PC was stopped"
            }
            ConnectionError::ApplicationClosed(_) => "the PC ended the connection",
            _ => "the connection to the PC was lost",
        })
    }

    pub fn artwork_receiver(&self) -> ArtworkReceiver {
        ArtworkReceiver {
            connection: self.connection.clone(),
        }
    }
}

impl Drop for MediaClient {
    fn drop(&mut self) {
        self.connection
            .close(quinn::VarInt::from_u32(0), b"client closed");
    }
}

impl ArtworkReceiver {
    /// Wait for the next intact cover. One that arrives damaged or incomplete is skipped, because
    /// the covers after it are unaffected; an error means that the connection has ended.
    pub async fn receive_next(&mut self) -> ClientResult<ArtworkFrame> {
        loop {
            let stream = self.connection.accept_uni().await?;
            if let Ok(frame) = Self::read(stream).await {
                return Ok(frame);
            }
        }
    }

    async fn read(stream: RecvStream) -> ClientResult<ArtworkFrame> {
        let mut reader = BufReader::new(stream);
        // The server frames the header as a big-endian u32 length followed by the JSON header.
        let header_length = reader.read_u32().await?;
        let header_length = usize::try_from(header_length)
            .map_err(|_| IoError::new(ErrorKind::InvalidData, "artwork header is too large"))?;
        if header_length > MAX_ARTWORK_HEADER_BYTES {
            return Err(
                IoError::new(ErrorKind::InvalidData, "artwork header exceeds size limit").into(),
            );
        }
        let mut header = vec![0; header_length];
        reader.read_exact(&mut header).await?;
        let header = std::str::from_utf8(&header)?;
        let ArtworkHeader::Artwork { key, length } = serde_json::from_str(header)?;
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

fn required_env_from(primary: &str, legacy: &str) -> ClientResult<String> {
    let value = match env::var(primary) {
        Ok(value) => value,
        Err(VarError::NotPresent) => match env::var(legacy) {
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

// Look the name up for every connection attempt: at start-up the panel may not be on the network
// yet, and a PC that got a new address is found again without touching the panel.
// The library's words for this are an error number and the name of a type.
fn explain(error: ConnectionError) -> Box<dyn Error + Send + Sync> {
    // How `PinnedCertVerifier` says no.
    let refused = quinn::TransportErrorCode::crypto(AlertDescription::AccessDenied.into());
    match error {
        ConnectionError::TransportError(error) if error.code == refused => {
            "this PC has another certificate than the one the panel was paired with; build its card again"
                .into()
        }
        error => error.into(),
    }
}

async fn resolve(host: &str, port: u16) -> ClientResult<SocketAddr> {
    let addresses: Vec<_> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|error| {
            IoError::new(
                error.kind(),
                format!("no PC with the name {host} is known on this network"),
            )
        })?
        .collect();
    // The host listens on IPv4 unless it is told otherwise, so that is the address to try.
    addresses
        .iter()
        .find(|address| address.is_ipv4())
        .or(addresses.first())
        .copied()
        .ok_or_else(|| IoError::new(ErrorKind::NotFound, format!("{host} has no address")).into())
}

fn parse_host(value: &str) -> ClientResult<(String, u16)> {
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

    let (host, port) = authority.rsplit_once(':').ok_or_else(|| {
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

    let port = port.parse().map_err(|_| {
        IoError::new(
            ErrorKind::InvalidInput,
            format!("{HOST_ENV} has an invalid port: {port}"),
        )
    })?;
    Ok((server_name.to_owned(), port))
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

fn pinned_client_config(fingerprint: [u8; 32]) -> ClientResult<ClientConfig> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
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
    let mut config = ClientConfig::new(Arc::new(crypto_config));
    let mut transport = quinn::TransportConfig::default();
    transport.max_idle_timeout(Some(IDLE_TIMEOUT.try_into()?));
    transport.keep_alive_interval(Some(KEEP_ALIVE_INTERVAL));
    // The only server-initiated bidirectional stream is an optional update.
    transport.max_concurrent_bidi_streams(1u32.into());
    config.transport_config(Arc::new(transport));
    Ok(config)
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
        let actual = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, end_entity.as_ref());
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
