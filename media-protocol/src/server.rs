use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    State(Box<StateSnapshot>),
    Error {
        message: String,
    },
    /// Timed lyrics for the track in the last state, in order. Nothing is sent when there are none.
    Lyrics {
        lines: Vec<LyricLine>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LyricLine {
    pub at_ms: u32,
    /// Empty for a passage without words.
    pub text: String,
}

/// The host's local time when the message was sent. The panel has no clock of its own.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostClock {
    pub unix_ms: i64,
    pub utc_offset_s: i32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Repeat {
    Off,
    Track,
    Playlist,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ArtworkHeader {
    Artwork { key: String, length: u64 },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StateSnapshot {
    pub player: Option<PlayerSnapshot>,
    pub players: Vec<String>,
    pub volume: u32,
    pub muted: bool,
    #[serde(default = "volume_available_by_default")]
    pub volume_available: bool,
    #[serde(default)]
    pub position_sync: bool,
    #[serde(default)]
    pub clock: Option<HostClock>,
}

fn volume_available_by_default() -> bool {
    true
}

impl StateSnapshot {
    /// Compare the content the UI displays, ignoring the locally advancing position.
    pub fn same_content(&self, other: &Self) -> bool {
        self.players == other.players
            && self.volume == other.volume
            && self.muted == other.muted
            && self.volume_available == other.volume_available
            && match (&self.player, &other.player) {
                (None, None) => true,
                (Some(a), Some(b)) => {
                    a.id == b.id
                        && a.status == b.status
                        && a.title == b.title
                        && a.artist == b.artist
                        && a.album == b.album
                        && a.art_url == b.art_url
                        && a.track_id == b.track_id
                        && a.duration_us == b.duration_us
                        && a.can_seek == b.can_seek
                        && a.can_next == b.can_next
                        && a.can_previous == b.can_previous
                        && a.shuffle == b.shuffle
                        && a.repeat == b.repeat
                }
                _ => false,
            }
    }

    /// These changes invalidate the client's local playback clock.
    pub fn position_context_changed(&self, other: &Self) -> bool {
        match (&self.player, &other.player) {
            (None, None) => false,
            (Some(a), Some(b)) => {
                !a.same_track(b)
                    || a.status != b.status
                    || a.position_us.is_some() != b.position_us.is_some()
                    // A paused position cannot drift. Some players seek without sending Seeked.
                    || (a.status != "Playing" && a.position_us != b.position_us)
            }
            _ => true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlayerSnapshot {
    pub id: String,
    pub status: String,
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub album: Option<String>,
    #[serde(default)]
    pub art_url: Option<String>,
    #[serde(default)]
    pub track_id: Option<String>,
    pub duration_us: Option<i64>,
    pub position_us: Option<i64>,
    pub can_seek: bool,
    pub can_next: bool,
    pub can_previous: bool,
    /// `None` when the player has no such setting, or the host is too old to report it.
    #[serde(default)]
    pub shuffle: Option<bool>,
    #[serde(default)]
    pub repeat: Option<Repeat>,
}

impl PlayerSnapshot {
    /// Whether both describe the same track, so that what was found for one, such as its lyrics,
    /// also belongs to the other.
    pub fn same_track(&self, other: &Self) -> bool {
        self.id == other.id
            && self.title == other.title
            && self.artist == other.artist
            && self.album == other.album
            && self.track_id == other.track_id
            && self.duration_us == other.duration_us
    }
}
