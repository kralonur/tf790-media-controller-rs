mod preview;

use std::{
    error::Error,
    io::{Error as IoError, ErrorKind},
};

use iced_fbdev_experiment::app::{ARTWORK_SIZE, App};
use media_client::{ClientResult, ConnectionConfig, MediaClient};
use media_protocol::{PlayerSnapshot, ServerMessage, StateSnapshot};

const USAGE: &str = "usage: iced-fbdev-experiment --preview <empty|playing> <output.ppm> | --connect <output.ppm> | --watch <output.ppm>";

// Local fixture values make the now-playing layout visible without a host connection.
const DEMO_POSITION_US: i64 = 42_000_000;
const DEMO_DURATION_US: i64 = 210_000_000;
const DEMO_VOLUME_PERCENT: u32 = 50;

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
            let snapshot = match mode.as_str() {
                "empty" => StateSnapshot {
                    player: None,
                    players: Vec::new(),
                    volume: DEMO_VOLUME_PERCENT,
                    muted: false,
                    position_sync: false,
                },
                "playing" => StateSnapshot {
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
                },
                _ => return Err(USAGE.into()),
            };

            let Some(output) = args.next() else {
                return Err(USAGE.into());
            };
            if args.next().is_some() {
                return Err(USAGE.into());
            }
            preview::write_ppm(&App::from_snapshot(snapshot), output)
        }
        Some("--connect") => {
            let Some(output) = args.next() else {
                return Err(USAGE.into());
            };
            if args.next().is_some() {
                return Err(USAGE.into());
            }
            render_connected_state(output, false)
        }
        Some("--watch") => {
            let Some(output) = args.next() else {
                return Err(USAGE.into());
            };
            if args.next().is_some() {
                return Err(USAGE.into());
            }
            render_connected_state(output, true)
        }
        _ => Err(USAGE.into()),
    }
}

fn render_connected_state(
    output: std::ffi::OsString,
    watch_updates: bool,
) -> Result<(), Box<dyn Error>> {
    let config = ConnectionConfig::from_env(ARTWORK_SIZE, ARTWORK_SIZE).map_err(IoError::other)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime
        .block_on(render_connection(config, output, watch_updates))
        .map_err(IoError::other)?;
    Ok(())
}

async fn render_connection(
    config: ConnectionConfig,
    output: std::ffi::OsString,
    watch_updates: bool,
) -> ClientResult<()> {
    let mut client = MediaClient::connect(config).await?;
    let output = std::path::PathBuf::from(output);
    let mut rendered_state = false;

    loop {
        match client.receive_message().await? {
            Some(ServerMessage::State(snapshot)) => {
                preview::write_ppm(&App::from_snapshot(*snapshot), &output)
                    .map_err(|error| IoError::other(error.to_string()))?;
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
        }
    }
}
