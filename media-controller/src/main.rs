#[cfg(target_os = "linux")]
mod fbdev;
#[cfg(target_os = "linux")]
mod input;
#[cfg(target_os = "linux")]
mod layer;
#[cfg(target_os = "linux")]
mod ota;
mod preview;
mod settings;
#[cfg(target_os = "linux")]
mod verify;

use std::{
    error::Error,
    io::{Error as IoError, ErrorKind},
    path::PathBuf,
    time::{Duration, Instant},
};

use iced_renderer::Renderer;
use iced_runtime::{
    core::{Font, Pixels, Point, event, mouse},
    user_interface,
};
use media_client::{ArtworkFrame, ClientResult, ConnectionConfig, MediaSession, SessionEvent};
use media_controller::app::{
    App, ClockSettings, DamageSet, FrameBuffer, Message, PanelGeometry, SEEK_STEPS, Screen,
    TouchTarget, TransportMode, draw, input_damage, message_damage,
};
use media_protocol::{HostClock, LyricLine, PlayerSnapshot, Repeat, StateSnapshot};
use settings::SavedSettings;
use tokio::io::{AsyncBufReadExt, BufReader};

const USAGE: &str = "usage: tf790-media-controller --preview <empty|playing|offline|players|settings|lyrics|clock|update> <output.ppm> [cover.png] | --fbdev <empty|playing> | --connect <output.ppm> | --watch <output.ppm> | --watch-fbdev | --verify-copy <source> <copy>";
const CONTROL_HELP: &str =
    "commands: toggle, previous, next, shuffle, repeat, lyrics, mute, volume <0-100>, seek <0-100>";

// Local fixture values make the now-playing layout visible without a host connection.
const DEMO_POSITION_US: i64 = 42_000_000;
const DEMO_DURATION_US: i64 = 210_000_000;
const DEMO_VOLUME_PERCENT: u32 = 50;
// Friday, 25 December 2026, 20:26.
const DEMO_TIME_MS: i64 = 1_798_230_360_000;
// Refresh the local playback position twice per second by default.
const DEFAULT_POSITION_INTERVAL_MS: u64 = 500;
// Keep playback-position redraws at or below ten updates per second.
const MIN_POSITION_INTERVAL_MS: u64 = 100;
const POSITION_INTERVAL_ENV: &str = "TF790_POSITION_INTERVAL_MS";
// Turn into a clock when nothing has happened for this long; zero turns that off.
const CLOCK_AFTER_ENV: &str = "TF790_CLOCK_AFTER_MINUTES";
const CLOCK_FORMAT_ENV: &str = "TF790_CLOCK_FORMAT";
// A directory with fonts for scripts that the bundled ones lack.
const FONT_DIR_ENV: &str = "TF790_FONT_DIR";
// Tokio stdin reads cannot be cancelled; allow 100 ms for runtime teardown instead of
// letting an open terminal block SIGTERM after the application's hardware cleanup.
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(100);
// Exit status of --verify-copy; every other failure is 1.
#[cfg(target_os = "linux")]
const COPY_DIFFERS: i32 = 3;

// The other end of a cable answers within milliseconds. Every start without one waits this long.
const CABLE_TIMEOUT: Duration = Duration::from_secs(2);

enum InputUpdate {
    TouchFrame {
        x: u32,
        y: u32,
        pressed: Option<bool>,
    },
    ScreenPowerPressed,
    Error(String),
}

struct ConnectionEndpoints {
    initial: Option<ConnectionConfig>,
    usb: Option<ConnectionConfig>,
    wifi: Option<ConnectionConfig>,
    selected: TransportMode,
}

#[cfg(target_os = "linux")]
struct FramebufferTarget {
    panel: fbdev::Panel,
    renderer: Renderer,
    frame: FrameBuffer,
    cache: user_interface::Cache,
}

enum RenderTarget {
    Ppm(PathBuf),
    #[cfg(target_os = "linux")]
    Framebuffer(Box<FramebufferTarget>),
}

impl ConnectionEndpoints {
    fn from_env(artwork_width: u32, artwork_height: u32) -> Result<Self, IoError> {
        let usb_host = optional_env("TF790_USB_HOST")?;
        let wifi_host = optional_env("TF790_WIFI_HOST")?;
        let transport = optional_env("TF790_TRANSPORT")?.unwrap_or_else(|| "wifi".to_owned());
        let selected = match transport.as_str() {
            "usb" => TransportMode::Usb,
            "wifi" => TransportMode::Wifi,
            _ => return Err(IoError::other("TF790_TRANSPORT must be usb or wifi")),
        };
        let configured_hosts = [usb_host.as_deref(), wifi_host.as_deref()];
        let selected_host = configured_hosts[selected.index()];
        if configured_hosts.iter().any(Option::is_some) && selected_host.is_none() {
            return Err(IoError::other(
                "selected TF790_TRANSPORT has no configured host endpoint",
            ));
        }
        let host = match selected_host {
            Some(host) => host.to_owned(),
            None => optional_env("TF790_HOST")?
                .or(optional_env("MEDIA_HOST")?)
                .ok_or_else(|| {
                    IoError::new(
                        ErrorKind::NotFound,
                        "set TF790_HOST or configure the selected TF790 transport endpoint",
                    )
                })?,
        };
        let mut initial =
            ConnectionConfig::from_env_with_host(&host, artwork_width, artwork_height)
                .map_err(IoError::other)?;
        let mut usb = usb_host
            .as_deref()
            .map(|host| initial.with_host(host).map_err(IoError::other))
            .transpose()?;
        let wifi = wifi_host
            .as_deref()
            .map(|host| initial.with_host(host).map_err(IoError::other))
            .transpose()?;
        // The cable leads to one PC at one address. A search would find it over Wi-Fi instead.
        if let Some(usb) = usb.as_mut() {
            usb.search = false;
            usb.connect_timeout = CABLE_TIMEOUT;
            if selected == TransportMode::Usb {
                initial = usb.clone();
            }
        }

        Ok(Self {
            initial: Some(initial),
            usb,
            wifi,
            selected,
        })
    }

    fn available(&self) -> [bool; 2] {
        [self.usb.is_some(), self.wifi.is_some()]
    }

    fn select(&mut self, transport: TransportMode) -> Option<ConnectionConfig> {
        let config = match transport {
            TransportMode::Usb => self.usb.as_ref(),
            TransportMode::Wifi => self.wifi.as_ref(),
        }?;
        self.selected = transport;
        Some(config.clone())
    }
}

fn optional_env(name: &str) -> Result<Option<String>, IoError> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => Err(IoError::new(
            ErrorKind::InvalidData,
            format!("{name} must be valid UTF-8"),
        )),
    }
}

fn position_interval() -> Result<Duration, IoError> {
    let milliseconds = optional_env(POSITION_INTERVAL_ENV)?
        .map(|value| value.parse::<u64>().map_err(IoError::other))
        .transpose()?
        .unwrap_or(DEFAULT_POSITION_INTERVAL_MS);
    if milliseconds < MIN_POSITION_INTERVAL_MS {
        return Err(IoError::new(
            ErrorKind::InvalidInput,
            format!("{POSITION_INTERVAL_ENV} must be at least {MIN_POSITION_INTERVAL_MS}"),
        ));
    }
    Ok(Duration::from_millis(milliseconds))
}

/// How long to wait before the clock appears; `None` if it never does.
fn clock_after(saved: &SavedSettings) -> Result<Option<Duration>, IoError> {
    if let Some(minutes) = saved.clock_minutes.as_ref().and_then(|s| s.value) {
        return Ok(ClockSettings::timeout(minutes));
    }
    let Some(value) = optional_env(CLOCK_AFTER_ENV)? else {
        return Ok(ClockSettings::default().after);
    };
    let after = value
        .parse::<f64>()
        .ok()
        .and_then(|minutes| Duration::try_from_secs_f64(minutes * 60.0).ok())
        .ok_or_else(|| {
            IoError::new(
                ErrorKind::InvalidInput,
                format!("{CLOCK_AFTER_ENV} must be a number of minutes"),
            )
        })?;
    Ok((!after.is_zero()).then_some(after))
}

fn twelve_hour_clock() -> Result<bool, IoError> {
    match optional_env(CLOCK_FORMAT_ENV)?.as_deref() {
        None | Some("24") => Ok(false),
        Some("12") => Ok(true),
        Some(_) => Err(IoError::new(
            ErrorKind::InvalidInput,
            format!("{CLOCK_FORMAT_ENV} must be 12 or 24"),
        )),
    }
}

impl RenderTarget {
    fn geometry(&self) -> PanelGeometry {
        match self {
            Self::Ppm(_) => {
                PanelGeometry::new(Screen::CANVAS_WIDTH as u32, Screen::CANVAS_HEIGHT as u32)
            }
            #[cfg(target_os = "linux")]
            Self::Framebuffer(target) => target.panel.geometry(),
        }
    }

    fn brightness_percent(&self) -> Option<u32> {
        match self {
            Self::Ppm(_) => None,
            #[cfg(target_os = "linux")]
            Self::Framebuffer(target) => target.panel.brightness_percent(),
        }
    }

    fn set_brightness_percent(&mut self, percent: u32) -> Result<(), IoError> {
        match self {
            Self::Ppm(_) => Ok(()),
            #[cfg(target_os = "linux")]
            Self::Framebuffer(target) => target.panel.set_brightness_percent(percent),
        }
    }

    fn screen_is_off(&self) -> bool {
        match self {
            Self::Ppm(_) => false,
            #[cfg(target_os = "linux")]
            Self::Framebuffer(target) => target.panel.screen_is_off(),
        }
    }

    fn toggle_screen_power(&mut self) -> Result<(), IoError> {
        match self {
            Self::Ppm(_) => Ok(()),
            #[cfg(target_os = "linux")]
            Self::Framebuffer(target) => target.panel.toggle_screen_power(),
        }
    }

    fn touch_target(&self, point: Point) -> TouchTarget {
        match self {
            Self::Ppm(_) => TouchTarget::Local,
            #[cfg(target_os = "linux")]
            Self::Framebuffer(target) => target.frame.touch_target(point),
        }
    }

    fn update(
        &mut self,
        app: &App,
        events: &[event::Event],
        cursor: mouse::Cursor,
    ) -> Vec<Message> {
        match self {
            Self::Ppm(_) => Vec::new(),
            #[cfg(target_os = "linux")]
            Self::Framebuffer(target) => {
                let cache = std::mem::replace(&mut target.cache, user_interface::Cache::new());
                let mut ui = user_interface::UserInterface::build(
                    app.view(),
                    app.geometry().logical_size(),
                    cache,
                    &mut target.renderer,
                );
                let mut clipboard = iced_runtime::core::clipboard::Null;
                let mut messages = Vec::new();
                let _ = ui.update(
                    events,
                    cursor,
                    &mut target.renderer,
                    &mut clipboard,
                    &mut messages,
                );
                target.cache = ui.into_cache();
                messages
            }
        }
    }

    fn render(
        &mut self,
        app: &App,
        cursor: mouse::Cursor,
        damage: DamageSet,
    ) -> Result<(), IoError> {
        if damage.is_empty() || self.screen_is_off() {
            return Ok(());
        }
        match self {
            Self::Ppm(path) => {
                preview::write_ppm(app, path).map_err(|error| IoError::other(error.to_string()))
            }
            #[cfg(target_os = "linux")]
            Self::Framebuffer(target) => {
                let FramebufferTarget {
                    panel,
                    renderer,
                    frame,
                    cache,
                } = target.as_mut();
                let current = std::mem::replace(cache, user_interface::Cache::new());
                *cache = draw(
                    app,
                    current,
                    renderer,
                    frame,
                    &mut |pixels, x0, y0, x1, y1| {
                        panel.blit_screen_region(pixels, x0, y0, x1, y1);
                    },
                    cursor,
                    damage,
                );
                Ok(())
            }
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .init();
    let mut args = std::env::args_os().skip(1);
    let Some(command) = args.next() else {
        return Err(USAGE.into());
    };

    if matches!(command.to_str(), Some("--help" | "-h")) {
        use std::io::Write;
        writeln!(
            std::io::stdout().lock(),
            "{USAGE}\n\n{CONTROL_HELP}\nConfiguration: docs/configuration.md"
        )?;
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    if command.to_str() == Some("--verify-copy") {
        let (Some(source), Some(copy), None) = (args.next(), args.next(), args.next()) else {
            return Err(USAGE.into());
        };
        // The card's script tells a copy that differs from a check that could not be made.
        if let Some(position) = verify::first_difference(source.as_ref(), copy.as_ref())? {
            eprintln!("the copy differs from byte {position} on");
            std::process::exit(COPY_DIFFERS);
        }
        return Ok(());
    }
    let extra_fonts = std::env::var_os(FONT_DIR_ENV).map(PathBuf::from);
    media_controller::app::load_fonts(extra_fonts.as_deref())?;

    match command.to_str() {
        Some("--preview") => {
            let Some(mode) = args.next().and_then(|mode| mode.into_string().ok()) else {
                return Err(USAGE.into());
            };
            let snapshot = fixture_snapshot(&mode)?;
            let Some(output) = args.next() else {
                return Err(USAGE.into());
            };
            let cover = args.next();
            if args.next().is_some() {
                return Err(USAGE.into());
            }
            if cover.is_some() && mode == "empty" {
                return Err(IoError::new(
                    ErrorKind::InvalidInput,
                    "cover artwork requires a player preview",
                )
                .into());
            }
            let mut app = App::new(
                PanelGeometry::new(Screen::CANVAS_WIDTH as u32, Screen::CANVAS_HEIGHT as u32),
                TransportMode::Wifi,
                [true, true],
                DEMO_VOLUME_PERCENT,
                true,
            );
            app.apply_state(snapshot);
            if let Some(cover) = cover {
                let bytes = std::fs::read(&cover).map_err(|error| {
                    IoError::other(format!(
                        "cannot read cover artwork {}: {error}",
                        PathBuf::from(&cover).display()
                    ))
                })?;
                if let Some(key) = app.expected_artwork_key() {
                    app.apply_artwork(&key, Some(&bytes));
                }
            }
            match mode.as_str() {
                "offline" => {
                    app.set_connected(false);
                }
                "update" => {
                    app.set_firmware_screen(Some(media_controller::app::FirmwareScreen::Confirm(
                        "0123456789abcdef".into(),
                    )));
                }
                "players" => {
                    app.handle(Message::PlayerPage(Some(0)));
                }
                "settings" => {
                    app.handle(Message::ToggleSettings);
                    app.set_brightness(70);
                }
                "lyrics" => {
                    app.apply_lyrics(fixture_lyrics());
                    app.handle(Message::ToggleLyrics);
                }
                "clock" => {
                    app = app.with_clock(ClockSettings {
                        after: Some(Duration::ZERO),
                        twelve_hours: false,
                    });
                    app.advance(Instant::now());
                }
                _ => {}
            }
            preview::write_ppm(&app, output)
        }
        #[cfg(target_os = "linux")]
        Some("--fbdev") => {
            let Some(mode) = args.next().and_then(|mode| mode.into_string().ok()) else {
                return Err(USAGE.into());
            };
            if !matches!(mode.as_str(), "empty" | "playing") {
                return Err(USAGE.into());
            }
            let snapshot = fixture_snapshot(&mode)?;
            if args.next().is_some() {
                return Err(USAGE.into());
            }
            let mut app = App::new(
                PanelGeometry::new(Screen::CANVAS_WIDTH as u32, Screen::CANVAS_HEIGHT as u32),
                TransportMode::Wifi,
                [false, false],
                DEMO_VOLUME_PERCENT,
                true,
            );
            app.apply_state(snapshot);
            fbdev::write(&app)?;
            Ok(())
        }
        Some("--connect") => {
            let Some(output) = args.next() else {
                return Err(USAGE.into());
            };
            if args.next().is_some() {
                return Err(USAGE.into());
            }
            render_connected_state(RenderTarget::Ppm(output.into()), None, false)
        }
        Some("--watch") => {
            let Some(output) = args.next() else {
                return Err(USAGE.into());
            };
            if args.next().is_some() {
                return Err(USAGE.into());
            }
            render_connected_state(RenderTarget::Ppm(output.into()), None, true)
        }
        #[cfg(target_os = "linux")]
        Some("--watch-fbdev") => {
            if args.next().is_some() {
                return Err(USAGE.into());
            }
            let panel = fbdev::Panel::open()?;
            let panel_geometry = panel.geometry();
            // Map the entire panel to logical space, including any letterbox margins.
            let logical = panel_geometry.logical_size();
            let input_events = input::start(logical.width as u32, logical.height as u32)?;
            render_connected_state(
                RenderTarget::Framebuffer(Box::new(FramebufferTarget {
                    panel,
                    renderer: Renderer::new(Font::with_name("Fira Sans"), Pixels(28.0)),
                    frame: FrameBuffer::new(panel_geometry),
                    cache: user_interface::Cache::new(),
                })),
                Some(input_events),
                true,
            )
        }
        _ => Err(USAGE.into()),
    }
}

fn fixture_snapshot(mode: &str) -> Result<StateSnapshot, IoError> {
    if mode == "players" {
        let mut state = fixture_snapshot("playing")?;
        state.players = ["firefox", "mpv", "sonora", "spotify", "vlc"]
            .map(|name| format!("org.mpris.MediaPlayer2.{name}"))
            .into();
        return Ok(state);
    }
    let mode = match mode {
        "offline" | "settings" | "lyrics" | "update" => "playing",
        mode => mode,
    };
    match mode {
        "empty" => Ok(StateSnapshot {
            player: None,
            players: Vec::new(),
            volume: DEMO_VOLUME_PERCENT,
            muted: false,
            volume_available: true,
            position_sync: false,
            clock: None,
        }),
        "playing" | "clock" => Ok(StateSnapshot {
            player: Some(PlayerSnapshot {
                id: "org.mpris.MediaPlayer2.sonora".to_owned(),
                status: if mode == "clock" { "Paused" } else { "Playing" }.to_owned(),
                title: "Sample track".to_owned(),
                artist: "Sample artist".to_owned(),
                album: Some("Sample album".to_owned()),
                art_url: Some("preview".to_owned()),
                track_id: Some("example.track".to_owned()),
                duration_us: Some(DEMO_DURATION_US),
                position_us: Some(DEMO_POSITION_US),
                can_seek: true,
                can_next: true,
                can_previous: true,
                shuffle: Some(false),
                repeat: Some(Repeat::Playlist),
            }),
            players: vec![
                "org.mpris.MediaPlayer2.firefox.instance_1_25".to_owned(),
                "org.mpris.MediaPlayer2.sonora".to_owned(),
            ],
            volume: DEMO_VOLUME_PERCENT,
            muted: false,
            volume_available: true,
            position_sync: false,
            clock: Some(HostClock {
                unix_ms: DEMO_TIME_MS,
                utc_offset_s: 0,
            }),
        }),
        _ => Err(IoError::new(ErrorKind::InvalidInput, USAGE)),
    }
}

fn fixture_lyrics() -> Vec<LyricLine> {
    [
        (39_000, "This is the line that is being sung now"),
        (45_000, "The next one is already waiting below it"),
        (51_000, "And another one after that"),
    ]
    .map(|(at_ms, text)| LyricLine {
        at_ms,
        text: text.to_owned(),
    })
    .to_vec()
}

// Apply the remembered level at once, and return the level the panel now has.
fn restore_brightness(target: &mut RenderTarget, saved: &SavedSettings) -> Option<u32> {
    let hardware = target.brightness_percent()?;
    let Some(percent) = saved.brightness.as_ref().and_then(|s| s.value) else {
        return Some(hardware);
    };
    match target.set_brightness_percent(percent) {
        Ok(()) => Some(percent),
        Err(error) => {
            tracing::warn!(%error, "cannot restore the saved brightness");
            Some(hardware)
        }
    }
}

fn render_connected_state(
    mut target: RenderTarget,
    input_events: Option<tokio::sync::mpsc::Receiver<InputUpdate>>,
    watch_updates: bool,
) -> Result<(), Box<dyn Error>> {
    let geometry = target.geometry();
    // Request artwork at the size the panel will actually show it.
    let artwork_size = geometry.artwork_size();
    let (endpoints, configuration_error) = match ConnectionEndpoints::from_env(
        artwork_size,
        artwork_size,
    ) {
        Ok(endpoints) => (endpoints, None),
        Err(error) if watch_updates => {
            tracing::warn!(%error, "connection configuration is invalid; local display controls remain active");
            (
                ConnectionEndpoints {
                    initial: None,
                    usb: None,
                    wifi: None,
                    selected: TransportMode::Wifi,
                },
                Some(error.to_string()),
            )
        }
        Err(error) => return Err(error.into()),
    };
    // A typo in one of these is no reason to leave the unit without a player. A panel says what is
    // wrong until it connects, and in its log.
    let mut configuration_error = configuration_error;
    let mut note = |error: IoError| {
        if !watch_updates {
            return Err(error);
        }
        tracing::warn!(%error, "using the default instead");
        configuration_error.get_or_insert_with(|| error.to_string());
        Ok(())
    };
    let interval = match position_interval() {
        Ok(interval) => interval,
        Err(error) => {
            note(error)?;
            Duration::from_millis(DEFAULT_POSITION_INTERVAL_MS)
        }
    };
    let saved = SavedSettings::load();
    let after = match clock_after(&saved) {
        Ok(after) => after,
        Err(error) => {
            note(error)?;
            ClockSettings::default().after
        }
    };
    let twelve_hours = match twelve_hour_clock() {
        Ok(twelve_hours) => twelve_hours,
        Err(error) => {
            note(error)?;
            false
        }
    };
    let brightness = restore_brightness(&mut target, &saved);
    let mut initial_app = App::new(
        geometry,
        endpoints.selected,
        endpoints.available(),
        brightness.unwrap_or(70),
        brightness.is_some(),
    )
    .with_clock(ClockSettings {
        after,
        twelve_hours,
    });
    initial_app.apply_state(fixture_snapshot("empty")?);
    initial_app.set_connected(false);
    initial_app.set_error(configuration_error);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime
        .block_on(render_connection(
            endpoints,
            target,
            input_events,
            watch_updates,
            initial_app,
            saved,
            interval,
        ))
        .map_err(IoError::other);
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
    result?;
    Ok(())
}

async fn render_connection(
    mut endpoints: ConnectionEndpoints,
    mut target: RenderTarget,
    mut input_events: Option<tokio::sync::mpsc::Receiver<InputUpdate>>,
    watch_updates: bool,
    initial_app: App,
    mut saved: SavedSettings,
    position_interval: Duration,
) -> ClientResult<()> {
    let mut session = endpoints.initial.clone().map(|config| {
        #[cfg(target_os = "linux")]
        if matches!(target, RenderTarget::Framebuffer(_))
            && input_events.is_some()
            && std::env::var("TF790_OTA").as_deref() == Ok("1")
        {
            return MediaSession::updatable(config, ota::snapshot);
        }
        MediaSession::spawn(config)
    });
    let mut input = BufReader::new(tokio::io::stdin()).lines();
    let mut input_open = watch_updates;
    let mut current_app = Some(initial_app);
    // Artwork arrives on its own QUIC stream, so it can precede the state that names it.
    let mut pending_artwork: Option<ArtworkFrame> = None;
    // Whether the link in use has worked since it was last selected.
    let mut link_worked = false;
    // The other link gets its turn without delay, but two dead ones are not tried in a busy loop.
    let mut switch_at_once = true;
    let mut touch: Option<TouchTarget> = None;
    let mut last_point = None;
    let mut brightness_changed = false;
    // The touch that woke the panel must not also press what appears under the finger.
    let mut waking_touch = false;
    let mut cursor = mouse::Cursor::Unavailable;
    let mut last_position_draw = Instant::now();
    let mut position_updates = tokio::time::interval_at(
        tokio::time::Instant::now() + position_interval,
        position_interval,
    );
    position_updates.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);

    if let Some(app) = current_app.as_ref() {
        target.render(app, cursor, DamageSet::full())?;
    }

    loop {
        // Lyrics follow the music, not the slower refresh of the seek bar.
        let next_lyric = current_app
            .as_ref()
            .and_then(|app| app.next_lyric_at(Instant::now()));
        tokio::select! {
            result = &mut shutdown => {
                result?;
                return Ok(());
            }
            event = async {
                match session.as_mut() {
                    Some(session) => session.receive().await,
                    None => std::future::pending().await,
                }
            } => match event {
                Some(SessionEvent::Connecting) => {
                    // Connected is too late: the new cover can arrive before that event.
                    pending_artwork = None;
                    if let Some(app) = current_app.as_mut() {
                        let damage = app.set_connected(false);
                        target.render(app, cursor, damage)?;
                    }
                }
                Some(SessionEvent::Connected) => link_worked = true,
                Some(SessionEvent::State(snapshot)) => {
                    if let Some(app) = current_app.as_mut() {
                        let mut damage = DamageSet::default();
                        if touch.is_some_and(|held| !held.still_valid(app, &snapshot)) {
                            cancel_touch(&mut target, app);
                            touch = None;
                            last_point = None;
                            cursor = mouse::Cursor::Unavailable;
                            damage.merge(input_damage());
                        }
                        damage.merge(app.apply_state(*snapshot));
                        let key = app.expected_artwork_key();
                        // Only drop the cover when the track genuinely has none. Servers may
                        // re-key the same artwork (a volatile source URL), and clearing on every
                        // key change would flash the panel back to the placeholder.
                        let has_art = app
                            .state()
                            .and_then(|state| state.player.as_ref())
                            .is_some_and(|player| {
                                player
                                    .art_url
                                    .as_deref()
                                    .is_some_and(|art| !art.is_empty())
                            });
                        if !has_art && app.artwork_key().is_some() {
                            damage.merge(app.clear_artwork());
                        }
                        if let Some(frame) = pending_artwork
                            .take_if(|frame| Some(&frame.key) == key.as_ref())
                        {
                            damage.merge(app.apply_artwork(&frame.key, Some(&frame.bytes)));
                        }
                        if damage.contains_seek() {
                            last_position_draw = Instant::now();
                        }
                        target.render(app, cursor, damage)?;
                        if !watch_updates {
                            return Ok(());
                        }
                    }
                }
                Some(SessionEvent::Lyrics(lines)) => {
                    if let Some(app) = current_app.as_mut() {
                        let damage = app.apply_lyrics(lines);
                        target.render(app, cursor, damage)?;
                    }
                }
                Some(SessionEvent::Artwork(frame)) => {
                    if let Some(app) = current_app.as_mut() {
                        if app.expected_artwork_key().as_deref() == Some(frame.key.as_str()) {
                            let damage = app.apply_artwork(&frame.key, Some(&frame.bytes));
                            target.render(app, cursor, damage)?;
                        } else {
                            // Hold it until the state that names this artwork arrives.
                            pending_artwork = Some(frame);
                        }
                    }
                }
                Some(SessionEvent::Firmware(update)) => {
                    #[cfg(target_os = "linux")]
                    if let (Some(app), Some(input)) = (current_app.as_mut(), input_events.as_mut()) {
                        if touch.take().is_some() {
                            cancel_touch(&mut target, app);
                        }
                        cursor = mouse::Cursor::Unavailable;
                        last_point = None;
                        waking_touch = false;
                        tokio::select! {
                            result = &mut shutdown => { result?; return Ok(()); }
                            result = ota::prompt(update, app, &mut target, input) => result?,
                        }
                        let mut damage = app.set_firmware_screen(None);
                        damage.merge(app.wake(Instant::now()));
                        target.render(app, cursor, damage)?;
                    }
                    #[cfg(not(target_os = "linux"))]
                    drop(update);
                }
                Some(SessionEvent::Error(error)) => {
                    if let Some(app) = current_app.as_mut() {
                        let damage = app.set_error(Some(error));
                        target.render(app, cursor, damage)?;
                    }
                }
                Some(SessionEvent::Disconnected(reason)) => {
                    pending_artwork = None;
                    if !watch_updates {
                        return Err(IoError::other(reason.unwrap_or_else(|| "host disconnected before sending a state".to_owned())).into());
                    }
                    if let Some(app) = current_app.as_mut() {
                        let mut damage = app.set_connected(false);
                        // An unplugged cable or an absent network must not strand the panel while
                        // the other link works. A link that was just lost gets one more try first.
                        let from = endpoints.selected;
                        let fallback = if std::mem::take(&mut link_worked) {
                            switch_at_once = true;
                            None
                        } else {
                            endpoints.select(from.other())
                        };
                        let reason = match (fallback, session.as_ref()) {
                            (Some(config), Some(session)) => {
                                if switch_at_once {
                                    session.set_config(config);
                                } else {
                                    session.retry_with(config);
                                }
                                switch_at_once = !switch_at_once;
                                damage.merge(app.follow_transport(endpoints.selected));
                                let reason = reason.unwrap_or_else(|| "no connection".to_owned());
                                let (from, to) = (from.name(), endpoints.selected.name());
                                Some(format!("{from}: {reason}. Trying {to}"))
                            }
                            _ => reason,
                        };
                        damage.merge(app.set_error(reason));
                        target.render(app, cursor, damage)?;
                    }
                }
                None => {
                    return Err(IoError::new(
                        ErrorKind::UnexpectedEof,
                        "media session stopped",
                    )
                    .into());
                }
            },
            device_update = async {
                if let Some(receiver) = input_events.as_mut() {
                    receiver.recv().await
                } else {
                    std::future::pending().await
                }
            } => match device_update {
                Some(InputUpdate::TouchFrame { x, y, pressed }) => {
                    if target.screen_is_off() {
                        touch = None;
                        last_point = None;
                        cursor = mouse::Cursor::Unavailable;
                        continue;
                    }
                    if let Some(app) = current_app.as_mut() {
                        if app.is_clock() {
                            waking_touch = true;
                            // The clock may have appeared under a resting finger. That touch is over.
                            if touch.take().is_some() {
                                cancel_touch(&mut target, app);
                            }
                            last_point = None;
                            cursor = mouse::Cursor::Unavailable;
                        }
                        let damage = app.wake(Instant::now());
                        target.render(app, cursor, damage)?;
                    }
                    if waking_touch {
                        waking_touch = pressed != Some(false);
                        continue;
                    }
                    let point = Point::new(x as f32, y as f32);
                    let mut events = Vec::with_capacity(2);
                    if last_point != Some(point) {
                        events.push(event::Event::Mouse(mouse::Event::CursorMoved {
                            position: point,
                        }));
                    }
                    if let Some(next_down) = pressed
                        && next_down != touch.is_some()
                    {
                        events.push(event::Event::Mouse(if next_down {
                            mouse::Event::ButtonPressed(mouse::Button::Left)
                        } else {
                            mouse::Event::ButtonReleased(mouse::Button::Left)
                        }));
                        touch = next_down.then(|| target.touch_target(point));
                    }

                    if !events.is_empty() {
                        let cursor_for_event = mouse::Cursor::Available(point);
                        let mut damage = DamageSet::default();
                        if let Some(app) = current_app.as_mut() {
                            let messages = target.update(app, &events, cursor_for_event);
                            // A slider keeps following a finger that has drifted off it, so its
                            // own damage is needed as well as the widget under the finger.
                            damage.merge(message_damage(&messages));
                            damage.merge(input_damage());
                            for message in messages {
                                if !app.is_connected()
                                    && !matches!(
                                        message,
                                        Message::ToggleSettings
                                            | Message::SelectTransport(_)
                                            | Message::BrightnessChanged(_)
                                            | Message::SetClockMinutes(_)
                                    )
                                {
                                    continue;
                                }
                                if let Message::BrightnessChanged(percent) = message {
                                    if app.brightness_available() {
                                        match target.set_brightness_percent(percent) {
                                            Ok(()) => {
                                                app.set_brightness(percent);
                                                brightness_changed = true;
                                            }
                                            Err(error) => damage.merge(app.set_error(Some(format!("cannot set display brightness: {error}")))),
                                        }
                                    }
                                    continue;
                                }
                                // Preset buttons fire only on release, unlike the brightness slider.
                                if let Message::SetClockMinutes(minutes) = message
                                    && let Some(clock) = saved.clock_minutes.as_mut()
                                    && let Err(error) = clock.save(minutes)
                                {
                                    tracing::warn!(%error, "the clock timeout will not survive a restart");
                                }
                                let command = app.handle(message);
                                if let Some(command) = command
                                    && let Some(session) = session.as_ref()
                                    && let Err(error) = session.send_command(command)
                                {
                                    damage.merge(app.set_error(Some(error.to_string())));
                                }
                            }
                            if let Some(transport) = app.take_pending_transport()
                                && let Some(config) = endpoints.select(transport)
                            {
                                pending_artwork = None;
                                link_worked = false;
                                switch_at_once = true;
                                if let Some(session) = session.as_ref() {
                                    session.set_config(config);
                                }
                            }
                            cursor = if touch.is_some() {
                                mouse::Cursor::Available(point)
                            } else {
                                mouse::Cursor::Unavailable
                            };
                            target.render(app, cursor, damage)?;
                            // One write when the finger lifts, not one for every step of a drag.
                            if touch.is_none()
                                && std::mem::take(&mut brightness_changed)
                                && let Some(brightness) = saved.brightness.as_mut()
                                && let Err(error) = brightness.save(app.brightness_percent())
                            {
                                tracing::warn!(%error, "the brightness will not survive a restart");
                            }
                        }
                        last_point = Some(point);
                    }
                }
                Some(InputUpdate::ScreenPowerPressed) => {
                    if touch.take().is_some()
                        && let Some(app) = current_app.as_mut()
                    {
                        cancel_touch(&mut target, app);
                    }
                    last_point = None;
                    waking_touch = false;
                    cursor = mouse::Cursor::Unavailable;
                    if let Some(app) = current_app.as_mut() {
                        let _ = app.wake(Instant::now());
                    }
                    if let Err(error) = target.toggle_screen_power()
                        && let Some(app) = current_app.as_mut()
                    {
                        app.set_error(Some(format!("cannot toggle screen power: {error}")));
                    }
                    if !target.screen_is_off()
                        && let Some(app) = current_app.as_ref()
                    {
                        target.render(app, cursor, DamageSet::full())?;
                    }
                }
                Some(InputUpdate::Error(error)) => {
                    tracing::warn!(%error, "input device stopped; reopening it");
                    if let Some(app) = current_app.as_mut() {
                        let mut damage = DamageSet::default();
                        // The end of the touch in progress will never be reported.
                        if touch.take().is_some() {
                            cancel_touch(&mut target, app);
                            damage = DamageSet::full();
                        }
                        last_point = None;
                        waking_touch = false;
                        cursor = mouse::Cursor::Unavailable;
                        damage.merge(app.set_error(Some(format!(
                            "input device stopped, reopening it: {error}"
                        ))));
                        target.render(app, cursor, damage)?;
                    }
                }
                None => input_events = None,
            },
            _ = position_updates.tick() => {
                let now = Instant::now();
                if let Some(app) = current_app.as_mut() {
                    let mut damage = app.advance(now);
                    let playing = app
                        .state()
                        .and_then(|state| state.player.as_ref())
                        .is_some_and(|player| {
                            player.status == "Playing"
                                && player
                                    .duration_us
                                    .is_some_and(|duration| app.position_us_at(now) < duration)
                        });
                    if app.is_connected()
                        && playing
                        && now.duration_since(last_position_draw) >= position_interval
                    {
                        damage.merge(media_controller::app::seek_damage());
                        last_position_draw = now;
                    }
                    if !damage.is_empty() {
                        target.render(app, cursor, damage)?;
                    }
                }
            },
            () = async {
                match next_lyric {
                    Some(at) => tokio::time::sleep_until(at.into()).await,
                    None => std::future::pending().await,
                }
            } => {
                if let Some(app) = current_app.as_mut() {
                    let damage = app.advance(Instant::now());
                    target.render(app, cursor, damage)?;
                }
            },
            // Commands on stdin are optional: noise on a serial console must not stop the panel.
            line = input.next_line(), if input_open => match line.unwrap_or_else(|error| {
                tracing::warn!(%error, "stdin commands stopped");
                None
            }) {
                Some(line) if line.trim().is_empty() => {}
                Some(line) => {
                    if let Some(app) = current_app.as_mut() {
                        let messages = match parse_control_messages(&line) {
                            Ok(messages) => messages,
                            Err(error) => {
                                let damage = app.set_error(Some(error.to_string()));
                                target.render(app, cursor, damage)?;
                                continue;
                            }
                        };
                        let mut damage = message_damage(&messages);
                        damage.merge(app.wake(Instant::now()));
                        for message in messages {
                            if let Some(command) = app.handle(message)
                                && let Some(session) = session.as_ref()
                                && let Err(error) = session.send_command(command)
                            {
                                damage.merge(app.set_error(Some(error.to_string())));
                            }
                        }
                        target.render(app, cursor, damage)?;
                    }
                }
                None => input_open = false,
            }
        }
    }
}

// End a touch without acting on it.
fn cancel_touch(target: &mut RenderTarget, app: &mut App) {
    let release = [event::Event::Mouse(mouse::Event::ButtonReleased(
        mouse::Button::Left,
    ))];
    let _ = target.update(app, &release, mouse::Cursor::Unavailable);
    app.cancel_interaction();
}

async fn shutdown_signal() -> Result<(), IoError> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = terminate.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await
    }
}

fn parse_control_messages(line: &str) -> Result<Vec<Message>, IoError> {
    let mut parts = line.split_whitespace();
    let action = parts.next();
    let argument = parts.next();
    let extra_argument = parts.next();

    match (action, argument, extra_argument) {
        (Some("toggle"), None, None) => Ok(vec![Message::PlayPause]),
        (Some("previous"), None, None) => Ok(vec![Message::Previous]),
        (Some("next"), None, None) => Ok(vec![Message::Next]),
        (Some("shuffle"), None, None) => Ok(vec![Message::Shuffle]),
        (Some("repeat"), None, None) => Ok(vec![Message::Repeat]),
        (Some("lyrics"), None, None) => Ok(vec![Message::ToggleLyrics]),
        (Some("mute"), None, None) => Ok(vec![Message::Mute]),
        (Some("volume"), Some(value), None) => {
            let percent = parse_percent(value)?;
            Ok(vec![
                Message::VolumeChanged(percent),
                Message::VolumeReleased,
            ])
        }
        (Some("seek"), Some(value), None) => {
            let percent = parse_percent(value)?;
            Ok(vec![
                Message::SeekChanged(percent * (SEEK_STEPS / 100)),
                Message::SeekReleased,
            ])
        }
        _ => Err(IoError::new(ErrorKind::InvalidInput, CONTROL_HELP)),
    }
}

fn parse_percent(value: &str) -> Result<u32, IoError> {
    let percent = value
        .parse::<u32>()
        .map_err(|_| IoError::new(ErrorKind::InvalidInput, CONTROL_HELP))?;
    if percent > 100 {
        return Err(IoError::new(ErrorKind::InvalidInput, CONTROL_HELP));
    }
    Ok(percent)
}
