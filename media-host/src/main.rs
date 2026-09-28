//! The media host: it watches MPRIS players on this machine and serves their state to a client
//! over QUIC, applying the commands that come back.
//!
//! It knows nothing about the screen on the other end: a client authenticates with the token, pins
//! the certificate, and asks for the cover size it wants.

mod artwork;
mod config;
mod credentials;
mod players;
mod stream;

use anyhow::{Context, Result};
use tracing::info;
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
    // rustls can end up with more than one crypto provider compiled in; say which one is ours
    // rather than letting it guess during the first handshake.
    rustls::crypto::ring::default_provider()
        .install_default()
        .map_err(|_| anyhow::anyhow!("cannot install the ring crypto provider"))?;
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let config = config::Config::from_env()?;
    let credentials = credentials::Credentials::load_or_create()?;
    info!(
        directory = %credentials.directory.display(),
        "credentials loaded (token, certificate, key)"
    );

    let players = players::Players::new()
        .context("cannot reach the session D-Bus; run this inside your desktop session")?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(stream::serve(config, credentials, players))
}
