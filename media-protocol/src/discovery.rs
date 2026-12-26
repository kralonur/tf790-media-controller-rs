//! DNS-SD is only an address hint. The QUIC handshake still checks the complete certificate pin.
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use mdns_sd::{IfKind, IfPredicate, ServiceDaemon, ServiceEvent, ServiceInfo};

const SERVICE: &str = "_tf790._udp.local.";

// Distinguish paired PCs without publishing a token, username or machine name.
fn instance(fingerprint: &[u8; 32]) -> String {
    let prefix = u64::from_be_bytes(fingerprint[..8].try_into().unwrap());
    format!("tf790-{prefix:016x}")
}

fn local(address: Ipv4Addr, loopback: bool) -> bool {
    if loopback {
        address.is_loopback()
    } else {
        address.is_private() || address.is_link_local()
    }
}

pub struct Discovery(ServiceDaemon);

impl Discovery {
    fn new(loopback: bool) -> mdns_sd::Result<Self> {
        let daemon = Self(ServiceDaemon::new()?);
        daemon
            .0
            .disable_interface(IfKind::Predicate(IfPredicate::new(move |interface| {
                !matches!(interface.ip(), IpAddr::V4(ip) if local(ip, loopback))
                    || matches!(interface.name.as_str(), "usb0" | "ncm0" | "usb1" | "rndis0")
            })))?;
        Ok(daemon)
    }

    /// Keep the registration alive for the lifetime of the listening socket.
    pub fn announce(bind: SocketAddr, fingerprint: &[u8; 32]) -> mdns_sd::Result<Self> {
        let daemon = Self::new(bind.ip().is_loopback())?;
        let name = instance(fingerprint);
        let host = format!("{name}.local.");
        let service = if bind.ip().is_unspecified() {
            ServiceInfo::new(SERVICE, &name, &host, "", bind.port(), None)?.enable_addr_auto()
        } else {
            ServiceInfo::new(SERVICE, &name, &host, bind.ip(), bind.port(), None)?
        };
        daemon.0.register(service)?;
        Ok(daemon)
    }

    /// Listen only while the panel is trying to reconnect. The caller supplies the deadline.
    pub async fn find(fingerprint: &[u8; 32], port: u16, loopback: bool) -> Option<Vec<Ipv4Addr>> {
        let daemon = Self::new(loopback).ok()?;
        let events = daemon.0.browse(SERVICE).ok()?;
        let expected = format!("{}.{SERVICE}", instance(fingerprint));
        while let Ok(event) = events.recv_async().await {
            if let ServiceEvent::ServiceResolved(info) = event
                && info.get_fullname().eq_ignore_ascii_case(&expected)
                && info.get_port() == port
            {
                let addresses: Vec<_> = info
                    .get_addresses_v4()
                    .into_iter()
                    .filter(|ip| local(*ip, loopback))
                    .take(4)
                    .collect();
                if !addresses.is_empty() {
                    return Some(addresses);
                }
            }
        }
        None
    }
}

// Dropping a ServiceDaemon handle alone doesn't stop its thread. In particular, a successful
// direct connection can cancel a lookup at any await point.
impl Drop for Discovery {
    fn drop(&mut self) {
        let _ = self.0.shutdown();
    }
}
