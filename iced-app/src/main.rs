#[cfg(target_os = "linux")]
mod fbdev;
#[cfg(target_os = "linux")]
mod input;
mod preview;

use std::{
    error::Error,
    io::{Error as IoError, ErrorKind},
};

use iced_fbdev_experiment::app::{ARTWORK_SIZE, App, Message};
use iced_runtime::core::{Point, event, mouse};
use media_client::{ArtworkFrame, ClientResult, ConnectionConfig, MediaSession, SessionEvent};
use media_protocol::{PlayerSnapshot, StateSnapshot};
use tokio::io::{AsyncBufReadExt, BufReader};

const USAGE: &str = "usage: iced-fbdev-experiment --preview <empty|playing> <output.ppm> | --fbdev <empty|playing> | --connect <output.ppm> | --watch <output.ppm> | --watch-fbdev";
const CONTROL_HELP: &str = "commands: toggle, previous, next, mute, volume <0-100>, seek <0-100>";

// Local fixture values make the now-playing layout visible without a host connection.
const DEMO_POSITION_US: i64 = 42_000_000;
const DEMO_DURATION_US: i64 = 210_000_000;
const DEMO_VOLUME_PERCENT: u32 = 50;

enum TouchUpdate {
    Frame {
        x: u32,
        y: u32,
        pressed: Option<bool>,
    },
    Error(String),
}

enum RenderTarget {
    Ppm(std::path::PathBuf),
    #[cfg(target_os = "linux")]
    Framebuffer(Box<fbdev::Panel>),
}

impl RenderTarget {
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
            if args.next().is_some() {
                return Err(USAGE.into());
            }
            preview::write_ppm(&App::from_snapshot(snapshot), output)
        }
        #[cfg(target_os = "linux")]
        Some("--fbdev") => {
            let Some(mode) = args.next().and_then(|mode| mode.into_string().ok()) else {
                return Err(USAGE.into());
            };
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
            let touch_events = input::start(size.width, size.height)?;
            render_connected_state(
                RenderTarget::Framebuffer(Box::new(panel)),
                Some(touch_events),
                true,
            )
        }
        _ => Err(USAGE.into()),
    }
}

fn fixture_snapshot(mode: &str) -> Result<StateSnapshot, IoError> {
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
                art_url: None,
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
    touch_events: Option<tokio::sync::mpsc::UnboundedReceiver<TouchUpdate>>,
    watch_updates: bool,
) -> Result<(), Box<dyn Error>> {
    let mut initial_app = App::from_snapshot(fixture_snapshot("empty")?);
    initial_app.set_connected(false);
    target.render(&initial_app, mouse::Cursor::Unavailable)?;
    let config = ConnectionConfig::from_env(ARTWORK_SIZE, ARTWORK_SIZE).map_err(IoError::other)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime
        .block_on(render_connection(
            config,
            target,
            touch_events,
            watch_updates,
            initial_app,
        ))
        .map_err(IoError::other)?;
    Ok(())
}

async fn render_connection(
    config: ConnectionConfig,
    mut target: RenderTarget,
    mut touch_events: Option<tokio::sync::mpsc::UnboundedReceiver<TouchUpdate>>,
    watch_updates: bool,
    initial_app: App,
) -> ClientResult<()> {
    let mut session = MediaSession::spawn(config);
    let mut input = BufReader::new(tokio::io::stdin()).lines();
    let mut input_open = watch_updates;
    let mut current_app = Some(initial_app);
    let mut current_artwork: Option<ArtworkFrame> = None;
    let mut down = false;
    let mut last_point = None;
    let mut cursor = mouse::Cursor::Unavailable;

    loop {
        tokio::select! {
            event = session.receive() => match event {
                Some(SessionEvent::Connecting) => {
                    if let Some(app) = current_app.as_mut() {
                        app.set_connected(false);
                        target.render(app, cursor)?;
                    }
                }
                Some(SessionEvent::Connected) => {
                    if let Some(app) = current_app.as_mut() {
                        app.set_connected(true);
                        target.render(app, cursor)?;
                    }
                }
                Some(SessionEvent::State(snapshot)) => {
                    let mut app = App::from_snapshot(snapshot);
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
            touch = async {
                if let Some(receiver) = touch_events.as_mut() {
                    receiver.recv().await
                } else {
                    std::future::pending().await
                }
            } => match touch {
                Some(TouchUpdate::Frame { x, y, pressed }) => {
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
                Some(TouchUpdate::Error(error)) => return Err(IoError::other(error).into()),
                None => touch_events = None,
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
        (Some("seek"), Some(value), None) => parse_percent(value).map(Message::SeekChanged),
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
