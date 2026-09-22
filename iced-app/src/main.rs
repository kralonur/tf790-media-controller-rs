mod app;
mod preview;

use std::{error::Error, time::Duration};

use media_model::{MediaState, PlaybackStatus, Track};

const USAGE: &str = "usage: iced-fbdev-experiment --preview <empty|playing> <output.ppm>";

// Local fixture values make the now-playing layout visible without a host connection.
const DEMO_POSITION: Duration = Duration::from_secs(42);
const DEMO_DURATION: Duration = Duration::from_secs(210);
const DEMO_VOLUME_PERCENT: u32 = 50;

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--preview")) {
        return Err(USAGE.into());
    }

    let Some(mode) = args.next().and_then(|mode| mode.into_string().ok()) else {
        return Err(USAGE.into());
    };
    let state = match mode.as_str() {
        "empty" => MediaState {
            volume_percent: DEMO_VOLUME_PERCENT,
            ..MediaState::default()
        },
        "playing" => MediaState {
            current_track: Some(Track {
                title: "Sample track".to_owned(),
                artist: "Sample artist".to_owned(),
                album: Some("Sample album".to_owned()),
                duration: Some(DEMO_DURATION),
                can_seek: true,
                can_previous: true,
                can_next: true,
            }),
            playback_status: PlaybackStatus::Playing,
            position: DEMO_POSITION,
            volume_percent: DEMO_VOLUME_PERCENT,
            muted: false,
        },
        _ => return Err(USAGE.into()),
    };

    let Some(output) = args.next() else {
        return Err(USAGE.into());
    };
    if args.next().is_some() {
        return Err(USAGE.into());
    }

    preview::write_ppm(&app::App::new(state), output)
}
