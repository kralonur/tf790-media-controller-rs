use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthRequest {
    #[serde(rename = "type")]
    kind: AuthKind,
    pub token: String,
    pub artwork_width: u32,
    pub artwork_height: u32,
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
}
