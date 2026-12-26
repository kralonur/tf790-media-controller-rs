//! The media host: it watches MPRIS players on this machine and serves their state to a client
//! over QUIC, applying the commands that come back.
//!
//! It knows nothing about the screen on the other end: a client authenticates with the token, pins
//! the certificate, and asks for the cover size it wants.

mod artwork;
mod config;
mod credentials;
mod lyrics;
mod players;
mod stream;

use anyhow::{Context, Result};
use tracing::info;
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("--help" | "-h") => {
            use std::io::Write;
            writeln!(
                std::io::stdout().lock(),
                "usage: media-host\n\nServe MPRIS playback over QUIC. Run inside your desktop session.\nConfiguration: TF790_BIND, TF790_CONFIG_DIR, TF790_STATE_INTERVAL_MS,\nTF790_FETCH_EXTERNAL_ARTWORK. See docs/configuration.md."
            )?;
            return Ok(());
        }
        Some(_) => anyhow::bail!("unknown argument; use --help"),
        None => {}
    }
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

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let players = players::Players::new()
            .await
            .context("cannot reach the session D-Bus; run this inside your desktop session")?;
        stream::serve(config, credentials, players).await
    });
    // A download in progress cannot be cancelled, and must not hold up a restart.
    runtime.shutdown_timeout(std::time::Duration::from_millis(500));
    result
}
