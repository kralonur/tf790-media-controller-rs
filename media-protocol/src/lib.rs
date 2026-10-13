mod client;
pub mod framing;
mod server;

pub use client::{AuthRequest, ClientCommand};
pub use server::{ArtworkHeader, PlayerSnapshot, ServerMessage, StateSnapshot};
