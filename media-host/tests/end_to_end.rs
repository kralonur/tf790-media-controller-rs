//! Real QUIC and private D-Bus, with a mock MPRIS player and no desktop/hardware dependencies.

use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader},
    net::{SocketAddr, UdpSocket},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    time::{Duration, Instant},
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
        // Stop the panel and host before taking their private session bus away.
        for child in self.children.iter_mut().rev() {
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
    position: Arc<AtomicI64>,
    art_url: Arc<Mutex<String>>,
    // Own a bus name but never answer, like a player stopped with Ctrl-Z.
    frozen: bool,
    artist: &'static str,
    // Where the music is, and so its lyrics.
    url: Arc<Mutex<String>>,
    shuffle: bool,
    repeat: String,
    // Report the options above, but take no commands.
    read_only: bool,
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
        self.position.store(position, Ordering::Relaxed);
    }
    #[zbus(property)]
    async fn playback_status(&self) -> &str {
        if self.frozen {
            std::future::pending::<()>().await;
        }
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
        let mut metadata = HashMap::from([
            ("xesam:title".into(), zbus::Str::from("Test track").into()),
            ("mpris:trackid".into(), track_id),
            ("mpris:length".into(), length),
        ]);
        let art_url = self.art_url.lock().expect("no test thread panicked");
        if !art_url.is_empty() {
            metadata.insert(
                "mpris:artUrl".into(),
                zbus::Str::from(art_url.clone()).into(),
            );
        }
        let url = self.url.lock().expect("no test thread panicked");
        if !url.is_empty() {
            metadata.insert("xesam:url".into(), zbus::Str::from(url.clone()).into());
        }
        if !self.artist.is_empty() {
            let artists = zbus::Variant::from(vec![self.artist]);
            metadata.insert(
                "xesam:artist".into(),
                artists
                    .try_into()
                    .expect("strings hold no file descriptors"),
            );
        }
        metadata
    }
    #[zbus(property)]
    fn shuffle(&self) -> bool {
        self.shuffle
    }
    #[zbus(property)]
    fn set_shuffle(&mut self, enabled: bool) {
        self.shuffle = enabled;
    }
    #[zbus(property)]
    fn loop_status(&self) -> &str {
        &self.repeat
    }
    #[zbus(property)]
    fn set_loop_status(&mut self, status: String) {
        self.repeat = status;
    }
    #[zbus(property)]
    fn can_control(&self) -> bool {
        !self.read_only
    }
    #[zbus(property)]
    fn position(&self) -> i64 {
        self.position.load(Ordering::Relaxed)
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
        host: address.ip().to_string(),
        port: address.port(),
        token: fs::read_to_string(directory.join("token"))?,
        certificate_sha256: digest.as_ref().try_into()?,
        artwork_width: 372,
        artwork_height: 372,
        search: false,
        connect_timeout: media_client::CONNECT_TIMEOUT,
    })
}

// A plain QUIC client, for behaviour the panel's own client never shows.
fn raw_client_config(directory: &Path) -> Result<quinn::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(CertificateDer::from_pem_file(directory.join("cert.pem"))?)?;
    let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])?
    .with_root_certificates(roots)
    .with_no_client_auth();
    tls.alpn_protocols = vec![ALPN_PROTOCOL.to_vec()];
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)?;
    Ok(quinn::ClientConfig::new(Arc::new(crypto)))
}

// Read one cover's header and return its declared length, with the stream left at the image.
fn start_host(directory: &Path, bus: &str, address: SocketAddr) -> Result<Child> {
    start_host_with(directory, bus, address, &[])
}

fn start_host_with(
    directory: &Path,
    bus: &str,
    address: SocketAddr,
    settings: &[(&str, &str)],
) -> Result<Child> {
    start_host_binary(
        Path::new(env!("CARGO_BIN_EXE_media-host")),
        directory,
        bus,
        address,
        settings,
    )
}

fn start_host_binary(
    executable: &Path,
    directory: &Path,
    bus: &str,
    address: SocketAddr,
    settings: &[(&str, &str)],
) -> Result<Child> {
    start_host_command(
        &mut Command::new(executable),
        directory,
        bus,
        address,
        settings,
    )
}

fn start_host_command(
    command: &mut Command,
    directory: &Path,
    bus: &str,
    address: SocketAddr,
    settings: &[(&str, &str)],
) -> Result<Child> {
    // The host would otherwise find the real sound tools, and a test could change how loud the
    // computer it runs on is.
    let silent = directory.join("no-sound");
    fs::create_dir_all(&silent)?;
    for tool in ["wpctl", "pactl"] {
        let tool = silent.join(tool);
        fs::write(&tool, "#!/bin/sh\nexit 1\n")?;
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755))?;
    }
    let path = std::env::var("PATH").unwrap_or_default();
    let mut child = command
        .env_remove("TF790_FETCH_LYRICS")
        .env_remove("TF790_FIND_HOST")
        .env_remove("TF790_TOKEN")
        .env_remove("TF790_QUIC_CERT")
        .env_remove("TF790_QUIC_KEY")
        .env("TF790_CONFIG_DIR", directory)
        .env("DBUS_SESSION_BUS_ADDRESS", bus)
        .env("TF790_BIND", address.to_string())
        .env("TF790_STATE_INTERVAL_MS", "500")
        .env("RUST_LOG", "info")
        .env("PATH", format!("{}:{path}", silent.display()))
        .envs(settings.iter().copied())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .with_context(|| format!("cannot start host {:?}", command.get_program()))?;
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

#[tokio::test]
async fn idle_host_sends_fresh_state_before_the_next_tick() -> Result<()> {
    let directory = std::env::temp_dir().join(format!("tf790-first-state-{}", std::process::id()));
    fs::create_dir(&directory)?;
    let (dbus, bus) = start_bus()?;
    let mut processes = Processes {
        children: vec![dbus],
        directory: directory.clone(),
    };
    let player = TestPlayer::default();
    let playing = Arc::clone(&player.playing);
    let _mock = zbus::connection::Builder::address(bus.as_str())
        .name(PLAYER_ID)
        .serve_at("/org/mpris/MediaPlayer2", player)
        .build()
        .await?;
    let address = UdpSocket::bind("127.0.0.1:0")?.local_addr()?;
    processes.children.push(start_host_with(
        &directory,
        &bus,
        address,
        &[("TF790_STATE_INTERVAL_MS", "30000")],
    )?);
    let config = client_config(&directory, address)?;
    for (active, expected) in [(false, "Paused"), (true, "Playing")] {
        // Let the startup tick or the previous disconnect pass with no panel attached.
        tokio::time::sleep(Duration::from_millis(200)).await;
        // Change the mock silently: no D-Bus signal will request a poll.
        playing.store(active, Ordering::Relaxed);
        let mut client = MediaClient::connect(config.clone())
            .await
            .map_err(|error| anyhow::anyhow!(error.to_string()))?;
        let state = receive_state(&mut client)
            .await
            .context("first state after idle")?;
        assert_eq!(state.player.context("missing player")?.status, expected);
    }
    Ok(())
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
    let config = client_config(&directory, address)?;
    #[cfg(unix)]
    {
        for name in ["token", "key.pem"] {
            assert_eq!(
                fs::metadata(directory.join(name))?.permissions().mode() & 0o777,
                0o600
            );
        }
    }
    let mut silent_endpoint = quinn::Endpoint::client("127.0.0.1:0".parse()?)?;
    silent_endpoint.set_default_client_config(raw_client_config(&directory)?);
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
    let position = Arc::new(AtomicI64::new(42_000_000));
    let _loose = zbus::connection::Builder::address(bus.as_str())
        .name(PLAYER_ID)
        .serve_at(
            "/org/mpris/MediaPlayer2",
            TestPlayer {
                playing: Arc::new(AtomicBool::new(true)),
                loose_types: true,
                can_seek: true,
                position: Arc::clone(&position),
                ..TestPlayer::default()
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
    assert_eq!(position.load(Ordering::Relaxed), 60_000_000);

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

// One player that stopped answering must not slow down the controls of the one on screen.
#[tokio::test]
async fn frozen_player_does_not_delay_controls() -> Result<()> {
    let directory = std::env::temp_dir().join(format!("tf790-e2e-frozen-{}", std::process::id()));
    fs::create_dir(&directory)?;
    let mut processes = Processes {
        children: Vec::new(),
        directory: directory.clone(),
    };
    let (dbus, bus) = start_bus()?;
    processes.children.push(dbus);
    let _frozen = zbus::connection::Builder::address(bus.as_str())
        .name(IDLE_PLAYER_ID)
        .serve_at(
            "/org/mpris/MediaPlayer2",
            TestPlayer {
                frozen: true,
                ..TestPlayer::default()
            },
        )
        .build()
        .await?;
    let _mock = zbus::connection::Builder::address(bus.as_str())
        .name(PLAYER_ID)
        .serve_at("/org/mpris/MediaPlayer2", TestPlayer::default())
        .build()
        .await?;
    let address = UdpSocket::bind("127.0.0.1:0")?.local_addr()?;
    processes
        .children
        .push(start_host(&directory, &bus, address)?);
    let mut client = MediaClient::connect(client_config(&directory, address)?)
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let player = receive_state(&mut client).await?.player;
    assert_eq!(player.map(|player| player.id).as_deref(), Some(PLAYER_ID));

    // Every rejected skip waits for the worker, which is busy for two seconds with each attempt
    // to reach the frozen player.
    let started = Instant::now();
    for _ in 0..6 {
        client
            .send_command(&ClientCommand::Next {
                player_id: PLAYER_ID.into(),
            })
            .await
            .map_err(|error| anyhow::anyhow!(error.to_string()))?;
        timeout(DEADLINE, client.receive_message())
            .await
            .context("command rejection")?
            .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    }
    let waited = started.elapsed();
    assert!(
        waited < Duration::from_secs(5),
        "six commands took {waited:?}"
    );

    // Even the first state after a failed selection must keep the working controls.
    client
        .send_command(&ClientCommand::Select {
            id: IDLE_PLAYER_ID.into(),
        })
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let state = receive_state(&mut client).await?;
    assert_eq!(state.player.context("lost controls")?.id, PLAYER_ID);
    assert_eq!(
        state.players,
        [PLAYER_ID],
        "the frozen player is still offered"
    );
    Ok(())
}

#[tokio::test]
async fn missing_selected_player_falls_back_in_the_same_poll() -> Result<()> {
    let directory = std::env::temp_dir().join(format!("tf790-e2e-fallback-{}", std::process::id()));
    fs::create_dir(&directory)?;
    let mut processes = Processes {
        children: Vec::new(),
        directory: directory.clone(),
    };
    let (dbus, bus) = start_bus()?;
    processes.children.push(dbus);
    let idle = zbus::connection::Builder::address(bus.as_str())
        .name(IDLE_PLAYER_ID)
        .serve_at("/org/mpris/MediaPlayer2", TestPlayer::default())
        .build()
        .await?;
    let _playing = zbus::connection::Builder::address(bus.as_str())
        .name(PLAYER_ID)
        .serve_at(
            "/org/mpris/MediaPlayer2",
            TestPlayer {
                playing: Arc::new(AtomicBool::new(true)),
                ..TestPlayer::default()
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
    let current = |state: StateSnapshot| state.player.map(|player| player.id);
    assert_eq!(
        current(receive_state(&mut client).await?).as_deref(),
        Some(PLAYER_ID)
    );
    client
        .send_command(&ClientCommand::Select {
            id: IDLE_PLAYER_ID.into(),
        })
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    assert_eq!(
        current(receive_state(&mut client).await?).as_deref(),
        Some(IDLE_PLAYER_ID)
    );

    // Keep the bus name so the host discovers the loss at GetAll, not NameOwnerChanged.
    idle.object_server()
        .remove::<TestPlayer, _>("/org/mpris/MediaPlayer2")
        .await?;
    let fallback = receive_state(&mut client).await?;
    assert_eq!(
        fallback.players,
        [PLAYER_ID],
        "the next tap would select the missing player again"
    );
    assert_eq!(current(fallback).as_deref(), Some(PLAYER_ID));
    Ok(())
}

// Reading the volume starts a process, so it must not happen all the time while `pactl` reports the
// changes. Without those reports the panel must still learn about them.
#[tokio::test]
async fn volume_is_read_after_changes_only() -> Result<()> {
    use std::io::Write;
    let directory = std::env::temp_dir().join(format!("tf790-e2e-volume-{}", std::process::id()));
    let tools = directory.join("bin");
    fs::create_dir_all(&tools)?;
    let mut processes = Processes {
        children: Vec::new(),
        directory: directory.clone(),
    };
    let (level, calls, events) = (
        directory.join("level"),
        directory.join("calls"),
        directory.join("events"),
    );
    fs::write(&level, "0.30")?;
    fs::write(&calls, "")?;
    assert!(Command::new("mkfifo").arg(&events).status()?.success());
    for (name, script) in [
        (
            "wpctl",
            format!(
                "echo call >> '{}'\necho \"Volume: $(cat '{}')\"",
                calls.display(),
                level.display()
            ),
        ),
        ("pactl", format!("exec cat '{}'", events.display())),
    ] {
        let path = tools.join(name);
        fs::write(&path, format!("#!/bin/sh\n{script}\n"))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
    }
    let (dbus, bus) = start_bus()?;
    processes.children.push(dbus);
    let _mock = zbus::connection::Builder::address(bus.as_str())
        .name(PLAYER_ID)
        .serve_at("/org/mpris/MediaPlayer2", TestPlayer::default())
        .build()
        .await?;
    let address = UdpSocket::bind("127.0.0.1:0")?.local_addr()?;
    let path = format!(
        "{}:{}",
        tools.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    processes.children.push(start_host_with(
        &directory,
        &bus,
        address,
        &[("PATH", &path)],
    )?);
    let mut reports = fs::OpenOptions::new().write(true).open(&events)?;
    let mut client = MediaClient::connect(client_config(&directory, address)?)
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    assert_eq!(receive_state(&mut client).await?.volume, 30);

    let count = || anyhow::Ok(fs::read_to_string(&calls)?.lines().count());
    tokio::time::sleep(Duration::from_secs(3)).await;
    let before = count()?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(count()?, before, "the volume is still polled");

    fs::write(&level, "0.80")?;
    writeln!(reports, "Event 'change' on sink-input #7")?;
    writeln!(reports, "Event 'change' on sink #55")?;
    let changed = Instant::now();
    assert_eq!(receive_state(&mut client).await?.volume, 80);
    assert!(changed.elapsed() < Duration::from_secs(1));
    // Dragging the PC's own slider reports far more changes than need reading, and the reading must
    // stop when the drag does.
    for _ in 0..500 {
        writeln!(reports, "Event 'change' on sink #55")?;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let after_drag = count()?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(count()?, after_drag, "old changes are still being replayed");

    // The sound server went away, and `pactl` with it.
    drop(reports);
    tokio::time::sleep(Duration::from_secs(1)).await;
    fs::write(&level, "0.10")?;
    assert_eq!(receive_state(&mut client).await?.volume, 10);
    Ok(())
}

// All mDNS and QUIC traffic in this test stays on loopback.
#[tokio::test]
async fn host_is_found_at_another_address() -> Result<()> {
    let directory = std::env::temp_dir().join(format!("tf790-e2e-moved-{}", std::process::id()));
    fs::create_dir(&directory)?;
    let mut processes = Processes {
        children: Vec::new(),
        directory: directory.clone(),
    };
    let (dbus, bus) = start_bus()?;
    processes.children.push(dbus);
    let port = UdpSocket::bind("127.0.0.1:0")?.local_addr()?.port();
    let at = |last| SocketAddr::from(([127, 0, 0, last], port));
    let other = directory.join("other");
    fs::create_dir(&other)?;
    processes.children.push(start_host(&other, &bus, at(3))?);
    let neighbor = UdpSocket::bind(at(5))?;
    neighbor.set_nonblocking(true)?;
    let mut host = start_host(&directory, &bus, at(200))?;
    // Nobody is at the saved address.
    let mut config = client_config(&directory, at(9))?;
    config.search = true;
    let mut session = MediaSession::spawn(config);
    let started = Instant::now();
    wait_session_state(&mut session).await?;
    assert!(started.elapsed() < Duration::from_secs(4));

    assert!(
        Command::new("kill")
            .arg(host.id().to_string())
            .status()?
            .success()
    );
    host.wait()?;
    // A host that ends says so. The panel would otherwise wait for the link to time out.
    let reason = timeout(Duration::from_secs(2), async {
        while let Some(event) = session.receive().await {
            if let SessionEvent::Disconnected(reason) = event {
                return Ok(reason.unwrap_or_default());
            }
        }
        anyhow::bail!("session stopped");
    })
    .await
    .context("the panel was not told that the host has ended")??;
    assert_eq!(reason, "the media host on the PC was stopped");

    // With or without mDNS a failed lookup must not mask a useful diagnostic.
    for (host, search, expected) in [
        ("127.0.0.3", true, "this PC has another certificate"),
        ("no-such-pc.invalid", false, "no PC with the name"),
    ] {
        let mut config = client_config(&directory, at(3))?;
        config.host = host.into();
        config.search = search;
        let mut session = MediaSession::spawn(config);
        let reason = timeout(DEADLINE, async {
            loop {
                if let Some(SessionEvent::Disconnected(reason)) = session.receive().await {
                    return reason.unwrap_or_default();
                }
            }
        })
        .await?;
        assert!(reason.starts_with(expected), "{reason}");
    }
    processes
        .children
        .push(start_host(&directory, &bus, at(100))?);
    wait_session_state(&mut session).await?;
    assert_eq!(
        neighbor.recv_from(&mut [0; 1]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "discovery should not contact unrelated addresses"
    );
    Ok(())
}

// Choosing the other link while the old one fails: the old failure is still in the queue, and must
// not be reported as one of the new link, which would be given up for it.
#[tokio::test]
async fn failure_of_a_replaced_link_is_not_reported() -> Result<()> {
    let silent = UdpSocket::bind("127.0.0.1:0")?;
    let config = |port| ConnectionConfig {
        host: "127.0.0.1".into(),
        port,
        token: "token".into(),
        certificate_sha256: [0; 32],
        artwork_width: 372,
        artwork_height: 372,
        search: false,
        connect_timeout: media_client::CONNECT_TIMEOUT,
    };
    // Nothing can be sent to port zero, so this fails at once.
    let mut session = MediaSession::spawn(config(0));
    tokio::time::sleep(Duration::from_millis(300)).await;
    session.set_config(config(silent.local_addr()?.port()));
    let mut attempts = 0;
    while let Ok(event) = timeout(Duration::from_secs(1), session.receive()).await {
        match event.context("the session stopped")? {
            SessionEvent::Connecting => attempts += 1,
            SessionEvent::Disconnected(reason) => anyhow::bail!("reported {reason:?}"),
            _ => {}
        }
    }
    assert_eq!(attempts, 1);
    Ok(())
}
