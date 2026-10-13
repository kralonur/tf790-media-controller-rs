//! Everything the host takes from the environment.

use std::{env, net::SocketAddr, time::Duration};

use anyhow::{Context, Result};

// Where clients connect. 8765 is the port this project uses; the address is every interface,
// because the host cannot know which one a client will reach it on. Narrow it with TF790_BIND.
const DEFAULT_BIND: &str = "0.0.0.0:8765";

// How often players are polled when nothing signals a change. 500 ms is the resolution the
// protocol documents for position updates: polling faster produces state clients have no use for,
// and slower makes a track change look late.
const DEFAULT_STATE_INTERVAL: Duration = Duration::from_millis(500);

// Below this, polling is the only thing the host does, and D-Bus round trips start to dominate.
const MIN_STATE_INTERVAL: Duration = Duration::from_millis(100);

pub struct Config {
    pub bind: SocketAddr,
    pub interval: Duration,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let bind = match env::var("TF790_BIND") {
            Ok(value) => value
                .parse()
                .context("TF790_BIND must be an IP:PORT address")?,
            Err(env::VarError::NotPresent) => DEFAULT_BIND
                .parse()
                .context("the default bind address is invalid")?,
            Err(env::VarError::NotUnicode(_)) => anyhow::bail!("TF790_BIND must be valid UTF-8"),
        };

        let interval = match env::var("TF790_STATE_INTERVAL_MS") {
            Ok(value) => {
                let millis = value
                    .parse()
                    .context("TF790_STATE_INTERVAL_MS must be an unsigned integer")?;
                Duration::from_millis(millis)
            }
            Err(env::VarError::NotPresent) => DEFAULT_STATE_INTERVAL,
            Err(env::VarError::NotUnicode(_)) => {
                anyhow::bail!("TF790_STATE_INTERVAL_MS must be valid UTF-8")
            }
        };
        if interval < MIN_STATE_INTERVAL {
            anyhow::bail!(
                "TF790_STATE_INTERVAL_MS must be at least {} ms",
                MIN_STATE_INTERVAL.as_millis()
            );
        }

        Ok(Self { bind, interval })
    }
}
