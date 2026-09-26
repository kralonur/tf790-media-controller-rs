#[cfg(target_os = "linux")]
mod fbdev;
#[cfg(target_os = "linux")]
mod input;
#[cfg(target_os = "linux")]
mod layer;
mod preview;

use std::{
    error::Error,
    io::{Error as IoError, ErrorKind},
    time::{Duration, Instant},
};

use iced_fbdev_experiment::app::{ARTWORK_SIZE, App, Message, SEEK_STEPS, TransportMode};
use iced_runtime::core::{Point, event, mouse};
use media_client::{ArtworkFrame, ClientResult, ConnectionConfig, MediaSession, SessionEvent};
use media_protocol::{PlayerSnapshot, StateSnapshot};
use tokio::io::{AsyncBufReadExt, BufReader};

const USAGE: &str = "usage: iced-fbdev-experiment --preview <empty|playing|offline|settings> <output.ppm> [cover.png] | --fbdev <empty|playing> | --connect <output.ppm> | --watch <output.ppm> | --watch-fbdev";
const CONTROL_HELP: &str = "commands: toggle, previous, next, mute, volume <0-100>, seek <0-100>";

// Local fixture values make the now-playing layout visible without a host connection.
const DEMO_POSITION_US: i64 = 42_000_000;
const DEMO_DURATION_US: i64 = 210_000_000;
const DEMO_VOLUME_PERCENT: u32 = 50;
// Refresh the local playback position twice per second by default.
const DEFAULT_POSITION_INTERVAL_MS: u64 = 500;
// Keep playback-position redraws at or below ten updates per second.
const MIN_POSITION_INTERVAL_MS: u64 = 100;
const POSITION_INTERVAL_ENV: &str = "TF790_POSITION_INTERVAL_MS";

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
    initial: ConnectionConfig,
    usb: Option<ConnectionConfig>,
    wifi: Option<ConnectionConfig>,
    selected: TransportMode,
}

enum RenderTarget {
    Ppm(std::path::PathBuf),
    #[cfg(target_os = "linux")]
    Framebuffer(Box<fbdev::Panel>),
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
        let initial = ConnectionConfig::from_env_with_host(&host, artwork_width, artwork_height)
            .map_err(IoError::other)?;
        let usb = usb_host
            .as_deref()
            .map(|host| initial.with_host(host).map_err(IoError::other))
            .transpose()?;
        let wifi = wifi_host
            .as_deref()
            .map(|host| initial.with_host(host).map_err(IoError::other))
            .transpose()?;

        Ok(Self {
            initial,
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

impl RenderTarget {
    fn brightness_percent(&self) -> Option<u32> {
        match self {
            Self::Ppm(_) => None,
            #[cfg(target_os = "linux")]
            Self::Framebuffer(panel) => panel.brightness_percent(),
        }
    }

    fn set_brightness_percent(&mut self, percent: u32) -> Result<(), IoError> {
        match self {
            Self::Ppm(_) => Ok(()),
            #[cfg(target_os = "linux")]
            Self::Framebuffer(panel) => panel.set_brightness_percent(percent),
        }
    }

    fn screen_is_off(&self) -> bool {
        match self {
            Self::Ppm(_) => false,
            #[cfg(target_os = "linux")]
            Self::Framebuffer(panel) => panel.screen_is_off(),
        }
    }

    fn toggle_screen_power(&mut self) -> Result<(), IoError> {
        match self {
            Self::Ppm(_) => Ok(()),
            #[cfg(target_os = "linux")]
            Self::Framebuffer(panel) => panel.toggle_screen_power(),
        }
    }

    fn render(&mut self, app: &App, cursor: mouse::Cursor) -> Result<(), IoError> {
        match self {
            Self::Ppm(path) => {
                preview::write_ppm(app, path).map_err(|error| IoError::other(error.to_string()))
            }
            #[cfg(target_os = "linux")]
            Self::Framebuffer(panel) => panel.render(app, cursor),
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    iced_fbdev_experiment::app::load_fonts()?;
    let mut args = std::env::args_os().skip(1);
    let Some(command) = args.next() else {
        return Err(USAGE.into());
    };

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
            let mut app = App::from_snapshot(snapshot);
            if let Some(cover) = cover {
                let artwork = ArtworkFrame {
                    key: "preview".to_owned(),
                    bytes: std::fs::read(cover)?,
                };
                if !app.apply_artwork(artwork) {
                    return Err(IoError::new(ErrorKind::InvalidData, "invalid PNG cover").into());
                }
            }
            match mode.as_str() {
                "offline" => app.set_connected(false),
                "settings" => {
                    app.set_transports(TransportMode::Wifi, [true, true]);
                    app.set_brightness(Some(70));
                    app.apply_local_message(Message::ToggleSettings);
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
            fbdev::write(&App::from_snapshot(snapshot))?;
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
            let size = panel.size();
            let input_events = input::start(size.width, size.height)?;
            render_connected_state(
                RenderTarget::Framebuffer(Box::new(panel)),
                Some(input_events),
                true,
            )
        }
        _ => Err(USAGE.into()),
    }
}

fn fixture_snapshot(mode: &str) -> Result<StateSnapshot, IoError> {
    let mode = match mode {
        "offline" | "settings" => "playing",
        mode => mode,
    };
    match mode {
        "empty" => Ok(StateSnapshot {
            player: None,
            players: Vec::new(),
            volume: DEMO_VOLUME_PERCENT,
            muted: false,
            position_sync: false,
        }),
        "playing" => Ok(StateSnapshot {
            player: Some(PlayerSnapshot {
                id: "example.player".to_owned(),
                status: "Playing".to_owned(),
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
            }),
            players: vec!["example.player".to_owned()],
            volume: DEMO_VOLUME_PERCENT,
            muted: false,
            position_sync: false,
        }),
        _ => Err(IoError::new(ErrorKind::InvalidInput, USAGE)),
    }
}

fn render_connected_state(
    mut target: RenderTarget,
    input_events: Option<tokio::sync::mpsc::Receiver<InputUpdate>>,
    watch_updates: bool,
) -> Result<(), Box<dyn Error>> {
    let endpoints = ConnectionEndpoints::from_env(ARTWORK_SIZE, ARTWORK_SIZE)?;
    let interval = position_interval()?;
    let mut initial_app = App::from_snapshot(fixture_snapshot("empty")?);
    initial_app.set_transports(endpoints.selected, endpoints.available());
    initial_app.set_brightness(target.brightness_percent());
    initial_app.set_connected(false);
    target.render(&initial_app, mouse::Cursor::Unavailable)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime
        .block_on(render_connection(
            endpoints,
            target,
            input_events,
            watch_updates,
            initial_app,
            interval,
        ))
        .map_err(IoError::other)?;
    Ok(())
}

async fn render_connection(
    mut endpoints: ConnectionEndpoints,
    mut target: RenderTarget,
    mut input_events: Option<tokio::sync::mpsc::Receiver<InputUpdate>>,
    watch_updates: bool,
    initial_app: App,
    position_interval: Duration,
) -> ClientResult<()> {
    let mut session = MediaSession::spawn(endpoints.initial.clone());
    let mut input = BufReader::new(tokio::io::stdin()).lines();
    let mut input_open = watch_updates;
    let mut current_app = Some(initial_app);
    let mut current_artwork: Option<ArtworkFrame> = None;
    let mut down = false;
    let mut last_point = None;
    let mut cursor = mouse::Cursor::Unavailable;
    let mut position_updates = tokio::time::interval_at(
        tokio::time::Instant::now() + position_interval,
        position_interval,
    );
    position_updates.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);

    loop {
        tokio::select! {
            result = &mut shutdown => {
                result?;
                return Ok(());
            }
            event = session.receive() => match event {
                Some(SessionEvent::Connecting) => {
                    if let Some(app) = current_app.as_mut() {
                        app.set_connected(false);
                        target.render(app, cursor)?;
                    }
                }
                Some(SessionEvent::Connected) => {}
                Some(SessionEvent::State(snapshot)) => {
                    let mut app = if let Some(mut app) = current_app.take() {
                        app.apply_snapshot(snapshot);
                        app
                    } else {
                        App::from_snapshot(snapshot)
                    };
                    app.set_transports(endpoints.selected, endpoints.available());
                    app.set_connected(true);
                    if let Some(frame) = &current_artwork {
                        app.apply_artwork(frame.clone());
                    }
                    target.render(&app, cursor)?;
                    current_app = Some(app);
                    if !watch_updates {
                        return Ok(());
                    }
                }
                Some(SessionEvent::Artwork(frame)) => {
                    current_artwork = Some(frame.clone());
                    if let Some(app) = current_app.as_mut()
                        && app.apply_artwork(frame)
                    {
                        target.render(app, cursor)?;
                    }
                }
                Some(SessionEvent::Disconnected(_reason)) => {
                    if let Some(app) = current_app.as_mut() {
                        app.set_connected(false);
                        target.render(app, cursor)?;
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
                        down = false;
                        last_point = None;
                        cursor = mouse::Cursor::Unavailable;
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
                        && next_down != down
                    {
                        events.push(event::Event::Mouse(if next_down {
                            mouse::Event::ButtonPressed(mouse::Button::Left)
                        } else {
                            mouse::Event::ButtonReleased(mouse::Button::Left)
                        }));
                        down = next_down;
                    }

                    if !events.is_empty() {
                        let cursor_for_event = mouse::Cursor::Available(point);
                        let messages = match &mut target {
                            #[cfg(target_os = "linux")]
                            RenderTarget::Framebuffer(panel) => current_app
                                .as_ref()
                                .map(|app| panel.update(app, &events, cursor_for_event))
                                .unwrap_or_default(),
                            RenderTarget::Ppm(_) => Vec::new(),
                        };
                        if let Some(app) = current_app.as_mut()
                            && !messages.is_empty()
                        {
                            for message in messages {
                                if !app.is_connected()
                                    && !matches!(
                                        message,
                                        Message::ToggleSettings
                                            | Message::SelectTransport(_)
                                            | Message::BrightnessChanged(_)
                                    )
                                {
                                    continue;
                                }
                                if let Message::SelectTransport(transport) = message {
                                    if app.selected_transport() != transport
                                        && let Some(config) = endpoints.select(transport)
                                    {
                                        session.set_config(config);
                                        current_artwork = None;
                                        app.clear_media();
                                        app.set_connected(false);
                                        app.apply_local_message(message);
                                    }
                                    continue;
                                }
                                if let Message::BrightnessChanged(percent) = message {
                                    if !app.brightness_available() {
                                        continue;
                                    }
                                    target.set_brightness_percent(percent)?;
                                }
                                let command = match message {
                                    Message::SeekChanged(_) | Message::VolumeChanged(_) => None,
                                    _ => app.command_for(message),
                                };
                                app.apply_local_message(message);
                                if let Some(command) = command
                                    && !session.send_command(command)
                                {
                                    return Err(IoError::other("media session stopped").into());
                                }
                            }
                            cursor = if down {
                                mouse::Cursor::Available(point)
                            } else {
                                mouse::Cursor::Unavailable
                            };
                            target.render(app, cursor)?;
                        }
                        last_point = Some(point);
                    }
                }
                Some(InputUpdate::ScreenPowerPressed) => {
                    if down
                        && let (RenderTarget::Framebuffer(panel), Some(app)) =
                            (&mut target, current_app.as_ref())
                    {
                        let release = [event::Event::Mouse(mouse::Event::ButtonReleased(
                            mouse::Button::Left,
                        ))];
                        let _ = panel.update(app, &release, mouse::Cursor::Unavailable);
                    }
                    down = false;
                    last_point = None;
                    cursor = mouse::Cursor::Unavailable;
                    target.toggle_screen_power()?;
                }
                Some(InputUpdate::Error(error)) => return Err(IoError::other(error).into()),
                None => input_events = None,
            },
            _ = position_updates.tick() => {
                if let Some(app) = current_app.as_mut() {
                    let expired = app.expire_pending(Instant::now());
                    if app.is_playing() || expired {
                        target.render(app, cursor)?;
                    }
                }
            },
            line = input.next_line(), if input_open => match line? {
                Some(line) if line.trim().is_empty() => {}
                Some(line) => {
                    let message = parse_control_command(&line)?;
                    let command = current_app
                        .as_ref()
                        .and_then(|app: &App| app.command_for(message))
                        .ok_or_else(|| IoError::other("command is unavailable in the current state"))?;
                    if !session.send_command(command) {
                        return Err(IoError::other("media session stopped").into());
                    }
                }
                None => input_open = false,
            }
        }
    }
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

fn parse_control_command(line: &str) -> Result<Message, IoError> {
    let mut parts = line.split_whitespace();
    let action = parts.next();
    let argument = parts.next();
    let extra_argument = parts.next();

    match (action, argument, extra_argument) {
        (Some("toggle"), None, None) => Ok(Message::PlayPause),
        (Some("previous"), None, None) => Ok(Message::Previous),
        (Some("next"), None, None) => Ok(Message::Next),
        (Some("mute"), None, None) => Ok(Message::ToggleMute),
        (Some("volume"), Some(value), None) => parse_percent(value).map(Message::VolumeChanged),
        (Some("seek"), Some(value), None) => {
            parse_percent(value).map(|percent| Message::SeekChanged(percent * (SEEK_STEPS / 100)))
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
