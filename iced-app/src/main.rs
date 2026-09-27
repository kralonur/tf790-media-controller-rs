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
    path::PathBuf,
    time::{Duration, Instant},
};

use iced_fbdev_experiment::app::{
    ARTWORK_SIZE, App, DamageSet, FrameBuffer, Message, PanelGeometry, SEEK_STEPS, Screen,
    TransportMode, draw, input_damage, message_damage,
};
use iced_renderer::Renderer;
use iced_runtime::{
    core::{Font, Pixels, Point, event, mouse},
    user_interface,
};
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
                    app.screen().size(),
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
            let mut app = App::new(
                PanelGeometry::new(Screen::CANVAS_WIDTH as u32, Screen::CANVAS_HEIGHT as u32),
                TransportMode::Wifi,
                [true, true],
                DEMO_VOLUME_PERCENT,
                true,
            );
            app.apply_state(snapshot);
            if let Some(cover) = cover {
                app.apply_artwork("preview", Some(&std::fs::read(cover)?));
            }
            match mode.as_str() {
                "offline" => {
                    app.set_connected(false);
                }
                "settings" => {
                    app.handle(Message::ToggleSettings);
                    app.set_brightness(70);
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
            // Touch arrives in panel pixels; the layout is authored in canvas units.
            let input_events =
                input::start(Screen::CANVAS_WIDTH as u32, Screen::CANVAS_HEIGHT as u32)?;
            let panel_geometry = panel.geometry();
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
    target: RenderTarget,
    input_events: Option<tokio::sync::mpsc::Receiver<InputUpdate>>,
    watch_updates: bool,
) -> Result<(), Box<dyn Error>> {
    let geometry = target.geometry();
    // Request artwork at the size the panel will actually show it.
    let artwork_size = (ARTWORK_SIZE as f32 * geometry.scale).round().max(1.0) as u32;
    let endpoints = ConnectionEndpoints::from_env(artwork_size, artwork_size)?;
    let interval = position_interval()?;
    let geometry = target.geometry();
    let mut initial_app = App::new(
        geometry,
        endpoints.selected,
        endpoints.available(),
        target.brightness_percent().unwrap_or(70),
        target.brightness_percent().is_some(),
    );
    initial_app.apply_state(fixture_snapshot("empty")?);
    initial_app.set_connected(false);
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
    // Artwork arrives on its own QUIC stream, so it can precede the state that names it.
    let mut pending_artwork: Option<ArtworkFrame> = None;
    let mut down = false;
    let mut last_point = None;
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
        tokio::select! {
            result = &mut shutdown => {
                result?;
                return Ok(());
            }
            event = session.receive() => match event {
                Some(SessionEvent::Connecting) => {
                    if let Some(app) = current_app.as_mut() {
                        let damage = app.set_connected(false);
                        target.render(app, cursor, damage)?;
                    }
                }
                Some(SessionEvent::Connected) => {}
                Some(SessionEvent::State(snapshot)) => {
                    if let Some(app) = current_app.as_mut() {
                        let mut damage = app.apply_state(snapshot);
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
                            .as_ref()
                            .filter(|frame| Some(&frame.key) == key.as_ref())
                        {
                            let frame = frame.clone();
                            pending_artwork = None;
                            damage.merge(app.apply_artwork(&frame.key, Some(&frame.bytes)));
                        }
                        if let Some(frame) = pending_artwork
                            .as_ref()
                            .filter(|frame| Some(&frame.key) == key.as_ref())
                        {
                            let frame = frame.clone();
                            pending_artwork = None;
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
                Some(SessionEvent::Disconnected(reason)) => {
                    if let Some(app) = current_app.as_mut() {
                        let mut damage = app.set_connected(false);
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
                        let mut damage = DamageSet::default();
                        if let Some(app) = current_app.as_mut() {
                            let messages = target.update(app, &events, cursor_for_event);
                            // A drag repaints the tagged widget under the cursor; section damage
                            // would repaint the whole column that happens to contain it.
                            damage.merge(if down && pressed.is_none() {
                                DamageSet::default()
                            } else {
                                message_damage(&messages)
                            });
                            damage.merge(input_damage());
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
                                if let Message::BrightnessChanged(percent) = message {
                                    if app.brightness_available() {
                                        app.set_brightness(percent);
                                        target.set_brightness_percent(percent)?;
                                    }
                                    continue;
                                }
                                let command = app.handle(message);
                                if let Some(command) = command
                                    && !session.send_command(command)
                                {
                                    return Err(IoError::other("media session stopped").into());
                                }
                            }
                            if let Some(transport) = app.take_pending_transport()
                                && let Some(config) = endpoints.select(transport)
                            {
                                session.set_config(config);
                            }
                            cursor = if down {
                                mouse::Cursor::Available(point)
                            } else {
                                mouse::Cursor::Unavailable
                            };
                            target.render(app, cursor, damage)?;
                        }
                        last_point = Some(point);
                    }
                }
                Some(InputUpdate::ScreenPowerPressed) => {
                    if down
                        && let Some(app) = current_app.as_ref()
                    {
                        let release = [event::Event::Mouse(mouse::Event::ButtonReleased(
                            mouse::Button::Left,
                        ))];
                        let messages = target.update(app, &release, mouse::Cursor::Unavailable);
                        if let Some(app) = current_app.as_mut() {
                            for message in messages {
                                let _ = app.handle(message);
                            }
                        }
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
                let now = Instant::now();
                if let Some(app) = current_app.as_mut() {
                    let mut damage = app.expire_pending(now);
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
                        damage.merge(iced_fbdev_experiment::app::seek_damage());
                        last_position_draw = now;
                    }
                    if !damage.is_empty() {
                        target.render(app, cursor, damage)?;
                    }
                }
            },
            line = input.next_line(), if input_open => match line? {
                Some(line) if line.trim().is_empty() => {}
                Some(line) => {
                    for message in parse_control_messages(&line)? {
                        if let Some(app) = current_app.as_mut() {
                            let command = app.handle(message);
                            if let Some(command) = command
                                && !session.send_command(command)
                            {
                                return Err(IoError::other("media session stopped").into());
                            }
                        }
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

fn parse_control_messages(line: &str) -> Result<Vec<Message>, IoError> {
    let mut parts = line.split_whitespace();
    let action = parts.next();
    let argument = parts.next();
    let extra_argument = parts.next();

    match (action, argument, extra_argument) {
        (Some("toggle"), None, None) => Ok(vec![Message::PlayPause]),
        (Some("previous"), None, None) => Ok(vec![Message::Previous]),
        (Some("next"), None, None) => Ok(vec![Message::Next]),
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
