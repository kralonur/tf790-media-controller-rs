use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration: Option<Duration>,
    pub can_seek: bool,
    pub can_previous: bool,
    pub can_next: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlaybackStatus {
    #[default]
    Stopped,
    Playing,
    Paused,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaState {
    pub current_track: Option<Track>,
    pub playback_status: PlaybackStatus,
    pub position: Duration,
    pub volume_percent: u32,
    pub muted: bool,
}
