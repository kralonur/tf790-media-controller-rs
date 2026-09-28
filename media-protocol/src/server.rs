use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    State(Box<StateSnapshot>),
    Error { message: String },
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
    #[serde(default)]
    pub position_sync: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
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
}
