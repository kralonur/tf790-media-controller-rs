#[cfg(target_os = "linux")]
mod fbdev;
mod preview;

use std::{
    error::Error,
    io::{Error as IoError, ErrorKind},
};

use iced_fbdev_experiment::app::{ARTWORK_SIZE, App, Message};
use media_client::{ArtworkFrame, ClientResult, ConnectionConfig, MediaClient};
use media_protocol::{PlayerSnapshot, ServerMessage, StateSnapshot};
use tokio::io::{AsyncBufReadExt, BufReader};

const USAGE: &str = "usage: iced-fbdev-experiment --preview <empty|playing> <output.ppm> | --fbdev <empty|playing> | --connect <output.ppm> | --watch <output.ppm> | --watch-fbdev";
const CONTROL_HELP: &str = "commands: toggle, previous, next, mute, volume <0-100>, seek <0-100>";

// Local fixture values make the now-playing layout visible without a host connection.
const DEMO_POSITION_US: i64 = 42_000_000;
const DEMO_DURATION_US: i64 = 210_000_000;
const DEMO_VOLUME_PERCENT: u32 = 50;

enum RenderTarget {
    Ppm(std::path::PathBuf),
    #[cfg(target_os = "linux")]
    Framebuffer(fbdev::Panel),
}

impl RenderTarget {
    fn render(&mut self, app: &App) -> Result<(), IoError> {
        match self {
            Self::Ppm(path) => {
                preview::write_ppm(app, path).map_err(|error| IoError::other(error.to_string()))
            }
            #[cfg(target_os = "linux")]
            Self::Framebuffer(panel) => panel.render(app),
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
            render_connected_state(RenderTarget::Ppm(output.into()), false)
        }
        Some("--watch") => {
            let Some(output) = args.next() else {
                return Err(USAGE.into());
            };
            if args.next().is_some() {
                return Err(USAGE.into());
            }
            render_connected_state(RenderTarget::Ppm(output.into()), true)
        }
        #[cfg(target_os = "linux")]
        Some("--watch-fbdev") => {
            if args.next().is_some() {
                return Err(USAGE.into());
            }
            let mut panel = fbdev::Panel::open()?;
            panel.render(&App::from_snapshot(fixture_snapshot("empty")?))?;
            render_connected_state(RenderTarget::Framebuffer(panel), true)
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

fn render_connected_state(target: RenderTarget, watch_updates: bool) -> Result<(), Box<dyn Error>> {
    let config = ConnectionConfig::from_env(ARTWORK_SIZE, ARTWORK_SIZE).map_err(IoError::other)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime
        .block_on(render_connection(config, target, watch_updates))
        .map_err(IoError::other)?;
    Ok(())
}

async fn render_connection(
    config: ConnectionConfig,
    mut target: RenderTarget,
    watch_updates: bool,
) -> ClientResult<()> {
    let mut client = MediaClient::connect(config).await?;
    let mut artwork_receiver = client.artwork_receiver();
    let mut input = BufReader::new(tokio::io::stdin()).lines();
    let mut input_open = watch_updates;
    let mut current_app = None;
    let mut current_artwork: Option<ArtworkFrame> = None;
    let mut rendered_state = false;

    loop {
        tokio::select! {
            incoming = client.receive_message() => match incoming? {
                Some(ServerMessage::State(snapshot)) => {
                    let mut app = App::from_snapshot(*snapshot);
                    if let Some(frame) = &current_artwork {
                        app.apply_artwork(frame.clone());
                    }
                    target.render(&app)?;
                    current_app = Some(app);
                    rendered_state = true;
                    if !watch_updates {
                        return Ok(());
                    }
                }
                Some(ServerMessage::Error { message }) => return Err(IoError::other(message).into()),
                None if rendered_state => return Ok(()),
                None => {
                    return Err(IoError::new(
                        ErrorKind::UnexpectedEof,
                        "connection closed before receiving state",
                    )
                    .into());
                }
            },
            artwork = artwork_receiver.receive_next() => {
                let frame = artwork?;
                current_artwork = Some(frame.clone());
                if let Some(app) = current_app.as_mut()
                    && app.apply_artwork(frame)
                {
                    target.render(app)?;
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
                    client.send_command(&command).await?;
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
