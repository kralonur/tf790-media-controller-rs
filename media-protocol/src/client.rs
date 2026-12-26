use serde::{Deserialize, Serialize};

use crate::Repeat;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthRequest {
    #[serde(rename = "type")]
    kind: AuthKind,
    pub token: String,
    pub artwork_width: u32,
    pub artwork_height: u32,
    /// Whether this client understands `ServerMessage::Lyrics`. Older ones do not, and an unknown
    /// message would end their connection.
    #[serde(default)]
    pub lyrics: bool,
    /// Whether this client shows JPEG covers, and still takes the next cover after the host has
    /// given one up half way. Older ones get no more covers after that.
    #[serde(default)]
    pub jpeg: bool,
    /// Only an installed panel with local confirmation can accept an update stream.
    #[serde(default)]
    pub ota: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
enum AuthKind {
    #[serde(rename = "auth")]
    Auth,
}

impl AuthRequest {
    pub fn new(token: impl Into<String>, artwork_width: u32, artwork_height: u32) -> Self {
        Self {
            kind: AuthKind::Auth,
            token: token.into(),
            artwork_width,
            artwork_height,
            lyrics: true,
            jpeg: true,
            ota: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ClientCommand {
    Previous {
        player_id: String,
    },
    PlayPause {
        player_id: String,
    },
    Next {
        player_id: String,
    },
    Seek {
        player_id: String,
        track_id: String,
        position_us: i64,
    },
    Volume {
        percent: u32,
    },
    Mute {
        muted: bool,
    },
    Select {
        id: String,
    },
    // An older host ends the connection over a command it does not know. So send these two only for
    // a player whose snapshot reports the matching state.
    Shuffle {
        player_id: String,
        enabled: bool,
    },
    Repeat {
        player_id: String,
        mode: Repeat,
    },
}
