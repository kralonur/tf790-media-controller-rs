mod app;
mod preview;

use std::error::Error;

use media_protocol::{PlayerSnapshot, StateSnapshot};

const USAGE: &str = "usage: iced-fbdev-experiment --preview <empty|playing> <output.ppm>";

// Use a local sample to exercise the now-playing layout before a server is connected.
const DEMO_POSITION_US: i64 = 42_000_000;
const DEMO_DURATION_US: i64 = 210_000_000;
const DEMO_VOLUME_PERCENT: u32 = 50;

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--preview")) {
        return Err(USAGE.into());
    }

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

    preview::write_ppm(&app::App::from_snapshot(snapshot), output)
}
