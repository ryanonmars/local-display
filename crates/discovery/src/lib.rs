//! DNS-SD routing hints. Advertisements never authenticate a device.

use mdns_sd::{ResolvedService, ScopedIp, ServiceDaemon, ServiceEvent, ServiceInfo};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::{SocketAddr, SocketAddrV6},
    time::{Duration, Instant},
};
use thiserror::Error;

pub const SERVICE_TYPE: &str = "_ldisplay._udp.local.";
const PAIRING_SERVICE_TYPE: &str = "_ldpair._tcp.local.";
const PRESENCE_SERVICE_TYPE: &str = "_ldpresence._udp.local.";
const SCAN_TIME: Duration = Duration::from_secs(3);
const MAX_PEERS: usize = 32;
const MAX_ROUTES: usize = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperatingSystem {
    Mac,
    Windows,
    Ios,
    IpadOs,
    Tvos,
}

impl OperatingSystem {
    pub fn is_mobile(self) -> bool {
        matches!(self, Self::Ios | Self::IpadOs)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mac => "macOS",
            Self::Windows => "Windows",
            Self::Ios => "iOS",
            Self::IpadOs => "iPadOS",
            Self::Tvos => "tvOS",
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
    /// Advertise only a routing hint. The friendly name stays in explicit pairing.
    pub fn presence(
        os: OperatingSystem,
        port: u16,
        fingerprint: [u8; 32],
    ) -> Result<Self, DiscoveryError> {
        Self::register_identity(
            ServiceDaemon::new()?,
            PRESENCE_SERVICE_TYPE,
            "Local Display",
            os,
            port,
            fingerprint,
        )
    }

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
        Self::register_identity(daemon, PAIRING_SERVICE_TYPE, name, os, port, fingerprint)
    }

    fn register_identity(
        daemon: ServiceDaemon,
        service_type: &str,
        name: &str,
        os: OperatingSystem,
        port: u16,
        fingerprint: [u8; 32],
    ) -> Result<Self, DiscoveryError> {
        let fingerprint: String = fingerprint
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let prefix = if service_type == PRESENCE_SERVICE_TYPE {
            "ldp"
        } else {
            "ld"
        };
        // Different hostnames keep a pairing goodbye from withdrawing the
        // address record of a separate, still-running presence endpoint.
        let label = format!("{prefix}-{}", &fingerprint[..32]);
        daemon.disable_interface(mdns_sd::IfKind::IPv6)?;
        let mut record = ServiceInfo::new(
            service_type,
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
        if service_type == PAIRING_SERVICE_TYPE {
            // A peer that goes to sleep or exits abruptly cannot send a goodbye.
            record.set_host_ttl(60)?;
            record.set_other_ttl(60)?;
        }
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

/// A long-lived subscription that coalesces duplicate records and reports
/// meaningful changes to the set of untrusted hints.
pub struct NearbyBrowser {
    daemon: ServiceDaemon,
    events: mdns_sd::Receiver<ServiceEvent>,
    records: BTreeMap<String, NearbyDevice>,
    snapshot: Vec<NearbyDevice>,
}

impl NearbyBrowser {
    pub fn pairing() -> Result<Self, DiscoveryError> {
        Self::new(ServiceDaemon::new()?, PAIRING_SERVICE_TYPE)
    }

    pub fn presence() -> Result<Self, DiscoveryError> {
        Self::new(ServiceDaemon::new()?, PRESENCE_SERVICE_TYPE)
    }

    /// Isolate a diagnostic browse from the same peer on the developer cable.
    /// Use the ordinary service type, parsing and trust hints.
    #[cfg(debug_assertions)]
    pub fn presence_on_interface(interface: &str) -> Result<Self, DiscoveryError> {
        let daemon = ServiceDaemon::new()?;
        if let Err(error) = daemon
            .disable_interface(mdns_sd::IfKind::All)
            .and_then(|()| daemon.enable_interface(mdns_sd::IfKind::Name(interface.to_owned())))
        {
            let _ = daemon.shutdown();
            return Err(error.into());
        }
        Self::new(daemon, PRESENCE_SERVICE_TYPE)
    }

    fn new(daemon: ServiceDaemon, service: &str) -> Result<Self, DiscoveryError> {
        let events = match daemon
            .disable_interface(mdns_sd::IfKind::IPv6)
            .and_then(|()| daemon.browse(service))
        {
            Ok(events) => events,
            Err(error) => {
                let _ = daemon.shutdown();
                return Err(error.into());
            }
        };
        Ok(Self {
            daemon,
            events,
            records: BTreeMap::new(),
            snapshot: Vec::new(),
        })
    }

    pub async fn changed(&mut self) -> Result<Vec<NearbyDevice>, DiscoveryError> {
        loop {
            let event = self
                .events
                .recv_async()
                .await
                .map_err(|_| DiscoveryError::Stopped)?;
            if let Some(peers) = self.apply(event)? {
                return Ok(peers);
            }
        }
    }

    fn apply(&mut self, event: ServiceEvent) -> Result<Option<Vec<NearbyDevice>>, DiscoveryError> {
        match event {
            ServiceEvent::ServiceResolved(service) => {
                let key = service.get_fullname().to_ascii_lowercase();
                if let Some(peer) = parse_device(&service, true) {
                    if self.records.len() < MAX_PEERS || self.records.contains_key(&key) {
                        self.records.insert(key, peer);
                    }
                } else {
                    self.records.remove(&key);
                }
            }
            ServiceEvent::ServiceRemoved(_, fullname) => {
                self.records.remove(&fullname.to_ascii_lowercase());
            }
            ServiceEvent::SearchStopped(_) => return Err(DiscoveryError::Stopped),
            _ => return Ok(None),
        }
        let peers = coalesce(self.records.values());
        if peers == self.snapshot {
            return Ok(None);
        }
        self.snapshot.clone_from(&peers);
        Ok(Some(peers))
    }
}

impl Drop for NearbyBrowser {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

fn coalesce<'a>(records: impl Iterator<Item = &'a NearbyDevice>) -> Vec<NearbyDevice> {
    let mut peers: BTreeMap<_, NearbyDevice> = BTreeMap::new();
    for record in records {
        let peer = peers
            .entry(record.fingerprint)
            .or_insert_with(|| record.clone());
        peer.addresses.extend(record.addresses.iter().copied());
        peer.addresses.sort_unstable();
        peer.addresses.dedup();
        peer.addresses.truncate(MAX_ROUTES);
    }
    peers.into_values().collect()
}

impl OperatingSystem {
    fn property(self) -> &'static str {
        match self {
            Self::Mac => "macos",
            Self::Windows => "windows",
            Self::Ios => "ios",
            Self::IpadOs => "ipados",
            Self::Tvos => "tvos",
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
        "ios" => OperatingSystem::Ios,
        "ipados" => OperatingSystem::IpadOs,
        "tvos" => OperatingSystem::Tvos,
        _ => return None,
    };
    let fingerprint = if pairing {
        Some(parse_fingerprint(record.get_property_val_str("fp")?)?)
    } else {
        None
    };

    let port = record.get_port();
    let mut addresses = BTreeSet::new();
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
        addresses.insert(route);
        if addresses.len() > MAX_ROUTES {
            addresses.pop_last();
        }
    }
    (!addresses.is_empty()).then(|| NearbyDevice {
        name: name.into(),
        os,
        addresses: addresses.into_iter().collect(),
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

    #[test]
    fn persistent_browser_observes_departure_and_return_without_rescanning() {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = socket.local_addr().unwrap().port();
        drop(socket);
        let daemon = || {
            let daemon = ServiceDaemon::new_with_port(port).unwrap();
            daemon.disable_interface(IfKind::All).unwrap();
            daemon.enable_interface(IfKind::LoopbackV4).unwrap();
            daemon
        };
        let mut browser = NearbyBrowser::new(daemon(), PRESENCE_SERVICE_TYPE).unwrap();
        let pin = [71; 32];
        let announce = |port| {
            Advertisement::register_identity(
                daemon(),
                PRESENCE_SERVICE_TYPE,
                "Local Display",
                OperatingSystem::Mac,
                port,
                pin,
            )
            .unwrap()
        };
        fn next(browser: &mut NearbyBrowser) -> Vec<NearbyDevice> {
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                let event = browser.events.recv_deadline(deadline).unwrap();
                if let Some(snapshot) = browser.apply(event).unwrap() {
                    return snapshot;
                }
            }
        }

        let advertisement = announce(5200);
        assert_eq!(next(&mut browser)[0].addresses[0].port(), 5200);
        drop(advertisement);
        assert!(next(&mut browser).is_empty());
        let _replacement = announce(5201);
        let snapshot = next(&mut browser);
        assert_eq!(snapshot[0].fingerprint, Some(pin));
        assert_eq!(snapshot[0].addresses[0].port(), 5201);
    }

    #[test]
    fn duplicate_advertisements_coalesce_by_fingerprint_and_route() {
        let hint = NearbyDevice {
            name: "Local Display".into(),
            os: OperatingSystem::Windows,
            addresses: vec![([10, 0, 0, 12], 5678).into()],
            fingerprint: Some([41; 32]),
        };
        assert_eq!(coalesce([&hint, &hint, &hint].into_iter()), vec![hint]);
    }
}
