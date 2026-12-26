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
mod update;

use anyhow::{Context, Result};
use tracing::info;
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let image = match args.next() {
        Some(flag) if flag == "--help" || flag == "-h" => {
            use std::io::Write;
            writeln!(
                std::io::stdout().lock(),
                "usage: media-host [--update IMAGE]\n\nServe MPRIS playback over QUIC. Run inside your desktop session.\n--update IMAGE  Offer firmware once to the next compatible authenticated panel.\nConfiguration: TF790_BIND, TF790_CONFIG_DIR, TF790_STATE_INTERVAL_MS,\nTF790_FETCH_EXTERNAL_ARTWORK, TF790_FETCH_LYRICS. See docs/configuration.md."
            )?;
            return Ok(());
        }
        Some(flag) if flag == "--update" => Some(args.next().context("--update requires IMAGE")?),
        Some(_) => anyhow::bail!("unknown argument; use --help"),
        None => None,
    };
    anyhow::ensure!(args.next().is_none(), "unexpected argument; use --help");
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let offer = image
        .map(|path| update::Offer::load(path.as_ref()))
        .transpose()?;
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
        stream::serve(config, credentials, players, offer).await
    });
    // A download in progress cannot be cancelled, and must not hold up a restart.
    runtime.shutdown_timeout(std::time::Duration::from_millis(500));
    result
}
