//! The real program with a finger on it: fake devices underneath, and a fake host at the other end.
#![cfg(all(target_os = "linux", target_env = "gnu"))]

use std::{
    error::Error,
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use evdev::{AbsoluteAxisCode, EventType, KeyCode, SynchronizationCode};
use media_protocol::{
    AuthRequest, ClientCommand, HostClock, PlayerSnapshot, Repeat, ServerMessage, StateSnapshot,
    framing::{ALPN_PROTOCOL, JsonReader, write_json},
};
use quinn::{RecvStream, SendStream};
use rustls::pki_types::PrivateKeyDer;
use tokio::time::{sleep, timeout};

type TestResult<T> = Result<T, Box<dyn Error>>;

const DEADLINE: Duration = Duration::from_secs(10);
// Long enough for a wrongly sent command to arrive.
const SILENCE: Duration = Duration::from_millis(700);
const WIDTH: usize = 1600;
const HEIGHT: usize = 600;
// Places on the design canvas.
const CURRENT_PLAYER: (i32, i32) = (112, 43);
const SWITCH_PLAYER: (i32, i32) = (260, 43);
const PLAY: (i32, i32) = (1014, 342);
const SHUFFLE: (i32, i32) = (798, 342);
const VOLUME_START: (i32, i32) = (450, 539);
const VOLUME_END: (i32, i32) = (1100, 539);
const SETTINGS: (i32, i32) = (1470, 540);
const CLOCK_OFF: (i32, i32) = (1228, 363);
const CLOCK_TEN: (i32, i32) = (1444, 363);

struct Panel {
    child: Child,
    directory: PathBuf,
    touch: File,
    power: File,
}

impl Drop for Panel {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn send(device: &mut File, events: &[(EventType, u16, i32)]) -> TestResult<()> {
    let mut bytes = Vec::new();
    let end = (
        EventType::SYNCHRONIZATION,
        SynchronizationCode::SYN_REPORT.0,
        0,
    );
    for (kind, code, value) in events.iter().chain([&end]) {
        // `struct input_event`: a timestamp nobody reads, then type, code and value.
        bytes.extend([0; size_of::<libc::timeval>()]);
        bytes.extend(kind.0.to_ne_bytes());
        bytes.extend(code.to_ne_bytes());
        bytes.extend(value.to_ne_bytes());
    }
    device.write_all(&bytes)?;
    Ok(())
}

impl Panel {
    fn start(directory: PathBuf, host: &str, fingerprint: &str) -> TestResult<Self> {
        let shim = directory.join("fake_panel.so");
        let status = Command::new("cc")
            .args(["-shared", "-fPIC", "-O1", "-Wall", "-Werror", "-o"])
            .arg(&shim)
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_panel.c"))
            .arg("-ldl")
            .status()?;
        assert!(status.success(), "the fake devices do not compile");
        File::create(directory.join("fb0"))?.set_len((WIDTH * HEIGHT * 4 * 2) as u64)?;
        File::create(directory.join("disp"))?;
        let pipe = |name: &str| -> TestResult<File> {
            let path = directory.join(name);
            assert!(Command::new("mkfifo").arg(&path).status()?.success());
            // Reading as well keeps the pipe open while the program is not there.
            Ok(OpenOptions::new().read(true).write(true).open(path)?)
        };
        let (touch, power) = (pipe("touch")?, pipe("pending-power")?);
        let mut command = Command::new(env!("CARGO_BIN_EXE_tf790-media-controller"));
        for name in ["TF790_USB_HOST", "TF790_WIFI_HOST", "TF790_FONT_DIR"] {
            command.env_remove(name);
        }
        let child = command
            .arg("--watch-fbdev")
            .env("LD_PRELOAD", &shim)
            .env("FAKE_PANEL", &directory)
            .env("TF790_INPUT", directory.join("touch"))
            .env("TF790_POWER_INPUT", directory.join("power"))
            .env("TF790_HOST", host)
            .env("TF790_TRANSPORT", "wifi")
            .env("TF790_TOKEN", "token")
            .env("TF790_QUIC_CERT_SHA256", fingerprint)
            .env("TF790_BRIGHTNESS_FILE", directory.join("saved"))
            .env("TF790_CLOCK_FILE", directory.join("clock-minutes"))
            // A little over one second.
            .env("TF790_CLOCK_AFTER_MINUTES", "0.02")
            // Typing mistakes, which must not keep the panel from starting.
            .env("TF790_CLOCK_FORMAT", "12h")
            .env("TF790_POSITION_INTERVAL_MS", "half a second")
            .stdin(Stdio::null())
            .spawn()?;
        Ok(Self {
            child,
            directory,
            touch,
            power,
        })
    }

    fn touch(&mut self, (x, y): (i32, i32), pressed: Option<bool>) -> TestResult<()> {
        let mut events = vec![
            (EventType::ABSOLUTE, AbsoluteAxisCode::ABS_X.0, x),
            (EventType::ABSOLUTE, AbsoluteAxisCode::ABS_Y.0, y),
        ];
        if let Some(pressed) = pressed {
            events.push((EventType::KEY, KeyCode::BTN_TOUCH.0, pressed.into()));
        }
        send(&mut self.touch, &events)
    }

    async fn tap(&mut self, place: (i32, i32)) -> TestResult<()> {
        self.touch(place, Some(true))?;
        sleep(Duration::from_millis(60)).await;
        self.touch(place, Some(false))
    }

    fn press_power(&mut self) -> TestResult<()> {
        for value in [1, 0] {
            send(
                &mut self.power,
                &[(EventType::KEY, KeyCode::KEY_POWER.0, value)],
            )?;
        }
        Ok(())
    }

    fn brightness_log(&self) -> TestResult<Vec<String>> {
        let log = fs::read_to_string(self.directory.join("disp"))?;
        Ok(log.lines().map(str::to_owned).collect())
    }

    // The bottom of the picture holds the volume panel in every view except the clock. The display
    // is scanned transposed and upside down.
    fn bottom(&self) -> TestResult<Vec<u8>> {
        self.sample(500..580)
    }

    fn sample(&self, rows: std::ops::Range<usize>) -> TestResult<Vec<u8>> {
        let bytes = fs::read(self.directory.join("fb0"))?;
        let mut pixels = Vec::new();
        for x in (0..WIDTH).step_by(5) {
            for y in rows.clone().step_by(5) {
                let index = (x * HEIGHT + HEIGHT - 1 - y) * 4;
                pixels.extend_from_slice(&bytes[index..index + 4]);
            }
        }
        Ok(pixels)
    }

    async fn wait_until(
        &self,
        what: &str,
        condition: impl Fn(&Self) -> TestResult<bool>,
    ) -> TestResult<()> {
        let started = Instant::now();
        while !condition(self)? {
            assert!(started.elapsed() < DEADLINE, "never happened: {what}");
            sleep(Duration::from_millis(20)).await;
        }
        Ok(())
    }
}

struct Host {
    send: SendStream,
    commands: JsonReader<RecvStream>,
    player_id: &'static str,
    title: &'static str,
    volume: u32,
}

impl Host {
    async fn show(&mut self, status: &str) -> TestResult<()> {
        self.show_players(status, &[self.player_id]).await
    }

    async fn show_players(&mut self, status: &str, players: &[&str]) -> TestResult<()> {
        let state = StateSnapshot {
            player: Some(PlayerSnapshot {
                id: self.player_id.into(),
                status: status.into(),
                title: self.title.into(),
                artist: "Artist".into(),
                track_id: Some("/track".into()),
                duration_us: Some(200_000_000),
                can_seek: true,
                can_next: true,
                can_previous: true,
                shuffle: Some(false),
                repeat: Some(Repeat::Off),
                ..PlayerSnapshot::default()
            }),
            players: players.iter().map(|id| (*id).to_owned()).collect(),
            volume: self.volume,
            muted: false,
            volume_available: true,
            position_sync: true,
            clock: Some(HostClock {
                unix_ms: 1_798_230_360_000,
                utc_offset_s: 0,
            }),
        };
        Ok(write_json(&mut self.send, &ServerMessage::State(Box::new(state))).await?)
    }

    async fn command(&mut self) -> TestResult<ClientCommand> {
        Ok(timeout(DEADLINE, self.commands.receive())
            .await
            .map_err(|_| "no command arrived")??
            .ok_or("the panel hung up")?)
    }

    async fn assert_silence(&mut self, when: &str) {
        let command = timeout(SILENCE, self.commands.receive::<ClientCommand>()).await;
        assert!(command.is_err(), "{when} sent {command:?}");
    }
}

// Touch, clock, power key and brightness only meet in the program itself, and on the unit there is
// nothing that would report a mistake in how they do.
#[tokio::test]
async fn touch_power_and_clock_work_together() -> TestResult<()> {
    let directory = std::env::temp_dir().join(format!("tf790-touch-{}", std::process::id()));
    fs::create_dir(&directory)?;
    let identity = rcgen::generate_simple_self_signed(vec!["tf790-media-host".to_owned()])?;
    let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])?
    .with_no_client_auth()
    .with_single_cert(
        vec![identity.cert.der().clone()],
        PrivateKeyDer::Pkcs8(identity.signing_key.serialize_der().into()),
    )?;
    tls.alpn_protocols = vec![ALPN_PROTOCOL.to_vec()];
    let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)?;
    let endpoint = quinn::Endpoint::server(
        quinn::ServerConfig::with_crypto(Arc::new(crypto)),
        "127.0.0.1:0".parse()?,
    )?;
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, identity.cert.der());
    let fingerprint: String = digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let mut panel = Panel::start(
        directory,
        &format!("quic://{}", endpoint.local_addr()?),
        &fingerprint,
    )?;
    let connection = timeout(DEADLINE, endpoint.accept())
        .await?
        .ok_or("the endpoint closed")?
        .await?;
    let (send, receive) = connection.accept_bi().await?;
    let mut host = Host {
        send,
        commands: JsonReader::new(receive),
        player_id: "player",
        title: "Title",
        volume: 30,
    };
    timeout(DEADLINE, host.commands.receive::<AuthRequest>())
        .await??
        .ok_or("no authentication")?;
    let offline = panel.bottom()?;
    // While music plays the panel never turns into a clock.
    host.show("Playing").await?;
    panel
        .wait_until("the player appears", |panel| Ok(panel.bottom()? != offline))
        .await?;

    panel.tap(PLAY).await?;
    assert!(matches!(
        host.command().await?,
        ClientCommand::PlayPause { .. }
    ));
    panel.tap(SHUFFLE).await?;
    assert!(matches!(
        host.command().await?,
        ClientCommand::Shuffle { enabled: true, .. }
    ));

    // "Switch to Firefox" wraps from the last player to the first, using the full bus name.
    let header = |panel: &Panel| panel.sample(20..64);
    let single = header(&panel)?;
    let firefox = "org.mpris.MediaPlayer2.firefox.instance_1_25";
    let players = [firefox, "player"];
    host.show_players("Playing", &players).await?;
    panel
        .wait_until("switch appears", |p| Ok(header(p)? != single))
        .await?;
    let two = header(&panel)?;
    panel.tap(SWITCH_PLAYER).await?;
    assert!(matches!(host.command().await?, ClientCommand::Select { id } if id == firefox));
    host.player_id = firefox;
    host.show_players("Playing", &players).await?;
    panel
        .wait_until("Firefox takes over", |p| Ok(header(p)? != two))
        .await?;
    // The current name still works as a shortcut.
    panel.tap(CURRENT_PLAYER).await?;
    assert!(matches!(host.command().await?, ClientCommand::Select { id } if id == "player"));
    host.player_id = "player";
    host.show_players("Playing", &players).await?;
    panel
        .wait_until("switch back", |p| Ok(header(p)? == two))
        .await?;

    // Firefox closes and another player replaces it while the finger is down.
    panel.touch(SWITCH_PLAYER, Some(true))?;
    panel
        .wait_until("switch held", |p| Ok(header(p)? != two))
        .await?;
    let held = header(&panel)?;
    host.show_players("Playing", &["player", "sonora"]).await?;
    panel
        .wait_until("destination replaced", |p| Ok(header(p)? != held))
        .await?;
    panel.touch(SWITCH_PLAYER, Some(false))?;
    host.assert_silence("a press on a vanished player").await;
    panel.tap(SWITCH_PLAYER).await?;
    assert!(matches!(host.command().await?, ClientCommand::Select { id } if id == "sonora"));
    host.show("Playing").await?;
    panel
        .wait_until("switch disappears", |p| Ok(header(p)? == single))
        .await?;
    panel.tap(CURRENT_PLAYER).await?;
    host.assert_silence("a single player").await;

    // With five players a tap opens the menu, not a command to the next player.
    let five = [firefox, "mpv", "player", "spotify", "vlc"];
    host.show_players("Playing", &five).await?;
    panel
        .wait_until("five players", |p| Ok(header(p)? != single))
        .await?;
    let cover = panel.sample(110..170)?;
    panel.tap(SWITCH_PLAYER).await?;
    panel
        .wait_until("player picker", |p| Ok(p.sample(110..170)? != cover))
        .await?;
    panel.tap(PLAY).await?;
    panel
        .wait_until(
            "outside tap dismisses",
            |p| Ok(p.sample(110..170)? == cover),
        )
        .await?;
    host.assert_silence("dismissing the picker over Play").await;
    panel.tap(CURRENT_PLAYER).await?;
    panel.tap((180, 415)).await?;
    assert!(matches!(host.command().await?, ClientCommand::Select { id } if id == "vlc"));

    // With the host's maximum of 50 players the menu opens on the active player's page.
    let previous_header = header(&panel)?;
    let names: Vec<_> = (0..49).map(|n| format!("app{n:02}")).collect();
    let mut many: Vec<_> = names.iter().map(String::as_str).collect();
    many.push("player");
    host.show_players("Playing", &many).await?;
    panel
        .wait_until("50 players", |p| Ok(header(p)? != previous_header))
        .await?;
    panel.tap(SWITCH_PLAYER).await?;
    panel.tap((104, 424)).await?; // previous page
    panel.tap((180, 130)).await?; // first row
    assert!(matches!(host.command().await?, ClientCommand::Select { id } if id == "app40"));
    host.show("Playing").await?;
    panel
        .wait_until("one player left", |p| Ok(header(p)? == single))
        .await?;

    // A skip under a resting finger must end the drag, even if the last motion and the release
    // arrive in the same frame. The player reuses its track ID.
    let seek = panel.sample(425..445)?;
    panel.touch((800, 435), Some(true))?;
    panel
        .wait_until("seek preview", |panel| Ok(panel.sample(425..445)? != seek))
        .await?;
    host.title = "Next title";
    host.show("Playing").await?;
    panel
        .wait_until("the new track starts", |panel| {
            Ok(panel.sample(425..445)? == seek)
        })
        .await?;
    panel.touch((1200, 435), Some(false))?;
    host.assert_silence("a drag on the previous track").await;
    panel.tap((800, 435)).await?;
    assert!(matches!(host.command().await?, ClientCommand::Seek { .. }));

    // Switching players while a button is held must not pause the player taking over.
    let controls = panel.sample(330..355)?;
    panel.touch(PLAY, Some(true))?;
    panel
        .wait_until("play button held", |panel| {
            Ok(panel.sample(330..355)? != controls)
        })
        .await?;
    host.player_id = "other";
    host.show("Playing").await?;
    panel
        .wait_until("button released on player change", |panel| {
            Ok(panel.sample(330..355)? == controls)
        })
        .await?;
    panel.touch(PLAY, Some(false))?;
    host.assert_silence("a press on the previous player").await;

    // A drag is one command, with the value under the finger when it lifts. The volume belongs
    // to the PC, so a change of player must not interrupt it.
    let bottom = panel.bottom()?;
    panel.touch(VOLUME_START, Some(true))?;
    panel
        .wait_until("volume preview", |panel| Ok(panel.bottom()? != bottom))
        .await?;
    let header = panel.sample(20..64)?;
    host.player_id = "player";
    host.show("Playing").await?;
    panel
        .wait_until("the first player returns", |panel| {
            Ok(panel.sample(20..64)? != header)
        })
        .await?;
    for x in (VOLUME_START.0..=VOLUME_END.0).step_by(50) {
        panel.touch((x, VOLUME_START.1), None)?;
        sleep(Duration::from_millis(10)).await;
    }
    panel.touch(VOLUME_END, Some(false))?;
    let ClientCommand::Volume { percent } = host.command().await? else {
        return Err("the drag did not set the volume".into());
    };
    assert!((85..=92).contains(&percent), "{percent}");
    host.assert_silence("the drag").await;

    // The first touch of a sleeping panel only wakes it, even right on a button; the next one counts.
    host.volume = percent;
    host.show("Playing").await?;
    sleep(Duration::from_millis(300)).await;
    let player = panel.bottom()?;
    host.show("Paused").await?;
    panel
        .wait_until("the clock appears", |panel| Ok(panel.bottom()? != player))
        .await?;
    panel.tap(PLAY).await?;
    host.assert_silence("waking the panel").await;
    assert!(panel.bottom()? == player, "the player did not come back");
    panel.tap(PLAY).await?;
    assert!(matches!(
        host.command().await?,
        ClientCommand::PlayPause { .. }
    ));

    // The clock can also appear under a finger that rests on the screen, beside every button. Lifting
    // that finger must not use up the next tap.
    let resting = (700, 60);
    host.show("Paused").await?;
    panel.touch(resting, Some(true))?;
    sleep(Duration::from_millis(200)).await;
    let player = panel.bottom()?;
    panel
        .wait_until("the clock appears again", |panel| {
            Ok(panel.bottom()? != player)
        })
        .await?;
    panel.touch(resting, Some(false))?;
    panel
        .wait_until("the player comes back", |panel| {
            Ok(panel.bottom()? == player)
        })
        .await?;
    panel.tap(PLAY).await?;
    assert!(matches!(
        host.command().await?,
        ClientCommand::PlayPause { .. }
    ));

    // Touch worked without a power key at startup. Publish its pipe only now; the first
    // press stays queued until the panel discovers the new device.
    fs::rename(
        panel.directory.join("pending-power"),
        panel.directory.join("power"),
    )?;

    // With the backlight off, touches do nothing. The power key brings the same level back.
    host.show("Playing").await?;
    panel.press_power()?;
    panel
        .wait_until("the backlight goes out", |panel| {
            Ok(panel.brightness_log()? == ["0"])
        })
        .await?;
    panel.tap(PLAY).await?;
    host.assert_silence("a dark panel").await;
    panel.press_power()?;
    panel
        .wait_until("the backlight comes back", |panel| {
            Ok(panel.brightness_log()? == ["0", "128"])
        })
        .await?;
    panel.tap(PLAY).await?;
    assert!(matches!(
        host.command().await?,
        ClientCommand::PlayPause { .. }
    ));

    // A tap in the settings card must not press the repeat button underneath it.
    panel.tap(SETTINGS).await?;
    panel.tap(CLOCK_OFF).await?;
    let saved = panel.directory.join("clock-minutes");
    panel
        .wait_until("Off is saved", |_| {
            Ok(fs::read_to_string(&saved).is_ok_and(|value| value.trim() == "0"))
        })
        .await?;
    panel.tap(SETTINGS).await?;
    host.assert_silence("turning the screensaver off").await;
    host.show("Paused").await?;
    sleep(Duration::from_secs(2)).await;
    assert!(
        panel.bottom()? == player,
        "Off did not override the short timeout"
    );

    // SAFETY: child.id() is the live process owned by this test; kill uses no pointers.
    assert_eq!(
        unsafe { libc::kill(panel.child.id() as libc::pid_t, libc::SIGTERM) },
        0
    );
    let started = Instant::now();
    let status = loop {
        if let Some(status) = panel.child.try_wait()? {
            break status;
        }
        assert!(started.elapsed() < DEADLINE, "the panel does not stop");
        sleep(Duration::from_millis(20)).await;
    };
    assert!(status.success(), "{status}");

    // A fresh client with only the saved setting and no host must show Off selected.
    let restart = panel.directory.join("restart");
    fs::create_dir(&restart)?;
    fs::rename(&saved, restart.join("clock-minutes"))?;
    let mut offline = Panel::start(restart, "invalid", &fingerprint)?;
    let saved = offline.directory.join("clock-minutes");
    offline
        .wait_until("offline player appears", |p| {
            Ok(p.bottom()?.iter().any(|&v| v != 0))
        })
        .await?;
    let controls = offline.sample(345..380)?;
    // The connection error below the controls moves the bottom bar up.
    offline.tap((1470, 508)).await?;
    offline
        .wait_until("offline settings open", |p| {
            Ok(p.sample(345..380)? != controls)
        })
        .await?;
    let off = offline.sample(345..380)?;
    offline.tap(CLOCK_TEN).await?;
    offline
        .wait_until("ten minutes selected offline", |p| {
            Ok(fs::read_to_string(&saved)?.trim() == "10" && p.sample(345..380)? != off)
        })
        .await?;
    offline.tap(CLOCK_OFF).await?;
    offline
        .wait_until("Off looks the same as at restart", |p| {
            Ok(fs::read_to_string(&saved)?.trim() == "0" && p.sample(345..380)? == off)
        })
        .await?;
    Ok(())
}
