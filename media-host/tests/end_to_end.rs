//! Real QUIC and private D-Bus, with a mock MPRIS player and no desktop/hardware dependencies.

use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader},
    net::UdpSocket,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use media_client::{ConnectionConfig, MediaClient, MediaSession, SessionEvent};
use media_protocol::{ClientCommand, ServerMessage, StateSnapshot, framing::ALPN_PROTOCOL};
use tokio::time::timeout;
use zbus::zvariant::{ObjectPath, OwnedValue};

// Short deadlines catch wedged authentication/command handling without waiting for QUIC's idle timeout.
const DEADLINE: Duration = Duration::from_secs(8);
const PLAYER_ID: &str = "org.mpris.MediaPlayer2.tf790_test";

struct Processes {
    children: Vec<Child>,
    directory: PathBuf,
}
impl Drop for Processes {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.directory);
    }
}

struct TestPlayer {
    playing: Arc<AtomicBool>,
}
#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl TestPlayer {
    fn pause(&self) {
        self.playing.store(false, Ordering::Relaxed);
    }
    fn play(&self) {
        self.playing.store(true, Ordering::Relaxed);
    }
    #[zbus(property)]
    fn playback_status(&self) -> &str {
        if self.playing.load(Ordering::Relaxed) {
            "Playing"
        } else {
            "Paused"
        }
    }
    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        HashMap::from([
            (
                "xesam:title".into(),
                zbus::zvariant::Str::from("Test track").into(),
            ),
            (
                "mpris:trackid".into(),
                ObjectPath::try_from("/test/track")
                    .expect("static MPRIS fixture path is valid")
                    .into(),
            ),
            ("mpris:length".into(), 210_000_000_i64.into()),
        ])
    }
    #[zbus(property)]
    fn position(&self) -> i64 {
        42_000_000
    }
    #[zbus(property)]
    fn can_seek(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        false
    }
}

fn start_host(directory: &PathBuf, bus: &str, address: std::net::SocketAddr) -> Result<Child> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_media-host"))
        .env_remove("TF790_TOKEN")
        .env_remove("TF790_QUIC_CERT")
        .env_remove("TF790_QUIC_KEY")
        .env("TF790_CONFIG_DIR", directory)
        .env("DBUS_SESSION_BUS_ADDRESS", bus)
        .env("TF790_BIND", address.to_string())
        .env("TF790_STATE_INTERVAL_MS", "500")
        .env("RUST_LOG", "info")
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    let output = child.stdout.take().context("host stdout unavailable")?;
    // The binary announces listening only after credentials and the D-Bus watchers are ready.
    let mut output = BufReader::new(output);
    let mut line = String::new();
    while output.read_line(&mut line)? != 0 {
        if line.contains("listening") {
            child.stdout = Some(output.into_inner());
            return Ok(child);
        }
        line.clear();
    }
    anyhow::bail!("host exited before listening")
}

async fn receive_state(client: &mut MediaClient) -> Result<StateSnapshot> {
    match timeout(DEADLINE, client.receive_message())
        .await?
        .map_err(|error| anyhow::anyhow!(error.to_string()))?
    {
        Some(ServerMessage::State(state)) => Ok(*state),
        other => anyhow::bail!("expected state, received {other:?}"),
    }
}

async fn wait_session_state(session: &mut MediaSession) -> Result<()> {
    timeout(DEADLINE, async {
        while let Some(event) = session.receive().await {
            if matches!(event, SessionEvent::State(_)) {
                return Ok(());
            }
        }
        anyhow::bail!("session stopped");
    })
    .await?
}

// Protect the redesigned boundaries: a silent handshake must not monopolize the host, rejected
// commands must not disconnect, clients must share selection/state, and sessions must reconnect.
#[tokio::test]
async fn concurrent_control_errors_and_reconnection() -> Result<()> {
    let directory = std::env::temp_dir().join(format!("tf790-e2e-{}", std::process::id()));
    fs::create_dir(&directory)?;
    let mut processes = Processes {
        children: Vec::new(),
        directory: directory.clone(),
    };
    let mut dbus = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .spawn()
        .context("install dbus-daemon to run the isolated integration check")?;
    let mut bus = String::new();
    BufReader::new(dbus.stdout.take().context("D-Bus stdout unavailable")?).read_line(&mut bus)?;
    processes.children.push(dbus);
    let bus = bus.trim();
    let playing = Arc::new(AtomicBool::new(false));
    let _mock = zbus::connection::Builder::address(bus)?
        .name(PLAYER_ID)?
        .serve_at("/org/mpris/MediaPlayer2", TestPlayer { playing })?
        .build()
        .await?;
    let address = UdpSocket::bind("127.0.0.1:0")?.local_addr()?;
    processes
        .children
        .push(start_host(&directory, bus, address)?);
    let pem = fs::read(directory.join("cert.pem"))?;
    let certificate = rustls_pemfile::certs(&mut pem.as_slice())
        .next()
        .context("host generated no certificate")??;
    let digest = ring::digest::digest(&ring::digest::SHA256, certificate.as_ref());
    let config = ConnectionConfig {
        remote_addr: address,
        server_name: "tf790-media-host".into(),
        token: fs::read_to_string(directory.join("token"))?,
        certificate_sha256: digest.as_ref().try_into()?,
        artwork_width: 372,
        artwork_height: 372,
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["token", "key.pem"] {
            assert_eq!(
                fs::metadata(directory.join(name))?.permissions().mode() & 0o777,
                0o600
            );
        }
    }
    let mut roots = rustls::RootCertStore::empty();
    roots.add(certificate)?;
    let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])?
    .with_root_certificates(roots)
    .with_no_client_auth();
    tls.alpn_protocols = vec![ALPN_PROTOCOL.to_vec()];
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)?;
    let mut silent_endpoint = quinn::Endpoint::client("127.0.0.1:0".parse()?)?;
    silent_endpoint.set_default_client_config(quinn::ClientConfig::new(Arc::new(crypto)));
    let silent = silent_endpoint
        .connect(address, "tf790-media-host")?
        .await?;
    // Keep this connection open without ever opening the authentication stream.
    let mut first = MediaClient::connect(config.clone())
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let mut second = MediaClient::connect(config.clone())
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let state = receive_state(&mut first)
        .await
        .context("first client initial state")?;
    assert_eq!(
        state.player.as_ref().map(|player| player.title.as_str()),
        Some("Test track")
    );
    receive_state(&mut second)
        .await
        .context("second client initial state")?;
    // Suppress unchanged polling traffic: a paused player must not emit two states per second.
    assert!(
        timeout(Duration::from_millis(1200), first.receive_message())
            .await
            .is_err()
    );
    first
        .send_command(&ClientCommand::Next {
            player_id: PLAYER_ID.into(),
        })
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    assert!(matches!(
        timeout(DEADLINE, first.receive_message())
            .await
            .context("command rejection")?
            .map_err(|error| anyhow::anyhow!(error.to_string()))?,
        Some(ServerMessage::Error { .. })
    ));
    // The same connection must still control the player after its rejected skip.
    first
        .send_command(&ClientCommand::PlayPause {
            player_id: PLAYER_ID.into(),
        })
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    assert_eq!(
        receive_state(&mut first)
            .await
            .context("first client after play")?
            .player
            .map(|player| player.status),
        Some("Playing".into())
    );
    assert_eq!(
        receive_state(&mut second)
            .await
            .context("second client after play")?
            .player
            .map(|player| player.status),
        Some("Playing".into())
    );
    silent.close(quinn::VarInt::from_u32(0), b"test finished");
    drop(first);
    drop(second);
    let mut invalid = config.clone();
    invalid.token.push_str("invalid");
    let mut rejected = MediaClient::connect(invalid)
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    assert!(
        matches!(timeout(DEADLINE, rejected.receive_message()).await.context("invalid token error")?.map_err(|error| anyhow::anyhow!(error.to_string()))?, Some(ServerMessage::Error { message }) if message.contains("unauthorized"))
    );
    drop(rejected);
    let mut session = MediaSession::spawn(config);
    wait_session_state(&mut session)
        .await
        .context("initial session state")?;
    let host = processes
        .children
        .last_mut()
        .context("host process missing")?;
    host.kill()?;
    host.wait()?;
    loop {
        if matches!(
            timeout(Duration::from_secs(20), session.receive()).await?,
            Some(SessionEvent::Disconnected(_))
        ) {
            break;
        }
    }
    processes
        .children
        .push(start_host(&directory, bus, address)?);
    wait_session_state(&mut session)
        .await
        .context("reconnected session state")?;
    drop(session);
    Ok(())
}
