//! Real QUIC and private D-Bus, with a mock MPRIS player and no desktop/hardware dependencies.

use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader},
    net::{SocketAddr, UdpSocket},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use media_client::{ConnectionConfig, MediaClient, MediaSession, SessionEvent};
use media_protocol::{ClientCommand, ServerMessage, StateSnapshot, framing::ALPN_PROTOCOL};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use tokio::time::timeout;
use zbus::{ObjectPath, OwnedVariant};

// Short deadlines catch wedged authentication/command handling without waiting for QUIC's idle timeout.
const DEADLINE: Duration = Duration::from_secs(8);
// The client's 15-second idle timeout restarts on the first keep-alive after the host's last packet,
// up to five seconds later, so noticing a killed host takes up to twenty. Leave a clear margin.
const LINK_LOSS_DEADLINE: Duration = Duration::from_secs(30);
const PLAYER_ID: &str = "org.mpris.MediaPlayer2.tf790_test";
// Sorts before PLAYER_ID, so following players by name alone would prefer it.
const IDLE_PLAYER_ID: &str = "org.mpris.MediaPlayer2.idle_test";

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

#[derive(Default)]
struct TestPlayer {
    playing: Arc<AtomicBool>,
    // Report the unsigned length and plain-string track id that some players use.
    loose_types: bool,
    can_seek: bool,
    seeked_to: Arc<AtomicI64>,
}
#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl TestPlayer {
    fn pause(&self) {
        self.playing.store(false, Ordering::Relaxed);
    }
    fn play(&self) {
        self.playing.store(true, Ordering::Relaxed);
    }
    fn set_position(&self, _track: ObjectPath<'_>, position: i64) {
        self.seeked_to.store(position, Ordering::Relaxed);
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
    fn metadata(&self) -> HashMap<String, OwnedVariant> {
        let (track_id, length) = if self.loose_types {
            (
                zbus::Str::from("/test/track").into(),
                210_000_000_u64.into(),
            )
        } else {
            (
                ObjectPath::try_from("/test/track")
                    .expect("static MPRIS fixture path is valid")
                    .into(),
                210_000_000_i64.into(),
            )
        };
        HashMap::from([
            ("xesam:title".into(), zbus::Str::from("Test track").into()),
            ("mpris:trackid".into(), track_id),
            ("mpris:length".into(), length),
        ])
    }
    #[zbus(property)]
    fn position(&self) -> i64 {
        42_000_000
    }
    #[zbus(property)]
    fn can_seek(&self) -> bool {
        self.can_seek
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

fn start_bus() -> Result<(Child, String)> {
    let mut dbus = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .spawn()
        .context("install dbus-daemon to run the isolated integration check")?;
    let mut address = String::new();
    BufReader::new(dbus.stdout.take().context("D-Bus stdout unavailable")?)
        .read_line(&mut address)?;
    Ok((dbus, address.trim().to_owned()))
}

fn client_config(directory: &Path, address: SocketAddr) -> Result<ConnectionConfig> {
    let certificate = CertificateDer::from_pem_file(directory.join("cert.pem"))?;
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, certificate.as_ref());
    Ok(ConnectionConfig {
        remote_addr: address,
        server_name: "tf790-media-host".into(),
        token: fs::read_to_string(directory.join("token"))?,
        certificate_sha256: digest.as_ref().try_into()?,
        artwork_width: 372,
        artwork_height: 372,
    })
}

fn start_host(directory: &Path, bus: &str, address: SocketAddr) -> Result<Child> {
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
    let (dbus, bus) = start_bus()?;
    processes.children.push(dbus);
    let playing = Arc::new(AtomicBool::new(false));
    let _mock = zbus::connection::Builder::address(bus.as_str())
        .name(PLAYER_ID)
        .serve_at(
            "/org/mpris/MediaPlayer2",
            TestPlayer {
                playing,
                ..TestPlayer::default()
            },
        )
        .build()
        .await?;
    let address = UdpSocket::bind("127.0.0.1:0")?.local_addr()?;
    processes
        .children
        .push(start_host(&directory, &bus, address)?);
    let certificate = CertificateDer::from_pem_file(directory.join("cert.pem"))?;
    let config = client_config(&directory, address)?;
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
        rustls::crypto::aws_lc_rs::default_provider(),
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
            timeout(LINK_LOSS_DEADLINE, session.receive())
                .await
                .context("noticing the killed host")?,
            Some(SessionEvent::Disconnected(_))
        ) {
            break;
        }
    }
    processes
        .children
        .push(start_host(&directory, &bus, address)?);
    wait_session_state(&mut session)
        .await
        .context("reconnected session state")?;
    drop(session);
    Ok(())
}

// Real players bend the MPRIS types, and several of them run at once. Neither may cost the panel
// its seek bar, nor make pausing one player switch the controls to a different, idle one. A lost
// session bus must stop the host rather than leave it serving a dead desktop.
#[tokio::test]
async fn loosely_typed_player_stays_selected_when_paused() -> Result<()> {
    let directory = std::env::temp_dir().join(format!("tf790-e2e-loose-{}", std::process::id()));
    fs::create_dir(&directory)?;
    let mut processes = Processes {
        children: Vec::new(),
        directory: directory.clone(),
    };
    let (dbus, bus) = start_bus()?;
    processes.children.push(dbus);
    let _idle = zbus::connection::Builder::address(bus.as_str())
        .name(IDLE_PLAYER_ID)
        .serve_at("/org/mpris/MediaPlayer2", TestPlayer::default())
        .build()
        .await?;
    let seeked_to = Arc::new(AtomicI64::new(0));
    let _loose = zbus::connection::Builder::address(bus.as_str())
        .name(PLAYER_ID)
        .serve_at(
            "/org/mpris/MediaPlayer2",
            TestPlayer {
                playing: Arc::new(AtomicBool::new(true)),
                loose_types: true,
                can_seek: true,
                seeked_to: Arc::clone(&seeked_to),
            },
        )
        .build()
        .await?;
    let address = UdpSocket::bind("127.0.0.1:0")?.local_addr()?;
    processes
        .children
        .push(start_host(&directory, &bus, address)?);
    let mut client = MediaClient::connect(client_config(&directory, address)?)
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;

    let player = receive_state(&mut client)
        .await?
        .player
        .context("no player was selected")?;
    assert_eq!(player.id, PLAYER_ID);
    assert_eq!(player.duration_us, Some(210_000_000));
    assert_eq!(player.track_id.as_deref(), Some("/test/track"));

    client
        .send_command(&ClientCommand::Seek {
            player_id: PLAYER_ID.into(),
            track_id: "/test/track".into(),
            position_us: 60_000_000,
        })
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    // Any rejection would arrive here as an error message instead of a state.
    receive_state(&mut client).await.context("after seeking")?;
    assert_eq!(seeked_to.load(Ordering::Relaxed), 60_000_000);

    client
        .send_command(&ClientCommand::PlayPause {
            player_id: PLAYER_ID.into(),
        })
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let player = receive_state(&mut client)
        .await
        .context("after pausing")?
        .player
        .context("the paused player disappeared")?;
    assert_eq!(
        (player.id.as_str(), player.status.as_str()),
        (PLAYER_ID, "Paused")
    );

    let [dbus, host] = processes.children.as_mut_slice() else {
        anyhow::bail!("expected the bus and the host");
    };
    dbus.kill()?;
    dbus.wait()?;
    timeout(DEADLINE, async {
        while host.try_wait()?.is_none() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        anyhow::Ok(())
    })
    .await
    .context("the host kept running without a session bus")??;
    Ok(())
}
