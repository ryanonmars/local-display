use super::{Callbacks, video::NativeSink};
use display_pairing::{PairedDevice, TrustStore, load_identity};
use display_protocol::{DISPLAY_PORT, DisplayMode, SessionKind, TELEVISION_RESOLUTIONS, VERSION};
use display_receiver::{
    MOBILE_REFRESH_RATES, ReceiverProgress, Request, SessionResult, TABLET_EXTENSIONS, run_with,
    supports_standard_mobile_mode,
};
use display_transport::{
    Identity, PairedEndpoint, TrustedPeer, fingerprint, is_local_route,
    pairing::{self, APPROVAL_TIME, IncomingPairing},
    presence::{
        Availability, DisplayOffer, MachinePlatform, OfferReply, PresenceEndpoint, ReceiverScreen,
    },
};
use serde::Deserialize;
use serde_json::json;
use std::{
    cell::Cell,
    collections::BTreeMap,
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    rc::Rc,
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot, watch},
    task::{JoinHandle, JoinSet, spawn_local},
    time::{Instant, timeout},
};

const PAIRING_WINDOW: Duration = Duration::from_secs(120);
const MAX_PRESENCE_REQUESTS: usize = 8;
const LOCAL: (Ipv4Addr, u16) = (Ipv4Addr::UNSPECIFIED, 0);
type Pin = [u8; 32];
type Trust = BTreeMap<Pin, (PairedDevice, TrustedPeer)>;

pub(crate) struct Config {
    pub path: PathBuf,
    pub name: String,
    pub platform: MachinePlatform,
    pub auto_accept: bool,
    pub hardware_available: bool,
}

impl Config {
    fn supports_offer(&self, kind: SessionKind, mode: DisplayMode) -> bool {
        if self.platform == MachinePlatform::Tvos {
            return self.hardware_available
                && mode.matches_presets(&TELEVISION_RESOLUTIONS, &MOBILE_REFRESH_RATES);
        }
        // Only an explicit iPad extension can select these additional modes.
        self.hardware_available
            && (supports_standard_mobile_mode(mode)
                || (self.platform == MachinePlatform::IpadOs
                    && kind == SessionKind::Extend
                    && mode.matches_presets(&TABLET_EXTENSIONS, &MOBILE_REFRESH_RATES)))
    }
}

#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Command {
    SetScreen {
        width: u16,
        height: u16,
        portrait: bool,
    },
    SetAutomatic {
        enabled: bool,
    },
    SetPairing {
        enabled: bool,
    },
    Pair {
        routes: Vec<SocketAddr>,
        pin: Option<String>,
    },
    ConfirmPairing {
        id: u64,
        approve: bool,
    },
    AcceptOffer {
        id: u64,
        approve: bool,
    },
    Forget {
        pin: String,
    },
    Disconnect,
}

struct Incoming {
    offer: DisplayOffer,
    decision: oneshot::Sender<OfferReply>,
}

struct Session {
    pin: Pin,
    stop: watch::Sender<bool>,
    job: JoinHandle<()>,
}

type Decisions = watch::Sender<Option<(u64, bool)>>;

struct Pairing {
    job: JoinHandle<SessionResult>,
    outgoing: mpsc::Sender<PairRoute>,
    decision: Decisions,
}

struct PairRoute {
    routes: Vec<SocketAddr>,
    pin: Option<Pin>,
}

fn parse_pin(value: &str) -> Option<Pin> {
    let mut pin = [0; 32];
    hex::decode_to_slice(value, &mut pin).ok()?;
    Some(pin)
}

fn pairing_routes(routes: Vec<SocketAddr>) -> Vec<SocketAddr> {
    routes
        .into_iter()
        .take(8)
        .filter(|route| route.port() != 0 && route.is_ipv4() && is_local_route(route.ip()))
        .collect()
}

fn next_id(ids: &Cell<u64>) -> u64 {
    let id = ids.get() + 1;
    ids.set(id);
    id
}

fn refresh(
    store: &TrustStore,
    ours: Pin,
    endpoint: &mut PresenceEndpoint,
    callbacks: Callbacks,
) -> SessionResult<Trust> {
    let mut trust = Trust::new();
    for (pin, device) in store.fingerprints()? {
        if pin != ours {
            let peer = store.get(&device.label)?;
            trust.insert(pin, (device, peer));
        }
    }
    endpoint.set_trusted(trust.values().map(|(_, peer)| peer.clone()).collect())?;
    let devices: Vec<_> = trust
        .iter()
        .map(|(pin, (device, _))| {
            json!({"pin": hex::encode(pin), "name": device.name, "platform": device.platform})
        })
        .collect();
    callbacks.emit(json!({"kind": "trusted", "trusted": devices}));
    Ok(trust)
}

pub(crate) async fn run(
    config: Config,
    callbacks: Callbacks,
    commands: mpsc::Receiver<Command>,
    close: watch::Receiver<bool>,
) -> SessionResult {
    run_with_identity(
        config,
        callbacks,
        commands,
        close,
        Rc::new(load_identity()?),
    )
    .await
}

async fn run_with_identity(
    config: Config,
    callbacks: Callbacks,
    mut commands: mpsc::Receiver<Command>,
    mut close: watch::Receiver<bool>,
    identity: Rc<Identity>,
) -> SessionResult {
    let ours = fingerprint(identity.certificate_der());
    let mut auto = config.auto_accept;
    let store = if config.platform == MachinePlatform::Tvos {
        #[cfg(target_os = "tvos")]
        {
            Rc::new(TrustStore::in_device_keychain())
        }
        #[cfg(not(target_os = "tvos"))]
        {
            Rc::new(TrustStore::at_data_dir(&config.path))
        }
    } else {
        Rc::new(TrustStore::at_data_dir(&config.path))
    };
    let mut endpoint = PresenceEndpoint::bind(
        LOCAL.into(),
        &identity,
        Availability {
            platform: config.platform,
            protocol_version: VERSION,
            can_host: false,
            can_receive: config.hardware_available,
        },
    )?;
    let mut trust = refresh(&store, ours, &mut endpoint, callbacks)?;
    callbacks.emit(json!({
        "kind": "ready",
        "port": endpoint.local_addr()?.port(),
        "pin": hex::encode(ours),
        "receiving_available": config.hardware_available,
    }));
    let (incoming, mut offers) = mpsc::channel::<Incoming>(1);
    let mut requests = JoinSet::new();
    let mut pairing: Option<Pairing> = None;
    let mut session: Option<Session> = None;
    let mut pending: Option<(u64, Incoming)> = None;
    let ids = Rc::new(Cell::new(0));
    let (trust_update, mut trust_changed) = mpsc::channel(1);

    loop {
        tokio::select! {
            biased;
            _ = close.wait_for(|closed| *closed) => break,
            Some(()) = trust_changed.recv() => {
                trust = refresh(&store, ours, &mut endpoint, callbacks)?;
                if let Some(active) = pairing.take() {
                    active.job.abort();
                    let _ = active.job.await;
                }
            }
            Some(command) = commands.recv() => match command {
                Command::SetScreen { width, height, portrait } => {
                    endpoint.set_screen(ReceiverScreen {
                        width,
                        height,
                        portrait,
                        tablet_extensions: config.platform == MachinePlatform::IpadOs,
                    });
                }
                Command::SetAutomatic { enabled } => auto = enabled,
                Command::SetPairing { enabled: true } if pairing.is_none() => {
                    pairing = Some(start_pairing(
                        Rc::clone(&identity), Rc::clone(&store), config.name.clone(),
                        Rc::clone(&ids), callbacks, trust_update.clone(),
                    ).await?);
                }
                Command::SetPairing { enabled: false } => {
                    if let Some(active) = pairing.take() {
                        active.job.abort();
                        let _ = active.job.await;
                    }
                    callbacks.emit(json!({"kind": "pairing_port", "port": 0}));
                }
                Command::SetPairing { .. } => {}
                Command::Pair { routes, pin } => {
                    if let Some(pairing) = &pairing {
                        let routes = pairing_routes(routes);
                        let advertised = pin.as_deref().and_then(parse_pin);
                        if routes.is_empty() || (pin.is_some() && advertised.is_none())
                            || advertised.is_some_and(|pin| pin == ours || trust.contains_key(&pin))
                        {
                            callbacks.emit(json!({"kind": "pair_error", "message": "Select a new nearby device or enter a local address."}));
                        } else {
                            let _ = pairing.outgoing.try_send(PairRoute { routes, pin: advertised });
                        }
                    }
                }
                Command::ConfirmPairing { id, approve } => {
                    if let Some(pairing) = &pairing {
                        pairing.decision.send_replace(Some((id, approve)));
                    }
                }
                Command::AcceptOffer { id, approve } => {
                    if pending.as_ref().is_some_and(|(current, _)| *current == id) {
                        let (_, incoming) = pending.take().expect("confirmed pending");
                        if approve {
                            session = accept(incoming, &identity, &trust, callbacks);
                        } else {
                            let _ = incoming.decision.send(OfferReply::Declined);
                            callbacks.emit(json!({"kind": "offer_ended", "id": id}));
                        }
                    }
                }
                Command::Forget { pin } => {
                    if let Some(pin) = parse_pin(&pin) {
                        if let Err(error) = store.forget_fingerprint(pin) {
                            callbacks.emit(json!({"kind": "error", "message": error.to_string()}));
                            continue;
                        }
                        if let Some(active) = &session && active.pin == pin {
                            active.stop.send_replace(true);
                        }
                        if pending.as_ref().is_some_and(|(_, item)| item.offer.pin == pin)
                            && let Some((id, incoming)) = pending.take() {
                            let _ = incoming.decision.send(OfferReply::Declined);
                            callbacks.emit(json!({"kind": "offer_ended", "id": id}));
                        }
                        trust = refresh(&store, ours, &mut endpoint, callbacks)?;
                    }
                }
                Command::Disconnect => {
                    if let Some(active) = &session {
                        active.stop.send_replace(true);
                    }
                }
            },
            result = async { (&mut pairing.as_mut().unwrap().job).await }, if pairing.is_some() => {
                pairing.take();
                callbacks.emit(json!({"kind": "pairing_port", "port": 0}));
                if let Ok(Err(error)) = result {
                    callbacks.emit(json!({"kind": "pair_error", "message": error.to_string()}));
                }
            }
            _ = async { (&mut session.as_mut().unwrap().job).await }, if session.is_some() => {
                session.take();
                callbacks.emit(json!({"kind": "disconnected"}));
            }
            _ = async { pending.as_mut().unwrap().1.decision.closed().await }, if pending.is_some() => {
                if let Some((id, _)) = pending.take() {
                    callbacks.emit(json!({"kind": "offer_ended", "id": id, "message": "The display request ended before it was accepted."}));
                }
            }
            Some(incoming) = offers.recv() => {
                if session.is_some() || pending.is_some() || pairing.is_some() {
                    let _ = incoming.decision.send(OfferReply::Busy);
                } else if !config.supports_offer(incoming.offer.kind, incoming.offer.mode) {
                    let _ = incoming.decision.send(OfferReply::Unsupported);
                } else if let Some((device, _)) = trust.get(&incoming.offer.pin) {
                    if auto {
                        session = accept(incoming, &identity, &trust, callbacks);
                    } else {
                        let id = next_id(&ids);
                        callbacks.emit(json!({"kind": "offer", "id": id, "name": device.name,
                            "mode": incoming.offer.mode, "session_kind": incoming.offer.kind}));
                        pending = Some((id, incoming));
                    }
                } else {
                    let _ = incoming.decision.send(OfferReply::Declined);
                }
            }
            Some(_) = requests.join_next() => {}
            request = endpoint.next_request(), if requests.len() < MAX_PRESENCE_REQUESTS => {
                let Some(request) = request else { break };
                let incoming = incoming.clone();
                requests.spawn_local(async move {
                    let _ = request.reply_with_offers(|offer| async move {
                        let (decision, answer) = oneshot::channel();
                        if incoming.try_send(Incoming { offer, decision }).is_err() {
                            return OfferReply::Busy;
                        }
                        answer.await.unwrap_or(OfferReply::Declined)
                    }).await;
                });
            }
        }
    }
    // Join the native sink after asking the shared receiver to send Stop.
    if let Some(active) = session {
        active.stop.send_replace(true);
        let _ = active.job.await;
    }
    Ok(())
}

fn accept(
    incoming: Incoming,
    identity: &Identity,
    trust: &Trust,
    callbacks: Callbacks,
) -> Option<Session> {
    let offer = incoming.offer;
    let Some((device, peer)) = trust.get(&offer.pin) else {
        let _ = incoming.decision.send(OfferReply::Declined);
        return None;
    };
    let endpoint = if callbacks.cursor_shape.is_some() && callbacks.cursor_position.is_some() {
        let full_credit = std::env::var("LOCAL_DISPLAY_TRIAL_FULL_CREDIT").as_deref() == Ok("1");
        PairedEndpoint::bind_with_receipts(LOCAL.into(), identity, peer, full_credit)
    } else {
        PairedEndpoint::bind(LOCAL.into(), identity, peer)
    };
    let endpoint = match endpoint {
        Ok(endpoint) => endpoint,
        Err(error) => {
            let _ = incoming.decision.send(OfferReply::Unsupported);
            callbacks.emit(json!({"kind": "error", "message": error.to_string()}));
            return None;
        }
    };
    let mut route = offer.source;
    route.set_port(DISPLAY_PORT);
    incoming.decision.send(OfferReply::Accepted).ok()?;
    let (stop, stopped) = watch::channel(false);
    let name = device.name.clone();
    let job = spawn_local(async move {
        let outcome = run_with(
            endpoint,
            &[route],
            Request {
                kind: offer.kind,
                mode: offer.mode,
            },
            stopped,
            |state| {
                if let ReceiverProgress::Statistics {
                    statistics,
                    arrival,
                    ..
                } = state
                {
                    let mut details = json!(statistics.as_ref());
                    if let Some(sample) = arrival {
                        details["frame_read_intervals"] = json!({
                            "count": sample.count, "omitted": sample.omitted,
                            "p50_us": sample.p50_us, "p95_us": sample.p95_us,
                            "p99_us": sample.p99_us, "max_us": sample.max_us,
                        });
                    }
                    callbacks.emit(json!({
                        "kind": "statistics", "message": statistics.summary(),
                        "statistics": details,
                    }));
                    return;
                }
                let kind = match state {
                    ReceiverProgress::Connecting | ReceiverProgress::WaitingForFrame => {
                        "connecting"
                    }
                    ReceiverProgress::Reconnecting(_) => "reconnecting",
                    ReceiverProgress::Connected(_) => "connected",
                    ReceiverProgress::Disconnecting => "disconnecting",
                    ReceiverProgress::Statistics { .. } => unreachable!(),
                };
                callbacks.emit(json!({"kind": kind, "name": name, "mode": offer.mode,
                    "session_kind": offer.kind}));
            },
            |mode| NativeSink::start(callbacks, mode),
        )
        .await;
        if let Err(error) = outcome {
            callbacks.emit(json!({"kind": "session_error", "message": error.to_string()}));
        }
    });
    Some(Session {
        pin: offer.pin,
        stop,
        job,
    })
}

async fn start_pairing(
    identity: Rc<Identity>,
    store: Rc<TrustStore>,
    name: String,
    ids: Rc<Cell<u64>>,
    callbacks: Callbacks,
    update: mpsc::Sender<()>,
) -> SessionResult<Pairing> {
    let listener = TcpListener::bind(LOCAL).await?;
    callbacks.emit(json!({"kind": "pairing_port", "port": listener.local_addr()?.port()}));
    let (outgoing, mut routes) = mpsc::channel(1);
    let (decision, mut answers) = watch::channel(None);
    let job = spawn_local(async move {
        let pairing = async {
            let mut next_request = Instant::now();
            loop {
                let result = async {
                    let pending = tokio::select! {
                        connection = listener.accept() => {
                            let (connection, source) = connection?;
                            let now = Instant::now();
                            if !is_local_route(source.ip()) || now < next_request {
                                return Ok(None);
                            }
                            next_request = now + Duration::from_secs(2);
                            let request = IncomingPairing::read(connection).await?;
                            if !ask(callbacks, &ids, &mut answers, request.name(), None).await {
                                return Err("Pairing request declined or expired.".into());
                            }
                            request.accept(&identity, &name).await?
                        }
                        Some(PairRoute { routes, pin }) = routes.recv() => {
                            callbacks.emit(json!({"kind": "pair_waiting"}));
                            pairing::connect(routes, &identity, &name, pin).await?
                        }
                    };
                    let remote = pending.name().to_owned();
                    let approve =
                        ask(callbacks, &ids, &mut answers, &remote, Some(pending.code())).await;
                    if approve {
                        callbacks.emit(json!({"kind": "pair_waiting"}));
                    }
                    let peer = pending.confirm(approve).await?;
                    if fingerprint(peer.certificate_der())
                        == fingerprint(identity.certificate_der())
                    {
                        return Err("A device cannot be paired with itself.".into());
                    }
                    store.save_confirmed(&peer)?;
                    Ok::<_, Box<dyn std::error::Error + Send + Sync>>(Some(remote))
                }
                .await;
                match result {
                    Ok(Some(remote)) => {
                        callbacks.emit(json!({"kind": "pairing_port", "port": 0}));
                        callbacks.emit(json!({"kind": "paired", "name": remote}));
                        let _ = update.try_send(());
                        return Ok(());
                    }
                    Ok(None) => {}
                    Err(error) => {
                        callbacks.emit(json!({"kind": "pair_error", "message": error.to_string()}))
                    }
                }
            }
        };
        timeout(PAIRING_WINDOW, pairing)
            .await
            .map_err(|_| "Pairing mode expired.")?
    });
    Ok(Pairing {
        job,
        outgoing,
        decision,
    })
}

async fn ask(
    callbacks: Callbacks,
    ids: &Cell<u64>,
    answers: &mut watch::Receiver<Option<(u64, bool)>>,
    name: &str,
    code: Option<&str>,
) -> bool {
    let id = next_id(ids);
    let kind = if code.is_some() {
        "pair_code"
    } else {
        "pair_request"
    };
    callbacks.emit(json!({"kind": kind, "id": id, "name": name, "code": code}));
    matches!(timeout(APPROVAL_TIME, answers.wait_for(|value| {
        value.is_some_and(|(answer, _)| id == answer)
    })).await, Ok(Ok(value)) if *value == Some((id, true)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apple_receiver_modes_follow_the_advertised_platform() {
        for (width, height, standard, tablet) in [
            (1280, 720, true, false),
            (1920, 1080, true, false),
            (2560, 1440, true, false),
            (1600, 1200, false, true),
            (2048, 1536, false, true),
            (2732, 2048, false, true),
            (3840, 2160, false, false),
        ] {
            for refresh_millihertz in [30_000, 50_000, 60_000] {
                let mode = DisplayMode {
                    width,
                    height,
                    refresh_millihertz,
                };
                mode.validate().unwrap();
                let supported_rate = refresh_millihertz != 50_000;
                assert_eq!(
                    supports_standard_mobile_mode(mode),
                    supported_rate && standard
                );
                for platform in [
                    MachinePlatform::Ios,
                    MachinePlatform::IpadOs,
                    MachinePlatform::Tvos,
                ] {
                    let mut config = Config {
                        path: PathBuf::new(),
                        name: String::new(),
                        platform,
                        hardware_available: true,
                        auto_accept: true,
                    };
                    let base = if platform == MachinePlatform::Tvos {
                        TELEVISION_RESOLUTIONS.contains(&(width, height))
                    } else {
                        standard
                    };
                    assert_eq!(
                        config.supports_offer(SessionKind::Extend, mode),
                        supported_rate && (base || (platform == MachinePlatform::IpadOs && tablet)),
                    );
                    assert_eq!(
                        config.supports_offer(SessionKind::Mirror, mode),
                        supported_rate && base
                    );
                    config.hardware_available = false;
                    assert!(!config.supports_offer(SessionKind::Extend, mode));
                    assert!(!config.supports_offer(SessionKind::Mirror, mode));
                }
            }
        }
    }

    #[test]
    fn pairing_routes_reject_nonlocal_or_invalid_addresses_and_bound_work() {
        let routes = [
            "192.168.1.19:123",
            "8.8.8.8:443",
            "10.0.0.1:0",
            "[::1]:1800",
        ];
        let eligible = pairing_routes(
            routes
                .iter()
                .map(|address| address.parse().unwrap())
                .collect(),
        );
        assert_eq!(eligible, vec!["192.168.1.19:123".parse().unwrap()]);
        assert_eq!(pairing_routes(vec![eligible[0]; 12]).len(), 8);
    }
}

#[cfg(test)]
mod integration {
    use super::*;
    use crate::video::VideoStatistics;
    use serde_json::Value;
    use std::ffi::c_void;

    extern "C" fn event(context: *mut c_void, bytes: *const u8, count: usize) {
        // SAFETY: The callback owner provides the sender and the worker borrows
        // its serialized event bytes synchronously.
        let (events, bytes) = unsafe {
            (
                &*context.cast::<mpsc::UnboundedSender<Value>>(),
                std::slice::from_raw_parts(bytes, count),
            )
        };
        if let Ok(event) = serde_json::from_slice(bytes) {
            let _ = events.send(event);
        }
    }

    extern "C" fn start(_: *mut c_void, _: u16, _: u16) -> bool {
        false
    }

    extern "C" fn decode(
        _: *mut c_void,
        _: *const u8,
        _: usize,
        _: *const u8,
        _: usize,
        _: *const u8,
        _: usize,
        _: u64,
        _: u64,
        _: u64,
    ) -> bool {
        false
    }

    extern "C" fn stats(_: *mut c_void, _: bool, _: *mut VideoStatistics) {}
    extern "C" fn noop(_: *mut c_void) {}

    async fn wait_event(events: &mut mpsc::UnboundedReceiver<Value>, kind: &str) -> Value {
        timeout(Duration::from_secs(5), async {
            loop {
                let value = events.recv().await.expect("mobile engine exited");
                if value["kind"] == kind {
                    return value;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no {kind} event"))
    }

    #[tokio::test]
    async fn pairing_persists_exact_trust_and_revocation_blocks_incoming_offers() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let local = Rc::new(Identity::generate().unwrap());
                let host = Rc::new(Identity::generate().unwrap());
                let directory = tempfile::tempdir().unwrap();
                let (command, commands) = mpsc::channel(12);
                let (shutdown, close) = watch::channel(false);
                let (event_tx, mut events) = mpsc::unbounded_channel();
                let event_tx = Rc::new(event_tx);
                let event_owner = event_tx.clone();
                let app = spawn_local({
                    let directory = directory.path().to_owned();
                    let local = Rc::clone(&local);
                    async move {
                        let callbacks = Callbacks {
                            context: Rc::as_ptr(&event_owner).cast_mut().cast(),
                            event,
                            start_video: start,
                            decode,
                            stats,
                            finish_video: noop,
                            release: noop,
                            cursor_shape: None,
                            cursor_position: None,
                        };
                        run_with_identity(
                            Config {
                                path: directory,
                                name: "Test iPhone".into(),
                                platform: MachinePlatform::Ios,
                                auto_accept: false,
                                hardware_available: true,
                            },
                            callbacks,
                            commands,
                            close,
                            local,
                        )
                        .await
                    }
                });
                let ready = wait_event(&mut events, "ready").await;
                let port = u16::try_from(ready["port"].as_u64().unwrap()).unwrap();
                let mobile_route = (Ipv4Addr::LOCALHOST, port).into();
                let identity_pin = fingerprint(local.certificate_der());
                let trusted_mobile =
                    TrustedPeer::verify(local.certificate_der(), identity_pin).unwrap();
                let offers = PresenceEndpoint::bind(
                    LOCAL.into(),
                    &host,
                    Availability {
                        platform: MachinePlatform::Mac,
                        protocol_version: VERSION,
                        can_host: true,
                        can_receive: true,
                    },
                )
                .unwrap();

                command
                    .send(Command::SetScreen {
                        width: 2622,
                        height: 1206,
                        portrait: true,
                    })
                    .await
                    .unwrap();
                assert!(
                    offers
                        .probe_with_screen(mobile_route, &trusted_mobile)
                        .await
                        .is_err()
                );
                assert!(offers.probe(mobile_route, &trusted_mobile).await.is_err());
                command
                    .send(Command::SetPairing { enabled: true })
                    .await
                    .unwrap();
                let pairing = wait_event(&mut events, "pairing_port").await;
                let pair_port = u16::try_from(pairing["port"].as_u64().unwrap()).unwrap();
                let pairing_route: SocketAddr = (Ipv4Addr::LOCALHOST, pair_port).into();
                let remote = spawn_local({
                    let host = Rc::clone(&host);
                    async move {
                        pairing::connect([pairing_route], &host, "Test Mac", Some(identity_pin))
                            .await
                            .unwrap()
                    }
                });
                let request = wait_event(&mut events, "pair_request").await;
                let request_id = request["id"].as_u64().unwrap();
                command
                    .send(Command::ConfirmPairing {
                        id: request_id,
                        approve: true,
                    })
                    .await
                    .unwrap();
                let pending = remote.await.unwrap();
                let comparison = wait_event(&mut events, "pair_code").await;
                assert_eq!(comparison["code"].as_str(), Some(pending.code()));
                let code_id = comparison["id"].as_u64().unwrap();
                assert_ne!(request_id, code_id);
                command
                    .send(Command::ConfirmPairing {
                        id: code_id,
                        approve: true,
                    })
                    .await
                    .unwrap();
                pending.confirm(true).await.unwrap();
                let trusted = wait_event(&mut events, "trusted").await;
                let host_pin = fingerprint(host.certificate_der());
                assert_eq!(
                    trusted["trusted"][0]["pin"].as_str(),
                    Some(hex::encode(host_pin).as_str())
                );
                let store = TrustStore::at_data_dir(directory.path());
                assert!(store.fingerprints().unwrap().contains_key(&host_pin));
                let availability = offers.probe(mobile_route, &trusted_mobile).await.unwrap();
                assert_eq!(availability.platform, MachinePlatform::Ios);
                assert!(!availability.can_host && availability.can_receive);
                let expected_screen = ReceiverScreen {
                    width: 2622,
                    height: 1206,
                    portrait: true,
                    tablet_extensions: false,
                };
                assert_eq!(
                    offers
                        .probe_with_screen(mobile_route, &trusted_mobile)
                        .await
                        .unwrap(),
                    (availability, Some(expected_screen))
                );

                let mode = DisplayMode {
                    width: 1280,
                    height: 720,
                    refresh_millihertz: 60_000,
                };
                let reply = spawn_local(offers.offer(
                    mobile_route,
                    &trusted_mobile,
                    SessionKind::Extend,
                    mode,
                ));
                let offer = wait_event(&mut events, "offer").await;
                let id = offer["id"].as_u64().unwrap();
                command
                    .send(Command::AcceptOffer { id, approve: false })
                    .await
                    .unwrap();
                assert_eq!(reply.await.unwrap().unwrap(), OfferReply::Declined);
                command
                    .send(Command::Forget {
                        pin: hex::encode(host_pin),
                    })
                    .await
                    .unwrap();
                assert_eq!(
                    wait_event(&mut events, "trusted").await["trusted"],
                    json!([])
                );
                assert!(store.fingerprints().unwrap().is_empty());
                assert!(
                    offers
                        .offer(mobile_route, &trusted_mobile, SessionKind::Mirror, mode)
                        .await
                        .is_err()
                );

                shutdown.send_replace(true);
                timeout(Duration::from_secs(3), app)
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
            })
            .await;
    }
}
