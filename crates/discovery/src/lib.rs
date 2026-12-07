//! Short DNS-SD scans. Every record and address supplied by DNS-SD is untrusted.

use mdns_sd::{ResolvedService, ScopedIp, ServiceDaemon, ServiceEvent, ServiceInfo};
use std::{
    collections::BTreeMap,
    net::{SocketAddr, SocketAddrV6},
    time::{Duration, Instant},
};
use thiserror::Error;

pub const SERVICE_TYPE: &str = "_ldisplay._udp.local.";
const PAIRING_SERVICE_TYPE: &str = "_ldpair._tcp.local.";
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NearbyDevice {
    pub name: String,
    pub os: OperatingSystem,
    pub addresses: Vec<SocketAddr>,
    pub fingerprint: Option<[u8; 32]>,
}

#[derive(Debug, Error)]
pub enum DiscoveryError {
    #[error("local discovery could not use multicast DNS")]
    Multicast(#[from] mdns_sd::Error),
    #[error("local discovery stopped before the scan finished")]
    Stopped,
}

pub struct Advertisement {
    daemon: ServiceDaemon,
    fullname: String,
}

impl Advertisement {
    pub fn pairing(
        name: &str,
        os: OperatingSystem,
        port: u16,
        fingerprint: [u8; 32],
    ) -> Result<Self, DiscoveryError> {
        Self::register_pairing(ServiceDaemon::new()?, name, os, port, fingerprint)
    }

    fn register_pairing(
        daemon: ServiceDaemon,
        name: &str,
        os: OperatingSystem,
        port: u16,
        fingerprint: [u8; 32],
    ) -> Result<Self, DiscoveryError> {
        let fingerprint: String = fingerprint
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let label = format!("ld-{}", &fingerprint[..32]);
        daemon.disable_interface(mdns_sd::IfKind::IPv6)?;
        let record = ServiceInfo::new(
            PAIRING_SERVICE_TYPE,
            &label,
            &format!("{label}.local."),
            "",
            port,
            &[
                ("name", name),
                ("os", os.property()),
                ("v", "1"),
                ("fp", &fingerprint),
            ][..],
        )?
        .enable_addr_auto();
        Self::publish(daemon, record)
    }

    /// Advertise the specific listener address. A discovery record never confers trust.
    pub fn start(
        name: &str,
        os: OperatingSystem,
        address: SocketAddr,
    ) -> Result<Self, DiscoveryError> {
        Self::register(ServiceDaemon::new()?, name, os, address)
    }

    fn register(
        daemon: ServiceDaemon,
        name: &str,
        os: OperatingSystem,
        address: SocketAddr,
    ) -> Result<Self, DiscoveryError> {
        let suffix = address.ip().to_string().replace(['.', ':'], "-");
        let label = format!("ld-{suffix}-{}", address.port());
        let version = display_protocol::VERSION.to_string();
        let record = ServiceInfo::new(
            SERVICE_TYPE,
            &label,
            &format!("{label}.local."),
            address.ip(),
            address.port(),
            &[("name", name), ("os", os.property()), ("v", &version)][..],
        )?;
        Self::publish(daemon, record)
    }

    fn publish(daemon: ServiceDaemon, record: ServiceInfo) -> Result<Self, DiscoveryError> {
        let fullname = record.get_fullname().to_owned();
        if let Err(error) = daemon.register(record) {
            let _ = daemon.shutdown();
            return Err(error.into());
        }
        Ok(Self { daemon, fullname })
    }
}

impl OperatingSystem {
    fn property(self) -> &'static str {
        match self {
            Self::Mac => "macos",
            Self::Windows => "windows",
        }
    }
}

impl Drop for Advertisement {
    fn drop(&mut self) {
        if let Ok(result) = self.daemon.unregister(&self.fullname) {
            let _ = result.recv_timeout(Duration::from_millis(250));
        }
        let _ = self.daemon.shutdown();
    }
}

/// Run on a worker thread. Results are connection hints and expire on the next scan.
pub fn scan() -> Result<Vec<NearbyDevice>, DiscoveryError> {
    scan_service(SERVICE_TYPE)
}

pub fn scan_pairing() -> Result<Vec<NearbyDevice>, DiscoveryError> {
    scan_service(PAIRING_SERVICE_TYPE)
}

fn scan_service(service: &str) -> Result<Vec<NearbyDevice>, DiscoveryError> {
    let daemon = ServiceDaemon::new()?;
    let result = collect(&daemon, service, SCAN_TIME);
    let shutdown = daemon.shutdown();
    let peers = result?;
    shutdown?;
    Ok(peers)
}

fn collect(
    daemon: &ServiceDaemon,
    service_type: &str,
    duration: Duration,
) -> Result<Vec<NearbyDevice>, DiscoveryError> {
    let events = daemon.browse(service_type)?;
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
                if let Some(peer) = parse_device(&service, service_type == PAIRING_SERVICE_TYPE) {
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

fn parse_device(record: &ResolvedService, pairing: bool) -> Option<NearbyDevice> {
    let version = if pairing {
        1
    } else {
        display_protocol::VERSION
    };
    if record.get_property_val_str("v")?.parse::<u16>().ok()? != version || record.get_port() == 0 {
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
    let fingerprint = if pairing {
        Some(parse_fingerprint(record.get_property_val_str("fp")?)?)
    } else {
        None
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
        fingerprint,
    })
}

fn parse_fingerprint(value: &str) -> Option<[u8; 32]> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut fingerprint = [0; 32];
    for (index, byte) in fingerprint.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(fingerprint)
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
        let address = SocketAddr::from(([127, 0, 0, 1], 5201));
        let compatible = Advertisement::register(
            advertiser.clone(),
            "compatible",
            OperatingSystem::Mac,
            address,
        )
        .unwrap();
        let future = ServiceInfo::new(
            SERVICE_TYPE,
            &format!("future-{tag}"),
            &format!("local-display-test-{tag}.local."),
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            5201,
            &[("name", "future"), ("os", "macos"), ("v", "42")][..],
        )
        .unwrap();
        advertiser.register(future).unwrap();
        let peers = collect(&browser, SERVICE_TYPE, SCAN_TIME).unwrap();
        drop(compatible);
        browser.shutdown().unwrap();
        assert_eq!(
            peers,
            vec![NearbyDevice {
                name: "compatible".into(),
                os: OperatingSystem::Mac,
                addresses: vec![address],
                fingerprint: None,
            }]
        );
    }

    #[test]
    fn resolves_pairing_routes_with_the_advertised_identity_hint() {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = socket.local_addr().unwrap().port();
        drop(socket);
        let advertiser = ServiceDaemon::new_with_port(port).unwrap();
        let browser = ServiceDaemon::new_with_port(port).unwrap();
        for daemon in [&advertiser, &browser] {
            daemon.disable_interface(IfKind::All).unwrap();
            daemon.enable_interface(IfKind::LoopbackV4).unwrap();
        }
        let pin = [42; 32];
        let advert = Advertisement::register_pairing(
            advertiser,
            "Pairing test",
            OperatingSystem::Windows,
            45819,
            pin,
        )
        .unwrap();
        let peers = collect(&browser, PAIRING_SERVICE_TYPE, SCAN_TIME).unwrap();
        drop(advert);
        browser.shutdown().unwrap();
        assert_eq!(
            peers,
            vec![NearbyDevice {
                name: "Pairing test".into(),
                os: OperatingSystem::Windows,
                addresses: vec![SocketAddr::from(([127, 0, 0, 1], 45819))],
                fingerprint: Some(pin),
            }]
        );
    }
}
