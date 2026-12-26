//! Reconnect after a DHCP change without probing individual machines on the network.
use std::{net::Ipv4Addr, time::Duration};

use media_protocol::discovery::Discovery;
use tokio::{
    task::JoinSet,
    time::{sleep, timeout},
};

use crate::{ClientResult, ConnectionConfig, MediaClient};

#[derive(Default)]
pub struct Search {
    found: Option<Ipv4Addr>,
}

impl Search {
    pub async fn connect(
        &mut self,
        config: ConnectionConfig,
        ota: bool,
    ) -> ClientResult<MediaClient> {
        let mut client = self.open(&config).await?;
        client.authenticate(config, ota).await?;
        Ok(client)
    }

    async fn open(&mut self, config: &ConnectionConfig) -> ClientResult<MediaClient> {
        let direct = MediaClient::open(config.clone());
        if !config.search {
            return direct.await;
        }
        let elsewhere = self.connect_elsewhere(config);
        tokio::pin!(direct, elsewhere);
        tokio::select! {
            result = &mut direct => match result {
                Ok(client) => Ok(client),
                Err(error) => elsewhere.await.ok_or(error),
            },
            client = &mut elsewhere => match client {
                Some(client) => Ok(client),
                None => direct.await,
            },
        }
    }

    async fn connect_elsewhere(&mut self, config: &ConnectionConfig) -> Option<MediaClient> {
        if let Some(address) = self.found.take() {
            if let Some(client) = connect_to(config.clone(), address).await {
                self.found = Some(address);
                return Some(client);
            }
        } else {
            // No multicast on the usual path. Give the configured address a head start.
            sleep(Duration::from_millis(500)).await;
        }

        let loopback = config
            .host
            .parse::<Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback());
        // End the lookup before the session deadline so a DNS or certificate error
        // from the configured address isn't replaced with a generic timeout.
        let lookup = Discovery::find(&config.certificate_sha256, config.port, loopback);
        let addresses = timeout(Duration::from_secs(2), lookup).await.ok()??;
        // A PC can have both Ethernet and Wi-Fi. A stale or unreachable address must not
        // hold up the other one.
        let mut attempts = JoinSet::new();
        for address in addresses {
            let config = config.clone();
            attempts.spawn(async move { Some((address, connect_to(config, address).await?)) });
        }
        while let Some(result) = attempts.join_next().await {
            if let Ok(Some((address, client))) = result {
                self.found = Some(address);
                return Some(client);
            }
        }
        None
    }
}

async fn connect_to(mut config: ConnectionConfig, address: Ipv4Addr) -> Option<MediaClient> {
    config.host = address.to_string();
    timeout(Duration::from_millis(1500), MediaClient::open(config))
        .await
        .ok()?
        .ok()
}
