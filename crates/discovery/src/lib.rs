//! Short DNS-SD scans. Every record and address supplied by DNS-SD is untrusted.

use mdns_sd::{ResolvedService, ScopedIp, ServiceDaemon, ServiceEvent};
use std::{
    collections::BTreeMap,
    net::{SocketAddr, SocketAddrV6},
    time::{Duration, Instant},
};
use thiserror::Error;

pub const SERVICE_TYPE: &str = "_ldisplay._udp.local.";
const SCAN_TIME: Duration = Duration::from_secs(3);
const MAX_PEERS: usize = 32;
const MAX_ROUTES: usize = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperatingSystem {
    Mac,
    Windows,
}

impl OperatingSystem {
    pub fn label(self) -> &'static str {
        match self {
            Self::Mac => "macOS",
            Self::Windows => "Windows",
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct NearbyDevice {
    pub name: String,
    pub os: OperatingSystem,
    pub addresses: Vec<SocketAddr>,
}

#[derive(Debug, Error)]
pub enum DiscoveryError {
    #[error("local discovery could not use multicast DNS")]
    Multicast(#[from] mdns_sd::Error),
    #[error("local discovery stopped before the scan finished")]
    Stopped,
}

/// Run on a worker thread. Results are connection hints and expire on the next scan.
pub fn scan() -> Result<Vec<NearbyDevice>, DiscoveryError> {
    let daemon = ServiceDaemon::new()?;
    let result = collect(&daemon, SCAN_TIME);
    let shutdown = daemon.shutdown();
    let peers = result?;
    shutdown?;
    Ok(peers)
}

fn collect(
    daemon: &ServiceDaemon,
    duration: Duration,
) -> Result<Vec<NearbyDevice>, DiscoveryError> {
    let events = daemon.browse(SERVICE_TYPE)?;
    let deadline = Instant::now() + duration;
    let mut peers = BTreeMap::new();
    while Instant::now() < deadline {
        let Ok(event) = events.recv_deadline(deadline) else {
            if Instant::now() < deadline {
                return Err(DiscoveryError::Stopped);
            }
            break;
        };
        match event {
            ServiceEvent::ServiceResolved(service) => {
                if let Some(peer) = parse_device(&service) {
                    let key = service.get_fullname().to_ascii_lowercase();
                    if peers.len() < MAX_PEERS || peers.contains_key(&key) {
                        peers.insert(key, peer);
                    }
                }
            }
            ServiceEvent::ServiceRemoved(_, fullname) => {
                peers.remove(&fullname.to_ascii_lowercase());
            }
            ServiceEvent::SearchStopped(_) => return Err(DiscoveryError::Stopped),
            _ => {}
        }
    }
    Ok(peers.into_values().collect())
}

fn parse_device(record: &ResolvedService) -> Option<NearbyDevice> {
    if record.get_property_val_str("v")?.parse::<u16>().ok()? != display_protocol::VERSION
        || record.get_port() == 0
    {
        return None;
    }
    let name = record.get_property_val_str("name")?.trim();
    if name.is_empty() || name.len() > 63 || name.chars().any(char::is_control) {
        return None;
    }
    let os = match record.get_property_val_str("os")? {
        "macos" => OperatingSystem::Mac,
        "windows" => OperatingSystem::Windows,
        _ => return None,
    };

    let port = record.get_port();
    let mut addresses = Vec::new();
    for address in record.get_addresses() {
        let ip = address.to_ip_addr();
        if ip.is_unspecified() || ip.is_multicast() {
            continue;
        }
        let route = match address {
            ScopedIp::V4(v4) if !v4.addr().is_broadcast() => SocketAddr::new(ip, port),
            ScopedIp::V6(v6) if v6.addr().is_unicast_link_local() && v6.scope_id().index == 0 => {
                continue;
            }
            ScopedIp::V6(v6) => {
                let scope = if v6.addr().is_unicast_link_local() {
                    v6.scope_id().index
                } else {
                    0
                };
                SocketAddrV6::new(*v6.addr(), port, 0, scope).into()
            }
            _ => continue,
        };
        if !addresses.contains(&route) {
            addresses.push(route);
        }
        if addresses.len() == MAX_ROUTES {
            break;
        }
    }
    addresses.sort_unstable();
    (!addresses.is_empty()).then(|| NearbyDevice {
        name: name.into(),
        os,
        addresses,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdns_sd::{IfKind, ServiceInfo};
    use std::net::{IpAddr, Ipv4Addr, UdpSocket};

    #[test]
    fn resolves_loopback_service_and_ignores_incompatible_advertisement() {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = socket.local_addr().unwrap().port();
        drop(socket);
        let advertiser = ServiceDaemon::new_with_port(port).unwrap();
        let browser = ServiceDaemon::new_with_port(port).unwrap();
        for daemon in [&advertiser, &browser] {
            daemon.disable_interface(IfKind::All).unwrap();
            daemon.enable_interface(IfKind::LoopbackV4).unwrap();
        }
        let tag = std::process::id();
        for (instance, version) in [("compatible", "1"), ("future", "42")] {
            let record = ServiceInfo::new(
                SERVICE_TYPE,
                &format!("{instance}-{tag}"),
                &format!("local-display-test-{tag}.local."),
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                5201,
                &[("name", instance), ("os", "macos"), ("v", version)][..],
            )
            .unwrap();
            advertiser.register(record).unwrap();
        }
        let peers = collect(&browser, SCAN_TIME).unwrap();
        advertiser.shutdown().unwrap();
        browser.shutdown().unwrap();
        assert_eq!(
            peers,
            vec![NearbyDevice {
                name: "compatible".into(),
                os: OperatingSystem::Mac,
                addresses: vec![SocketAddr::from(([127, 0, 0, 1], 5201))],
            }]
        );
    }
}
