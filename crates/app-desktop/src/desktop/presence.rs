//! Background discovery services. Only an authenticated presence reply can
//! publish a device to the normal application.

use display_discovery::{Advertisement, NearbyBrowser, NearbyDevice, OperatingSystem};
use display_protocol::VERSION;
use display_transport::{
    Identity, TrustedPeer, fingerprint, is_local_route,
    presence::{
        Availability, DisplayOffer, MachinePlatform, OfferReply, PresenceEndpoint, PresenceReport,
        ReceiverScreen,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    net::{Ipv4Addr, SocketAddr},
    thread,
    time::{Duration, Instant},
};
use tokio::{
    runtime::Builder,
    sync::{mpsc, oneshot, watch},
    task::JoinSet,
    time::{sleep, sleep_until},
};

type Result<T = ()> = std::result::Result<T, Box<dyn Error + Send + Sync>>;
type Pin = [u8; 32];
type Devices = BTreeMap<Pin, AvailableDevice>;
const RECHECK: Duration = Duration::from_secs(14);
const ROUTE_RETRY: Duration = Duration::from_secs(2);
const LEASE: Duration = Duration::from_secs(28);
const REMOVED_GRACE: Duration = Duration::from_secs(6);
const TRUST_REFRESH: Duration = Duration::from_secs(60);
const MAX_PROBES: usize = 4;
const MAX_REQUESTS: usize = 8;

pub(super) struct IncomingOffer {
    pub offer: DisplayOffer,
    pub answer: oneshot::Sender<OfferReply>,
    pub closed: oneshot::Receiver<()>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct AvailableDevice {
    pub os: OperatingSystem,
    pub can_host: bool,
    pub can_receive: bool,
    pub addresses: Vec<SocketAddr>,
    pub screen: Option<ReceiverScreen>,
}

pub(super) struct Presence {
    // Trust notifications wake the worker without changing this generation.
    // A later trust notification must not overwrite a pending network restart.
    refresh: watch::Sender<u64>,
    devices: watch::Receiver<Devices>,
}

impl Presence {
    pub fn start(os: OperatingSystem) -> Result<(Self, mpsc::Receiver<IncomingOffer>)> {
        let (refresh, changes) = watch::channel(0);
        let (available, devices) = watch::channel(Devices::new());
        let (offers, incoming) = mpsc::channel(1);
        thread::Builder::new()
            .name("local-display-presence".into())
            .spawn(move || {
                let runtime = Builder::new_current_thread().enable_all().build();
                match runtime {
                    Ok(runtime) => runtime.block_on(supervise(os, changes, available, offers)),
                    Err(error) => tracing::warn!(%error, "could not initialize presence runtime"),
                }
            })?;
        Ok((Self { refresh, devices }, incoming))
    }

    pub fn snapshots(&self) -> watch::Receiver<Devices> {
        self.devices.clone()
    }

    /// Reload confirmed certificate roots and immediately remove revoked identities.
    pub fn refresh_trust(&self) {
        self.refresh.send_modify(|_| {});
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn restart_discovery(&self) {
        self.refresh
            .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
    }
}

pub(super) struct PairingDiscovery {
    _stop: oneshot::Sender<()>,
    devices: watch::Receiver<Vec<NearbyDevice>>,
}

impl PairingDiscovery {
    pub fn start() -> Result<Self> {
        let mut browser = NearbyBrowser::pairing()?;
        let (publish, devices) = watch::channel(Vec::new());
        let (stop, mut close) = oneshot::channel();
        thread::Builder::new()
            .name("local-display-pairing-discovery".into())
            .spawn(move || {
                let runtime = Builder::new_current_thread().enable_all().build();
                match runtime {
                    Ok(runtime) => runtime.block_on(async {
                        loop {
                            let change = tokio::select! {
                                _ = &mut close => break,
                                change = browser.changed() => change,
                            };
                            match change {
                                Ok(peers) => {
                                    publish.send_replace(peers);
                                }
                                Err(error) => {
                                    tracing::warn!(%error, "could not browse pairing invitations");
                                    break;
                                }
                            }
                        }
                    }),
                    Err(error) => tracing::warn!(%error, "could not initialize pairing browser"),
                }
            })?;
        Ok(Self {
            _stop: stop,
            devices,
        })
    }

    pub fn snapshots(&self) -> watch::Receiver<Vec<NearbyDevice>> {
        self.devices.clone()
    }
}

async fn supervise(
    os: OperatingSystem,
    mut changes: watch::Receiver<u64>,
    publish: watch::Sender<Devices>,
    offers: mpsc::Sender<IncomingOffer>,
) {
    let mut delay = Duration::from_secs(3);
    let mut identity = None;
    loop {
        let started = Instant::now();
        let stored = identity
            .take()
            .map_or_else(display_pairing::load_identity, Ok);
        let result = match stored {
            Ok(stored) => {
                let result = run(&stored, os, &mut changes, &publish, &offers).await;
                identity = Some(stored);
                result
            }
            Err(error) => Err(error.into()),
        };
        match result {
            Ok(()) => return,
            Err(error) => tracing::warn!(%error, "trusted discovery is temporarily unavailable"),
        }
        publish.send_if_modified(|previous| {
            let changed = !previous.is_empty();
            previous.clear();
            changed
        });
        if started.elapsed() > Duration::from_secs(60) {
            delay = Duration::from_secs(3);
        }
        tokio::select! {
            change = changes.changed() => if change.is_err() { return; },
            _ = sleep(delay) => {}
        }
        delay = (delay * 2).min(Duration::from_secs(30));
    }
}

async fn run(
    identity: &Identity,
    os: OperatingSystem,
    changes: &mut watch::Receiver<u64>,
    publish: &watch::Sender<Devices>,
    offers: &mpsc::Sender<IncomingOffer>,
) -> Result {
    let ours = fingerprint(identity.certificate_der());
    let local = Availability {
        platform: match os {
            OperatingSystem::Mac => MachinePlatform::Mac,
            OperatingSystem::Windows => MachinePlatform::Windows,
            OperatingSystem::Ios => MachinePlatform::Ios,
            OperatingSystem::IpadOs => MachinePlatform::IpadOs,
            OperatingSystem::Tvos => MachinePlatform::Tvos,
        },
        protocol_version: VERSION,
        can_host: os == OperatingSystem::Mac,
        can_receive: cfg!(any(target_os = "macos", target_arch = "x86_64")),
    };
    let mut endpoint = PresenceEndpoint::bind((Ipv4Addr::UNSPECIFIED, 0).into(), identity, local)?;
    let mut generation = *changes.borrow_and_update();
    let mut trust = read_trust(ours);
    endpoint.set_trusted(trust.values().cloned().collect())?;
    let mut browser = NearbyBrowser::presence()?;
    let mut advertisement = advertise(os, &endpoint, ours, &trust)?;
    let mut requests = JoinSet::new();
    let mut probes = JoinSet::new();
    let mut hints = Vec::new();
    let mut reachability = Reachability::default();
    let mut refreshed = Instant::now();
    loop {
        while probes.len() < MAX_PROBES
            && let Some((pin, address)) = reachability.next_probe(Instant::now())
        {
            let probe = endpoint.probe_with_screen(address, &trust[&pin]);
            probes.spawn(async move { (pin, address, probe.await.ok()) });
        }
        let refresh_at = refreshed + TRUST_REFRESH;
        let wake = reachability.next_deadline(probes.len() < MAX_PROBES, refresh_at);
        let reload = tokio::select! {
            change = changes.changed() => {
                if change.is_err() { return Ok(()); }
                true
            }
            new = browser.changed() => {
                hints = new?;
                reachability.reconcile(&trust, &hints, Instant::now());
                false
            }
            Some(result) = probes.join_next() => {
                let (pin, address, response) = result?;
                reachability.set_result(pin, address, response, Instant::now());
                false
            }
            Some(result) = requests.join_next() => {
                if let Err(error) = result
                    && !error.is_cancelled()
                {
                    return Err(error.into());
                }
                false
            }
            incoming = endpoint.next_request(), if requests.len() < MAX_REQUESTS => {
                let Some(incoming) = incoming else { return Ok(()) };
                let offers = offers.clone();
                requests.spawn(async move {
                    let _ = incoming.reply_with_offers(|offer| async move {
                        let (answer, decision) = oneshot::channel();
                        let (_session, closed) = oneshot::channel();
                        if offers.try_send(IncomingOffer { offer, answer, closed }).is_err() {
                            return OfferReply::Busy;
                        }
                        decision.await.unwrap_or(OfferReply::Busy)
                    }).await;
                });
                false
            }
            _ = sleep_until(wake.into()) => Instant::now() >= refresh_at,
        };
        if reload {
            refreshed = Instant::now();
            let current = *changes.borrow_and_update();
            let revised = read_trust(ours);
            if current != generation {
                // Queries and initial announcements can have been lost while
                // macOS awaited consent. Replace just the routing hints. Keep
                // the pinned endpoint and any in-flight session intact.
                generation = current;
                browser = NearbyBrowser::presence()?;
                advertisement.take();
                hints.clear();
                probes = JoinSet::new();
                reachability = Reachability::default();
                advertisement = advertise(os, &endpoint, ours, &revised)?;
                tracing::info!("resumed local discovery after network access changed");
            }
            if !revised.keys().eq(trust.keys()) {
                requests.abort_all();
                endpoint.set_trusted(revised.values().cloned().collect())?;
                if revised.is_empty() {
                    advertisement.take();
                } else if advertisement.is_none() {
                    advertisement = advertise(os, &endpoint, ours, &revised)?;
                }
                trust = revised;
                reachability.reconcile(&trust, &hints, Instant::now());
            }
        }
        let available = reachability.devices(Instant::now());
        publish.send_if_modified(|snapshot| {
            if *snapshot == available {
                return false;
            }
            *snapshot = available;
            true
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPLY: Availability = Availability {
        platform: MachinePlatform::Windows,
        protocol_version: VERSION,
        can_host: false,
        can_receive: true,
    };

    fn peer() -> TrustedPeer {
        let identity = Identity::generate().unwrap();
        let cert = identity.certificate_der();
        TrustedPeer::verify(cert, fingerprint(cert)).unwrap()
    }

    fn hint(pin: Pin, route: SocketAddr) -> NearbyDevice {
        NearbyDevice {
            // Both the name and purported OS are untrusted.
            name: "An arbitrary advertised name".to_owned(),
            os: OperatingSystem::Mac,
            addresses: vec![route],
            fingerprint: Some(pin),
        }
    }

    #[test]
    fn an_advertised_trusted_fingerprint_is_invisible_without_a_compatible_tls_reply() {
        let peer = peer();
        let pin = peer.fingerprint();
        let unpaired = [42; 32];
        let trusted = BTreeMap::from([(pin, peer)]);
        let route = ([192, 168, 12, 5], 9876).into();
        let now = Instant::now();
        let mut reachable = Reachability::default();
        reachable.reconcile(&trusted, &[hint(unpaired, route), hint(pin, route)], now);
        assert_eq!(reachable.next_probe(now), Some((pin, route)));
        assert_eq!(reachable.next_probe(now), None);
        assert!(reachable.devices(now).is_empty());

        let unsupported = Availability {
            protocol_version: VERSION + 1,
            ..REPLY
        };
        reachable.set_result(pin, route, Some((unsupported, None)), now);
        assert!(reachable.devices(now).is_empty());
        assert_eq!(reachable.next_probe(now), None);
        let retried = now + Duration::from_secs(2);
        assert_eq!(reachable.next_probe(retried), Some((pin, route)));
        reachable.set_result(pin, route, Some((REPLY, None)), retried);
        assert_eq!(
            reachable.devices(retried)[&pin],
            AvailableDevice {
                os: OperatingSystem::Windows,
                can_host: false,
                can_receive: true,
                addresses: vec![route],
                screen: None,
            }
        );
    }

    #[test]
    fn duplicate_hints_temporary_disappearance_and_revocation_do_not_change_trust() {
        let peer = peer();
        let pin = peer.fingerprint();
        let trusted = BTreeMap::from([(pin, peer)]);
        let route = ([192, 168, 12, 5], 9876).into();
        let now = Instant::now();
        let mut reachable = Reachability::default();
        let records = [hint(pin, route), hint(pin, route)];
        reachable.reconcile(&trusted, &records, now);
        assert_eq!(reachable.next_probe(now), Some((pin, route)));
        assert_eq!(reachable.next_probe(now), None);
        reachable.set_result(pin, route, Some((REPLY, None)), now);

        reachable.reconcile(&trusted, &[], now);
        let half_grace = now + REMOVED_GRACE / 2;
        assert!(reachable.devices(half_grace).contains_key(&pin));
        assert!(reachable.devices(now + REMOVED_GRACE).is_empty());

        let recovered = now + REMOVED_GRACE + Duration::from_secs(1);
        reachable.reconcile(&trusted, &records, recovered);
        assert_eq!(reachable.next_probe(recovered), Some((pin, route)));
        reachable.set_result(pin, route, Some((REPLY, None)), recovered);
        assert!(reachable.devices(recovered).contains_key(&pin));
        reachable.reconcile(&BTreeMap::new(), &records, recovered);
        assert!(reachable.devices(recovered).is_empty());
        assert_eq!(reachable.next_probe(recovered), None);
    }

    #[test]
    fn a_response_for_a_removed_route_does_not_publish_the_device() {
        let peer = peer();
        let pin = peer.fingerprint();
        let trusted = BTreeMap::from([(pin, peer)]);
        let old = ([192, 168, 12, 5], 9876).into();
        let new = ([192, 168, 12, 6], 9876).into();
        let now = Instant::now();
        let mut reachable = Reachability::default();
        reachable.reconcile(&trusted, &[hint(pin, old)], now);
        assert_eq!(reachable.next_probe(now), Some((pin, old)));
        reachable.reconcile(&trusted, &[hint(pin, new)], now);
        reachable.set_result(pin, old, Some((REPLY, None)), now);
        assert!(reachable.devices(now).is_empty());
    }

    #[test]
    fn a_fresh_port_does_not_inherit_a_dead_listeners_backoff() {
        let peer = peer();
        let pin = peer.fingerprint();
        let trusted = BTreeMap::from([(pin, peer)]);
        let old = ([192, 168, 12, 5], 9876).into();
        let new = ([192, 168, 12, 5], 9877).into();
        let mut now = Instant::now();
        let mut reachable = Reachability::default();
        reachable.reconcile(&trusted, &[hint(pin, old)], now);
        for seconds in [2, 4, 8, 16] {
            assert_eq!(reachable.next_probe(now), Some((pin, old)));
            reachable.set_result(pin, old, None, now);
            reachable.reconcile(&trusted, &[hint(pin, old)], now);
            let later = now + Duration::from_secs(seconds);
            assert_eq!(reachable.next_deadline(true, now + TRUST_REFRESH), later);
            if seconds < 16 {
                now = later;
            }
        }

        // A cached old service may coexist with the new one after foregrounding.
        let records = [hint(pin, old), hint(pin, new)];
        reachable.reconcile(&trusted, &records, now);
        reachable.reconcile(&trusted, &records, now + Duration::from_secs(1));
        assert_eq!(reachable.next_probe(now + Duration::from_secs(1)), None);
        let due = now + Duration::from_secs(2);
        assert_eq!(reachable.next_probe(due), Some((pin, new)));
        assert!(reachable.devices(due).is_empty());
        reachable.set_result(pin, new, Some((REPLY, None)), due);
        assert_eq!(reachable.devices(due)[&pin].addresses, [new]);
    }

    #[test]
    fn a_late_probe_failure_cannot_delay_or_skip_a_replacement_route() {
        let peer = peer();
        let pin = peer.fingerprint();
        let trusted = BTreeMap::from([(pin, peer)]);
        let old = ([192, 168, 12, 5], 9876).into();
        let new = ([192, 168, 12, 5], 9877).into();
        let other = ([192, 168, 12, 6], 9877).into();
        let now = Instant::now();
        let mut reachable = Reachability::default();
        reachable.reconcile(&trusted, &[hint(pin, old)], now);
        assert_eq!(reachable.next_probe(now), Some((pin, old)));
        for n in 0..10 {
            let t = now + Duration::from_millis(n * 100);
            reachable.reconcile(&trusted, &[], t);
            reachable.reconcile(&trusted, &[hint(pin, new), hint(pin, other)], t);
            assert_eq!(reachable.next_probe(t), None);
        }
        reachable.set_result(pin, old, None, now + Duration::from_secs(1));
        assert_eq!(reachable.next_probe(now + Duration::from_secs(1)), None);
        assert_eq!(
            reachable.next_probe(now + Duration::from_secs(2)),
            Some((pin, new))
        );
    }

    #[test]
    fn adding_a_secondary_interface_keeps_the_healthy_route_and_schedule() {
        let peer = peer();
        let pin = peer.fingerprint();
        let trusted = BTreeMap::from([(pin, peer)]);
        let healthy = ([192, 168, 12, 5], 9876).into();
        let other = ([10, 0, 0, 2], 9876).into();
        let now = Instant::now();
        let mut reachable = Reachability::default();
        reachable.reconcile(&trusted, &[hint(pin, healthy)], now);
        assert_eq!(reachable.next_probe(now), Some((pin, healthy)));
        reachable.set_result(pin, healthy, Some((REPLY, None)), now);
        reachable.reconcile(&trusted, &[hint(pin, healthy), hint(pin, other)], now);
        assert_eq!(
            reachable.next_deadline(true, now + TRUST_REFRESH),
            now + RECHECK
        );
        assert_eq!(reachable.next_probe(now + RECHECK), Some((pin, healthy)));
    }

    #[test]
    fn a_restarted_peer_with_the_same_ip_gets_its_new_presence_port_verified() {
        let peer = peer();
        let pin = peer.fingerprint();
        let trusted = BTreeMap::from([(pin, peer)]);
        let old = ([192, 168, 12, 5], 9876).into();
        let new = ([192, 168, 12, 5], 9877).into();
        let now = Instant::now();
        let mut reachable = Reachability::default();
        reachable.reconcile(&trusted, &[hint(pin, old)], now);
        assert_eq!(reachable.next_probe(now), Some((pin, old)));
        reachable.set_result(pin, old, Some((REPLY, None)), now);
        reachable.reconcile(&trusted, &[hint(pin, new)], now);

        let recheck = now + Duration::from_secs(2);
        assert_eq!(reachable.next_probe(recheck), Some((pin, new)));
        reachable.set_result(pin, new, Some((REPLY, None)), recheck);
        assert_eq!(reachable.devices(recheck)[&pin].addresses, [new]);
    }
}

fn read_trust(ours: Pin) -> BTreeMap<Pin, TrustedPeer> {
    display_pairing::trusted_fingerprints()
        .inspect_err(|error| tracing::warn!(%error, "could not read trusted devices"))
        .unwrap_or_default()
        .into_iter()
        .filter(|(pin, _)| *pin != ours)
        .filter_map(|(pin, device)| {
            let peer = display_pairing::load_trusted_peer(&device.label).ok()?;
            (peer.fingerprint() == pin).then_some((pin, peer))
        })
        .collect()
}

fn advertise(
    os: OperatingSystem,
    endpoint: &PresenceEndpoint,
    ours: Pin,
    trust: &BTreeMap<Pin, TrustedPeer>,
) -> Result<Option<Advertisement>> {
    if trust.is_empty() {
        return Ok(None);
    }
    Ok(Some(Advertisement::presence(
        os,
        endpoint.local_addr()?.port(),
        ours,
    )?))
}

#[derive(Default)]
struct Reachability(BTreeMap<Pin, PeerReachability>);

struct PeerReachability {
    candidates: Vec<SocketAddr>,
    verified: Option<(AvailableDevice, Instant)>,
    next_check: Instant,
    checking: bool,
    route_index: usize,
    failures: u8,
}

impl Reachability {
    fn next_deadline(&self, probe_capacity: bool, refresh: Instant) -> Instant {
        self.0.values().fold(refresh, |deadline, peer| {
            let with_expiry = match &peer.verified {
                Some((_, expiry)) => deadline.min(*expiry),
                None => deadline,
            };
            if probe_capacity && !peer.checking && !peer.candidates.is_empty() {
                with_expiry.min(peer.next_check)
            } else {
                with_expiry
            }
        })
    }

    fn reconcile(
        &mut self,
        trusted: &BTreeMap<Pin, TrustedPeer>,
        hints: &[NearbyDevice],
        now: Instant,
    ) {
        self.0.retain(|pin, _| trusted.contains_key(pin));
        let mut routes: BTreeMap<Pin, BTreeSet<SocketAddr>> = BTreeMap::new();
        for hint in hints {
            if let Some(pin) = hint.fingerprint
                && trusted.contains_key(&pin)
            {
                routes
                    .entry(pin)
                    .or_default()
                    .extend(hint.addresses.iter().copied().filter(|route| {
                        route.is_ipv4() && is_local_route(route.ip()) && !route.ip().is_loopback()
                    }));
            }
        }
        for pin in routes.keys() {
            self.0.entry(*pin).or_insert_with(|| PeerReachability {
                candidates: Vec::new(),
                verified: None,
                next_check: now,
                checking: false,
                route_index: 0,
                failures: 0,
            });
        }
        for (pin, peer) in &mut self.0 {
            let candidates: Vec<_> = routes.remove(pin).into_iter().flatten().collect();
            if peer.candidates != candidates {
                let previous = peer
                    .candidates
                    .get(peer.route_index)
                    .and_then(|route| candidates.iter().position(|candidate| candidate == route));
                if let Some((device, expires)) = &mut peer.verified
                    && !device
                        .addresses
                        .iter()
                        .any(|verified| candidates.contains(verified))
                {
                    *expires = (*expires).min(now + REMOVED_GRACE);
                    // Reauthenticate quickly if a recently verified device moves
                    // between interfaces during the goodbye grace period.
                    peer.next_check = peer.next_check.min(now + ROUTE_RETRY);
                }
                // A foregrounded receiver can advertise a new port before
                // the expired service disappears. Keep a healthy path, but
                // don't make a new listener inherit a failed path's backoff.
                peer.route_index = previous.unwrap_or_default();
                if (previous.is_none() || peer.failures != 0 || peer.verified.is_none())
                    && let Some(index) = candidates
                        .iter()
                        .position(|route| !peer.candidates.contains(route))
                {
                    peer.route_index = index;
                    peer.next_check = peer.next_check.min(now + ROUTE_RETRY);
                }
                peer.candidates = candidates;
            }
        }
    }

    fn next_probe(&mut self, now: Instant) -> Option<(Pin, SocketAddr)> {
        let (pin, peer) = self.0.iter_mut().find(|(_, peer)| {
            !peer.candidates.is_empty() && !peer.checking && now >= peer.next_check
        })?;
        let address = peer.candidates[peer.route_index];
        peer.checking = true;
        // Bound retries even if announcements repeatedly replace the route
        // while its previous TLS exchange is in flight.
        peer.next_check = now + ROUTE_RETRY;
        Some((*pin, address))
    }

    fn set_result(
        &mut self,
        pin: Pin,
        route: SocketAddr,
        response: Option<PresenceReport>,
        now: Instant,
    ) {
        let Some(peer) = self.0.get_mut(&pin) else {
            return;
        };
        peer.checking = false;
        let Some(index) = peer
            .candidates
            .iter()
            .position(|candidate| *candidate == route)
        else {
            return;
        };
        if let Some((response, screen)) =
            response.filter(|(value, _)| value.protocol_version == VERSION)
        {
            let os = match response.platform {
                MachinePlatform::Mac => OperatingSystem::Mac,
                MachinePlatform::Windows => OperatingSystem::Windows,
                MachinePlatform::Ios => OperatingSystem::Ios,
                MachinePlatform::IpadOs => OperatingSystem::IpadOs,
                MachinePlatform::Tvos => OperatingSystem::Tvos,
            };
            peer.verified = Some((
                AvailableDevice {
                    os,
                    can_host: response.can_host,
                    can_receive: response.can_receive,
                    addresses: vec![route],
                    screen,
                },
                now + LEASE,
            ));
            peer.next_check = now + RECHECK;
            peer.route_index = index;
            peer.failures = 0;
        } else if peer.route_index == index {
            peer.failures = (peer.failures + 1).min(4);
            peer.next_check = now + Duration::from_secs(1 << peer.failures);
            peer.route_index = (index + 1) % peer.candidates.len();
        }
    }

    fn devices(&mut self, now: Instant) -> Devices {
        self.0.retain(|_, peer| {
            if peer
                .verified
                .as_ref()
                .is_some_and(|(_, expires)| now >= *expires)
            {
                peer.verified = None;
            }
            peer.verified.is_some()
                || !peer.candidates.is_empty()
                || peer.checking
                || now < peer.next_check
        });
        self.0
            .iter()
            .filter_map(|(pin, peer)| {
                peer.verified
                    .as_ref()
                    .map(|(device, _)| (*pin, device.clone()))
            })
            .collect()
    }
}

#[cfg(test)]
mod policy_tests {
    use super::*;

    #[test]
    fn a_trust_reload_cannot_swallow_a_pending_network_restart() {
        let (refresh, mut events) = watch::channel(0);
        let (_, devices) = watch::channel(Devices::new());
        let presence = Presence { refresh, devices };
        presence.refresh_trust();
        assert_eq!(*events.borrow_and_update(), 0);
        presence.restart_discovery();
        presence.refresh_trust();
        assert_eq!(*events.borrow_and_update(), 1);
        assert!(!events.has_changed().unwrap());
        assert!(presence.devices.borrow().is_empty());
    }
}
