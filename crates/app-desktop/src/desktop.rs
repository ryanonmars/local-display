mod arrangement;
#[cfg(target_os = "macos")]
mod arrangement_sync;
#[cfg(all(target_os = "macos", debug_assertions))]
pub(crate) use arrangement_sync::probe_placement;
mod design;
mod design_preview;
#[cfg(target_os = "macos")]
mod hosting;
mod modes;
mod motion;
mod pairing;
#[cfg(any(target_os = "macos", test))]
mod permission;
#[cfg(windows)]
mod portable_updates;
mod presence;
#[cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]
mod receiver;
mod screens;
mod statistics;

use design::Palette;
use display_core::config::Config;
use display_discovery::{NearbyDevice, OperatingSystem};
use display_pairing::{DevicePlatform, PairedDevice};
use display_protocol::{DisplayMode, SessionKind};
use display_transport::presence::{DisplayOffer, OfferReply};
use gpui::{
    App, AppContext, Application, Bounds, Context, FocusHandle, KeyBinding, TitlebarOptions,
    Window, WindowBounds, WindowOptions, actions, px, size,
};
use presence::{AvailableDevice, IncomingOffer, PairingDiscovery, Presence};
use raw_window_handle::HasWindowHandle;
use std::{
    cell::Cell,
    collections::BTreeMap,
    error::Error,
    rc::Rc,
    time::{Duration, Instant},
};
use tracing_subscriber::EnvFilter;

actions!(
    local_display,
    [
        NextControl,
        PreviousControl,
        Dismiss,
        PreviewResize,
        PreviewToggleToolbar,
        PreviewReplay
    ]
);

type Pin = [u8; 32];

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Page {
    #[default]
    Displays,
    Arrangement,
    Devices,
    Settings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dialog {
    Add,
    Device(Pin),
    Forget(Pin),
    Connect(Pin),
    IncomingDisplay,
    DeviceName,
    Nickname(Pin),
}

struct Desktop {
    config: Config,
    #[cfg(windows)]
    portable_updates: Option<portable_updates::PortableUpdates>,
    page: Page,
    dialog: Option<Dialog>,
    pair_candidate: Option<Pin>,
    destination: Option<Pin>,
    illustration_peer: Option<Pin>,
    arrangement: arrangement::Arrangement,
    #[cfg(target_os = "macos")]
    display_watch: Option<arrangement_sync::Watch>,
    kind: SessionKind,
    modes: modes::Editor,
    receive_session: bool,
    incoming: Option<(DisplayOffer, tokio::sync::oneshot::Sender<OfferReply>)>,
    incoming_generation: u64,
    mode: DisplayMode,
    focus: FocusHandle,
    modal_focus: FocusHandle,
    modal_origin: Option<(Page, FocusHandle)>,
    shown_modal: Option<Dialog>,
    modal_closed: Option<Instant>,
    input_focus: FocusHandle,
    input: String,
    select_all: bool,
    notice: Option<(String, bool)>,
    advanced: bool,
    show_statistics: bool,
    show_stat_details: bool,
    latest_report: Option<String>,
    live: Option<Live>,
    preview: Option<design_preview::Preview>,
    trusted: BTreeMap<Pin, PairedDevice>,
    available: BTreeMap<Pin, AvailableDevice>,
}

#[derive(Default)]
struct Live {
    presence: Option<Presence>,
    #[cfg(target_os = "macos")]
    browse_watch: Option<gpui::Task<()>>,
    #[cfg(target_os = "macos")]
    browse_retry: bool,
    #[cfg(target_os = "macos")]
    network: permission::NetworkAccess,
    pairing: Option<(pairing::Service, PairingDiscovery)>,
    pair_generation: u64,
    pair_status: Option<pairing::Status>,
    nearby: Vec<NearbyDevice>,
    #[cfg(target_os = "macos")]
    hosting: Option<gpui::Entity<hosting::Hosting>>,
    #[cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]
    receiver: Option<gpui::Entity<receiver::ReceiverControl>>,
}

impl Live {
    fn end_pairing(&mut self, outcome: Option<pairing::Status>) {
        self.pair_generation += 1;
        self.pair_status = outcome;
        self.pairing = None;
        self.nearby.clear();
    }
}

impl Desktop {
    fn new(
        config: Config,
        preview: bool,
        use_services: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus);
        cx.observe_window_appearance(window, |_, _, cx| cx.notify())
            .detach();
        cx.observe_window_activation(window, |_, _, cx| cx.notify())
            .detach();
        if use_services {
            cx.observe_window_activation(window, |view, window, cx| {
                if window.is_window_active() {
                    view.refresh_trust(cx);
                    #[cfg(target_os = "macos")]
                    if view.network_blocked()
                        || view.live.as_ref().is_some_and(|live| live.browse_retry)
                    {
                        // A failed (rather than waiting) system browser is terminal.
                        view.observe_network(cx);
                    }
                }
            })
            .detach();
        }
        let mut this = Self {
            page: Page::Displays,
            dialog: None,
            pair_candidate: None,
            destination: None,
            illustration_peer: None,
            arrangement: arrangement::Arrangement::default(),
            #[cfg(target_os = "macos")]
            display_watch: None,
            kind: config.default_kind,
            modes: modes::Editor::new(&config, use_services),
            receive_session: cfg!(windows),
            incoming: None,
            incoming_generation: 0,
            mode: config.default_mode,
            config,
            #[cfg(windows)]
            portable_updates: use_services
                .then(portable_updates::PortableUpdates::new)
                .flatten(),
            focus,
            modal_focus: cx.focus_handle(),
            modal_origin: None,
            shown_modal: None,
            modal_closed: None,
            input_focus: cx.focus_handle(),
            input: String::new(),
            select_all: false,
            notice: None,
            advanced: false,
            show_statistics: false,
            show_stat_details: false,
            latest_report: None,
            live: None,
            preview: preview.then(design_preview::Preview::default),
            trusted: BTreeMap::new(),
            available: BTreeMap::new(),
        };
        if use_services {
            this.live = Some(Live {
                #[cfg(target_os = "macos")]
                hosting: Some(cx.new(|cx| hosting::Hosting::new(window, cx))),
                #[cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]
                receiver: Some(
                    cx.new(|cx| receiver::ReceiverControl::new(this.config.default_mode, cx)),
                ),
                ..Live::default()
            });
            #[cfg(target_os = "macos")]
            if let Some(hosting) = this.hosting() {
                hosting.update(cx, |host, cx| host.set_preferences(&this.config, cx));
            }
            #[cfg(target_os = "macos")]
            if let Some(hosting) = this.hosting() {
                cx.observe(&hosting, |view, _, cx| {
                    view.sync_updater(cx);
                    if view.page == Page::Arrangement
                        && let Some(pin) = view.destination
                        && matches!(
                            view.peer_session(pin, cx),
                            Some(receiver::PeerSession::Failed(_))
                        )
                    {
                        view.page = Page::Displays;
                    }
                    view.sync_displays(cx);
                    view.record_latest_report(cx);
                    cx.notify();
                })
                .detach();
            }
            #[cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]
            if let Some(receiver) = this.receiver() {
                receiver.update(cx, |view, cx| {
                    view.set_theme(this.config.appearance, cx);
                });
                cx.observe(&receiver, |view, _, cx| {
                    #[cfg(target_os = "macos")]
                    view.sync_updater(cx);
                    view.record_latest_report(cx);
                    cx.notify();
                })
                .detach();
            }
            this.reload_trust(cx);
            #[cfg(target_os = "macos")]
            this.observe_network(cx);
            this.start_presence(cx);
            #[cfg(windows)]
            if this.portable_updates.is_some() {
                this.schedule_update_checks(cx);
            }
        }
        this
    }

    fn network_blocked(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.live
                .as_ref()
                .is_some_and(|live| live.network.blocked())
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    #[cfg(target_os = "macos")]
    fn observe_network(&mut self, cx: &mut Context<Self>) {
        use display_platform_macos::permissions::{BrowseEvent, BrowseWatch};
        let Some(live) = &mut self.live else { return };
        let started = Instant::now();
        let (events, mut changes) = tokio::sync::watch::channel(None);
        let Some(watch) = BrowseWatch::start(move |event| {
            events.send_replace(Some(event));
        }) else {
            return;
        };
        live.browse_watch = Some(cx.spawn(async move |view, cx| {
            let _watch = watch;
            let mut last_wake: Option<Instant> = None;
            while changes.changed().await.is_ok() {
                let Some(event) = *changes.borrow_and_update() else {
                    continue;
                };
                let result = view.update(cx, |view, cx| {
                    let Some(live) = &mut view.live else { return };
                    if event == BrowseEvent::Woke {
                        if !live.network.blocked()
                            && last_wake.is_none_or(|wake| wake.elapsed() >= Duration::from_secs(1))
                            && let Some(presence) = &live.presence
                        {
                            last_wake = Some(Instant::now());
                            presence.restart_discovery();
                        }
                        return;
                    }
                    live.browse_retry = event == BrowseEvent::Stopped;
                    if live.browse_retry {
                        tracing::warn!("Bonjour status monitor stopped. Will retry on activation");
                        return;
                    }
                    let blocked = event == BrowseEvent::Blocked;
                    if !blocked && live.network == permission::NetworkAccess::Unknown {
                        tracing::info!(
                            "macOS Bonjour browser ready, checking authenticated routes"
                        );
                    }
                    let changed = live.network.blocked() != blocked;
                    let missed_start =
                        started.elapsed() >= Duration::from_secs(1) && view.available.is_empty();
                    if live.network.observe(blocked, missed_start)
                        && let Some(presence) = &live.presence
                    {
                        presence.restart_discovery();
                    }
                    if changed {
                        if blocked {
                            tracing::warn!(
                                "macOS blocked Bonjour. Check Privacy & Security → Local Network"
                            );
                            view.available.clear();
                            if live.pairing.is_some() {
                                live.end_pairing(Some(pairing::Status::Unavailable(
                                    "Local network access blocked.".into(),
                                )));
                                view.pair_candidate = None;
                            }
                        }
                        cx.notify();
                    }
                });
                if result.is_err() {
                    break;
                }
            }
        }));
    }

    fn start_presence(&mut self, cx: &mut Context<Self>) {
        let Some(live) = &mut self.live else { return };
        match Presence::start(desktop_os()) {
            Ok((presence, mut offers)) => {
                let mut updates = presence.snapshots();
                live.presence = Some(presence);
                cx.spawn(async move |view, cx| {
                    while updates.changed().await.is_ok() {
                        let available = updates.borrow_and_update().clone();
                        if view
                            .update(cx, |view, cx| {
                                if view.network_blocked() {
                                    return;
                                }
                                if view.available.len() != available.len() {
                                    tracing::info!(
                                        available = available.len(),
                                        "authenticated discovery changed"
                                    );
                                }
                                if let Some(Dialog::Connect(pin)) = view.dialog
                                    && view.modes.active.is_none()
                                    && let Some(peer) = available.get(&pin)
                                {
                                    view.modes.receiver = modes::profile(peer);
                                    view.modes.draft =
                                        view.modes.draft.for_receiver(view.modes.receiver);
                                }
                                view.available = available;
                                view.reload_trust(cx);
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
                cx.spawn(async move |view, cx| {
                    while let Some(offer) = offers.recv().await {
                        if view
                            .update(cx, |view, cx| view.receive_offer(offer, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(error) => tracing::warn!(%error, "could not start local device discovery"),
        }
    }

    fn receive_offer(&mut self, incoming: IncomingOffer, cx: &mut Context<Self>) {
        let IncomingOffer {
            offer,
            answer,
            closed,
        } = incoming;
        if self.session_busy(cx) || self.dialog.is_some() {
            let _ = answer.send(OfferReply::Busy);
            return;
        }
        if !self.trusted.contains_key(&offer.pin)
            || self.receiver().is_none()
            || !display_core::config::supports_desktop_mode(offer.mode)
        {
            let _ = answer.send(OfferReply::Unsupported);
            return;
        }
        self.incoming_generation = self.incoming_generation.wrapping_add(1);
        self.incoming = Some((offer, answer));
        if self.config.auto_accept_trusted_displays {
            self.answer_offer(true, cx);
            return;
        }

        self.dialog = Some(Dialog::IncomingDisplay);
        let generation = self.incoming_generation;
        cx.spawn(async move |view, cx| {
            let _ = closed.await;
            let _ = view.update(cx, |view, cx| {
                if view.incoming_generation == generation && view.incoming.take().is_some() {
                    view.dialog = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn answer_offer(&mut self, accept: bool, cx: &mut Context<Self>) {
        let Some((offer, answer)) = self.incoming.take() else {
            return;
        };
        self.dialog = None;
        if !accept || answer.is_closed() {
            let _ = answer.send(OfferReply::Declined);
            cx.notify();
            return;
        }
        if self.session_busy(cx) {
            let _ = answer.send(OfferReply::Busy);
            cx.notify();
            return;
        }
        let Some((device, receiver)) = self.trusted.get(&offer.pin).zip(self.receiver()) else {
            let _ = answer.send(OfferReply::Unsupported);
            cx.notify();
            return;
        };
        // The media client verifies the current trust record again before opening the window.
        let address = std::net::SocketAddr::new(offer.source.ip(), crate::session::DISPLAY_PORT);
        let started = receiver.update(cx, |view, cx| {
            view.set_target(vec![address], offer.pin, &device.label, &device.name, cx);
            view.set_mode(offer.mode);
            view.connect(offer.kind, cx);
            view.busy()
        });
        if !started {
            let _ = answer.send(OfferReply::Unsupported);
            cx.notify();
            return;
        }
        if answer.send(OfferReply::Accepted).is_err() {
            receiver.update(cx, |view, cx| view.stop_peer(offer.pin, cx));
        }
        self.receive_session = true;
        self.kind = offer.kind;
        self.mode = offer.mode;
        self.destination = Some(offer.pin);
        self.show_statistics = false;
        self.show_stat_details = false;
        self.notice = None;
        if self.page == Page::Arrangement {
            self.arrangement.cancel_interaction();
            #[cfg(target_os = "macos")]
            {
                self.display_watch = None;
            }
        }
        self.page = Page::Displays;
        cx.notify();
    }

    fn reload_trust(&mut self, cx: &mut Context<Self>) {
        if self.live.is_none() {
            return;
        }
        match display_pairing::trusted_fingerprints() {
            Ok(trusted) => self.trusted = trusted,
            Err(error) => {
                self.trusted.clear();
                tracing::warn!(%error, "could not read trusted devices");
            }
        }
        #[cfg(target_os = "macos")]
        if let Some(host) = self.hosting() {
            host.update(cx, |host, cx| host.recheck_trust(&self.trusted, cx));
        }
        if self
            .incoming
            .as_ref()
            .is_some_and(|(offer, _)| !self.trusted.contains_key(&offer.pin))
        {
            self.answer_offer(false, cx);
        }
        let platform_updates = self
            .available
            .iter()
            .filter_map(|(pin, peer)| {
                let platform = match peer.os {
                    OperatingSystem::Mac => DevicePlatform::Mac,
                    OperatingSystem::Windows => DevicePlatform::Windows,
                    OperatingSystem::Ios => DevicePlatform::Ios,
                    OperatingSystem::IpadOs => DevicePlatform::IpadOs,
                };
                self.trusted
                    .get(pin)
                    .filter(|device| device.platform != Some(platform))
                    .map(|_| (*pin, platform))
            })
            .collect::<Vec<_>>();
        for (pin, platform) in platform_updates {
            if display_pairing::record_trusted_device_platform(pin, platform).is_ok()
                && let Some(device) = self.trusted.get_mut(&pin)
            {
                device.platform = Some(platform);
            }
        }
        cx.notify();
    }

    fn refresh_trust(&mut self, cx: &mut Context<Self>) {
        self.reload_trust(cx);
        if let Some(presence) = self.live.as_ref().and_then(|live| live.presence.as_ref()) {
            presence.refresh_trust();
        }
        #[cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]
        if let Some(receiver) = self.receiver() {
            receiver.update(cx, |control, cx| control.reload_trust(cx));
        }
    }

    fn add_device(&mut self, cx: &mut Context<Self>) {
        self.pair_candidate = None;
        self.dialog = Some(Dialog::Add);
        if self.network_blocked() {
            cx.notify();
            return;
        }
        let Some(live) = &mut self.live else {
            if let Some(preview) = &mut self.preview {
                preview.pair = design_preview::Pair::Nearby;
            }
            cx.notify();
            return;
        };
        if live.pairing.is_some() {
            return;
        }
        live.pair_status = None;
        live.nearby.clear();
        live.pair_generation += 1;
        let generation = live.pair_generation;
        let start = || -> Result<_, Box<dyn Error + Send + Sync>> {
            let discovery = PairingDiscovery::start()?;
            let service =
                pairing::Service::start(self.config.device_name().to_owned(), desktop_os())?;
            Ok((service, discovery))
        };
        match start() {
            Ok((service, discovery)) => {
                let mut states = service.states.clone();
                let mut snapshots = discovery.snapshots();
                live.pairing = Some((service, discovery));
                cx.spawn(async move |view, cx| {
                    while states.changed().await.is_ok() {
                        let state = states.borrow_and_update().clone();
                        let Ok(keep) =
                            view.update(cx, |view, cx| view.pair_state(generation, state, cx))
                        else {
                            break;
                        };
                        if !keep {
                            break;
                        }
                    }
                })
                .detach();
                cx.spawn(async move |view, cx| {
                    while snapshots.changed().await.is_ok() {
                        let peers = snapshots.borrow_and_update().clone();
                        let Ok(keep) = view.update(cx, |view, cx| {
                            let Some(live) = view.live.as_mut().filter(|live| {
                                live.pair_generation == generation && live.pairing.is_some()
                            }) else {
                                return false;
                            };
                            live.nearby = peers;
                            cx.notify();
                            true
                        }) else {
                            break;
                        };
                        if !keep {
                            break;
                        }
                    }
                })
                .detach();
                cx.spawn(async move |view, cx| {
                    cx.background_executor()
                        .timer(Duration::from_secs(180))
                        .await;
                    let _ = view.update(cx, |view, cx| {
                        if let Some(live) = view.live.as_mut().filter(|live| {
                            live.pair_generation == generation && live.pairing.is_some()
                        }) {
                            live.pairing = None;
                            live.nearby.clear();
                            live.pair_status = Some(pairing::Status::Failed(
                                "Pairing mode expired. Open it again to add a device.".into(),
                            ));
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            Err(error) => live.pair_status = Some(pairing::Status::Unavailable(error.to_string())),
        }
        cx.notify();
    }

    fn pair_state(
        &mut self,
        generation: u64,
        state: pairing::Status,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(live) = self
            .live
            .as_mut()
            .filter(|live| live.pair_generation == generation && live.pairing.is_some())
        else {
            return false;
        };
        let paired = matches!(state, pairing::Status::Paired(_));
        let stopped = paired || matches!(state, pairing::Status::Unavailable(_));
        live.pair_status = Some(state);
        if stopped {
            live.pairing = None;
        }
        if paired {
            self.refresh_trust(cx);
        }
        cx.notify();
        !stopped
    }

    fn begin_pairing(&mut self, device: NearbyDevice, cx: &mut Context<Self>) {
        if let Some(preview) = &mut self.preview {
            preview.pair = design_preview::Pair::Code;
        } else if let Some(live) = &mut self.live
            && !live.pair_status.as_ref().is_some_and(pairing::Status::busy)
            && let Some((service, _)) = &live.pairing
            && service.requests.try_send(device).is_ok()
        {
            live.pair_status = Some(pairing::Status::Waiting);
        }
        cx.notify();
    }

    fn close_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog == Some(Dialog::IncomingDisplay) {
            self.answer_offer(false, cx);
        }
        if self.dialog == Some(Dialog::Add)
            && let Some(live) = &mut self.live
        {
            if let Some(pairing::Status::Paired(name)) = &live.pair_status {
                self.notice = Some((format!("{name} was added to My Devices."), false));
                self.page = Page::Displays;
            }
            live.end_pairing(None);
        }
        self.dialog = None;
        self.pair_candidate = None;
        window.focus(&self.focus);
        cx.notify();
    }

    fn navigate(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        let previous = self.page;
        self.close_dialog(window, cx);
        self.page = page;
        self.advanced = false;
        self.notice = None;
        if page != Page::Settings
            && let Some(receiver) = self.receiver()
        {
            receiver.update(cx, |control, cx| control.hide_manual(cx));
        }
        if previous == Page::Arrangement && page != Page::Arrangement {
            self.arrangement.cancel_interaction();
            #[cfg(target_os = "macos")]
            {
                self.sync_displays(cx);
            }
        }
        if page == Page::Arrangement && previous != Page::Arrangement {
            if self.preview.is_some() {
                self.prepare_preview_arrangement();
            } else {
                #[cfg(target_os = "macos")]
                self.sync_displays(cx);
            }
        }
        cx.notify();
    }

    #[cfg(target_os = "macos")]
    fn update_arrangement(
        &mut self,
        snapshot: Vec<display_platform_macos::display_topology::Display>,
        cx: &mut Context<Self>,
    ) {
        let captured = self
            .hosting()
            .and_then(|host| host.read(cx).captured_display());
        let active = self
            .hosting()
            .and_then(|host| host.read(cx).active_extension());
        let remote_name = active
            .map(|(_, pin)| pin)
            .and_then(|pin| self.trusted.get(&pin))
            .map_or("Local Display", |device| &device.name);
        let displays =
            Self::canvas_displays(snapshot, captured, active.map(|(id, _)| id), remote_name);
        if self.arrangement.update_production(
            displays,
            captured.is_some_and(|(kind, _, _)| kind == SessionKind::Mirror),
        ) {
            cx.notify();
        }
    }

    #[cfg(target_os = "macos")]
    fn canvas_displays(
        snapshot: Vec<display_platform_macos::display_topology::Display>,
        captured: Option<(SessionKind, DisplayMode, u32)>,
        active: Option<u32>,
        remote_name: &str,
    ) -> Vec<arrangement::Screen> {
        snapshot
            .into_iter()
            .map(|display| {
                let mode = captured.and_then(|(kind, mode, id)| {
                    (kind == SessionKind::Extend && id == display.id).then_some(mode)
                });
                let remote = mode.is_some();
                let dimensions = (display.pixel_width, display.pixel_height);
                let (pixel_width, pixel_height) = mode
                    .filter(|_| dimensions == (0, 0))
                    .map_or(dimensions, |mode| (mode.width.into(), mode.height.into()));
                arrangement::Screen {
                    id: display.id,
                    lease_id: display.lease_id.filter(|_| active == Some(display.id)),
                    name: if remote {
                        remote_name.to_owned()
                    } else {
                        display.name
                    },
                    x: display.x,
                    y: display.y,
                    width: display.width,
                    height: display.height,
                    pixel_width,
                    pixel_height,
                    refresh_millihertz: display.refresh_millihertz,
                    main: display.main,
                    remote,
                    mirrors: display.mirrors,
                }
            })
            .collect()
    }

    fn connect(&mut self, pin: Pin, cx: &mut Context<Self>) {
        if self.session_busy(cx) {
            return;
        }
        if let Some(previous) = self.destination.filter(|previous| *previous != pin) {
            self.dismiss_peer_error(previous, cx);
        }
        self.show_statistics = false;
        self.show_stat_details = false;
        if let Some(preview) = &mut self.preview {
            preview.session = Some(design_preview::Session::Connecting);
            self.destination = Some(pin);
            self.dialog = None;
            let terminal = if self.kind == SessionKind::Extend {
                design_preview::Session::Extend
            } else {
                design_preview::Session::Mirror
            };
            self.run_preview_steps(&[(Duration::from_millis(1400), terminal)], cx);
            cx.notify();
            #[cfg(target_os = "macos")]
            return;
        }
        #[cfg(target_os = "macos")]
        {
            let Some((trusted, available)) = self.trusted.get(&pin).zip(self.available.get(&pin))
            else {
                self.notice = Some((
                    "This device is offline. It will reappear when it is available.".into(),
                    true,
                ));
                self.dialog = None;
                cx.notify();
                return;
            };
            if !available.can_receive {
                return;
            }
            let Some(hosting) = self.hosting().filter(|view| !view.read(cx).busy()) else {
                return;
            };
            let profile = modes::profile(available);
            if self.modes.receiver != profile {
                self.modes.receiver = profile;
                self.modes.draft = self.modes.draft.for_receiver(profile);
                cx.notify();
                return;
            }
            hosting.update(cx, |host, cx| {
                host.set_receiver(
                    hosting::RemoteReceiver {
                        pin,
                        label: trusted.label.clone(),
                        name: trusted.name.clone(),
                        addresses: available.addresses.clone(),
                        profile,
                        choice: self.modes.draft,
                        defaults: self.modes.defaults,
                    },
                    cx,
                );
                host.choose(self.kind, cx);
            });
            self.dialog = None;
            self.destination = Some(pin);
            cx.notify();
        }
    }

    fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let result = match self.dialog {
            Some(Dialog::DeviceName) => {
                let mut new = self.config.clone();
                match new.set_device_name(&self.input) {
                    Ok(()) => {
                        if self.apply_config(new, cx) {
                            Ok(())
                        } else {
                            return;
                        }
                    }
                    Err(error) => Err(error.to_string()),
                }
            }
            Some(Dialog::Nickname(pin)) => {
                if self.preview.is_some() {
                    Config::new(&self.input)
                        .map(|validated| {
                            if let Some(device) = self.trusted.get_mut(&pin) {
                                device.name = validated.device_name().to_owned();
                            }
                        })
                        .map_err(|e| e.to_string())
                } else {
                    display_pairing::rename_trusted_device(pin, &self.input)
                        .map_err(|e| e.to_string())
                }
            }
            _ => return,
        };
        match result {
            Ok(()) => {
                self.reload_trust(cx);
                self.close_dialog(window, cx);
            }
            Err(error) => self.notice = Some((error, true)),
        }
        cx.notify();
    }

    fn forget(&mut self, pin: Pin, window: &mut Window, cx: &mut Context<Self>) {
        if self.preview.is_none() {
            #[cfg(target_os = "macos")]
            if let Some(host) = self.hosting() {
                host.update(cx, |host, cx| host.forget_receiver(pin, cx));
                self.sync_displays(cx);
            }
            #[cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]
            if let Some(view) = self.receiver() {
                view.update(cx, |view, cx| view.revoke_peer(pin, cx));
            }
            if let Err(error) = display_pairing::forget_trusted_device(pin) {
                self.notice = Some((error.to_string(), true));
                cx.notify();
                return;
            }
            #[cfg(target_os = "macos")]
            if arrangement_sync::forget(pin)
                .and(modes::forget(pin))
                .is_err()
            {
                self.notice = Some((
                    "Device forgotten. Its display preferences could not be removed.".into(),
                    true,
                ));
            }
        }
        self.available.remove(&pin);
        self.trusted.remove(&pin);
        if self.destination == Some(pin) {
            self.destination = None;
        }
        self.refresh_trust(cx);
        self.close_dialog(window, cx);
    }

    fn apply_config(&mut self, candidate: Config, cx: &mut Context<Self>) -> bool {
        if self.live.is_some()
            && let Err(error) =
                crate::app_profile::settings_path().and_then(|path| candidate.save(&path))
        {
            self.notice = Some((error.to_string(), true));
            cx.notify();
            return false;
        }
        #[cfg(target_os = "macos")]
        if let Some(hosting) = self.hosting() {
            hosting.update(cx, |host, cx| host.set_preferences(&candidate, cx));
        }
        #[cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]
        if let Some(receiver) = self.receiver() {
            receiver.update(cx, |view, cx| {
                view.set_theme(candidate.appearance, cx);
                if !view.busy() {
                    view.set_mode(candidate.default_mode);
                }
            });
        }
        self.config = candidate;
        cx.notify();
        true
    }

    #[cfg(target_os = "macos")]
    fn hosting(&self) -> Option<gpui::Entity<hosting::Hosting>> {
        self.live.as_ref()?.hosting.clone()
    }

    #[cfg(target_os = "macos")]
    fn sync_updater(&self, cx: &Context<Self>) {
        let hosting = self.hosting().is_some_and(|host| {
            let host = host.read(cx);
            host.busy() || host.permission_pending()
        });
        let receiving = self
            .receiver()
            .is_some_and(|receiver| receiver.read(cx).busy());
        display_platform_macos::updater::set_display_busy(hosting || receiving);
    }

    #[cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]
    fn receiver(&self) -> Option<gpui::Entity<receiver::ReceiverControl>> {
        self.live.as_ref()?.receiver.clone()
    }
}

fn desktop_os() -> OperatingSystem {
    if cfg!(target_os = "macos") {
        OperatingSystem::Mac
    } else {
        OperatingSystem::Windows
    }
}

fn known_platform(device: &PairedDevice) -> Option<OperatingSystem> {
    match device.platform? {
        DevicePlatform::Mac => Some(OperatingSystem::Mac),
        DevicePlatform::Windows => Some(OperatingSystem::Windows),
        DevicePlatform::Ios => Some(OperatingSystem::Ios),
        DevicePlatform::IpadOs => Some(OperatingSystem::IpadOs),
        DevicePlatform::Retired => None,
    }
}

fn relevant(peer: &AvailableDevice) -> bool {
    match desktop_os() {
        OperatingSystem::Mac => peer.can_receive || peer.can_host,
        OperatingSystem::Windows => peer.can_host,
        OperatingSystem::Ios | OperatingSystem::IpadOs => false,
    }
}

fn choose(value: &mut Option<bool>, decision: bool) -> bool {
    if value.is_some() {
        return false;
    }
    *value = Some(decision);
    true
}

fn system_name() -> String {
    #[cfg(target_os = "macos")]
    let name = std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .filter(|result| result.status.success())
        .and_then(|result| String::from_utf8(result.stdout).ok());
    #[cfg(target_os = "windows")]
    let name = std::env::var("COMPUTERNAME").ok();

    let name = name.and_then(|name| Config::new(&name).ok());
    let name = name.as_ref().map_or("Local computer", Config::device_name);
    #[cfg(target_os = "macos")]
    {
        use display_pairing::DesktopProfile;

        let suffix = match DesktopProfile::current() {
            DesktopProfile::Normal => return name.into(),
            DesktopProfile::Development => " (Dev)",
            DesktopProfile::UpdateTest => " (Update Test)",
        };
        let name = &name[..name.floor_char_boundary(63 - suffix.len())];
        format!("{name}{suffix}")
    }
    #[cfg(target_os = "windows")]
    name.into()
}

#[cfg(target_os = "macos")]
pub(crate) fn device_name() -> String {
    let prefs = crate::app_profile::settings_path().and_then(|path| Config::load(&path));
    match prefs {
        Ok(Some(config)) => config.device_name().to_owned(),
        Ok(None) => system_name(),
        Err(error) => {
            tracing::warn!(%error, "could not load saved preferences");
            system_name()
        }
    }
}

pub(crate) fn tracing_filter() -> EnvFilter {
    EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        "warn,display_desktop=info,display_platform_windows::receiver=info".into()
    })
}

#[cfg(not(all(windows, not(debug_assertions))))]
pub fn init_tracing(normal_launch: bool) {
    use tracing_subscriber::fmt::writer::MakeWriterExt;
    if normal_launch {
        match crate::local_diagnostics::open_log() {
            Ok((_, file)) => {
                tracing_subscriber::fmt()
                    .with_env_filter(tracing_filter())
                    .with_ansi(false)
                    .with_writer(file.and(std::io::stderr))
                    .init();
                return;
            }
            Err(error) => eprintln!("Could not open the Local Display log: {error}"),
        }
    }
    tracing_subscriber::fmt()
        .with_env_filter(tracing_filter())
        .with_writer(std::io::stderr)
        .init();
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Launch {
    Normal,
    Smoke,
    Video,
    VideoSmoke,
    Design,
}

impl Launch {
    fn parse(arguments: &[std::ffi::OsString]) -> Option<Self> {
        match arguments {
            [] => Some(Self::Normal),
            [flag] if flag == "--smoke-test" => Some(Self::Smoke),
            [flag] if flag == "--design-preview" => Some(Self::Design),
            [flag] if cfg!(target_os = "macos") && flag == "--video-preview" => Some(Self::Video),
            [preview, smoke]
                if cfg!(target_os = "macos")
                    && preview == "--video-preview"
                    && smoke == "--smoke-test" =>
            {
                Some(Self::VideoSmoke)
            }
            _ => None,
        }
    }

    fn live(self) -> bool {
        self == Self::Normal
    }
}

pub fn run(arguments: &[std::ffi::OsString]) -> Result<(), Box<dyn Error>> {
    if let [flag, name] = arguments
        && flag == "--set-name"
    {
        let path = crate::app_profile::settings_path()?;
        let mut config = Config::load(&path)?.unwrap_or(Config::new(&system_name())?);
        config.set_device_name(name.to_str().ok_or("Device name must be valid UTF-8")?)?;
        config.save(&path)?;
        return Ok(());
    }
    let mode = Launch::parse(arguments).ok_or(if cfg!(target_os = "macos") {
        "Usage: display-desktop [--smoke-test | --design-preview | --set-name NAME | --video-preview [--smoke-test]]"
    } else {
        "Usage: display-desktop [--smoke-test | --design-preview | --set-name NAME]"
    })?;
    #[cfg(target_os = "macos")]
    let _instance = mode
        .live()
        .then(crate::app_profile::lock_instance)
        .transpose()?;
    let design_preview = mode == Launch::Design;
    let smoke = matches!(mode, Launch::Smoke | Launch::VideoSmoke);
    let preview = matches!(mode, Launch::Video | Launch::VideoSmoke);
    let config = if design_preview {
        Config::new("MacBook Pro")?
    } else {
        crate::app_profile::settings_path()
            .and_then(|path| Config::load(&path))
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "could not load preferences");
                None
            })
            .unwrap_or(Config::new(&system_name())?)
    };

    let opened = Rc::new(Cell::new(false));
    let result = opened.clone();
    let drawn = Rc::new(Cell::new(!preview));
    let presented = drawn.clone();
    Application::new().with_assets(design::Assets).run(move |cx: &mut App| {
        cx.bind_keys([
            KeyBinding::new("tab", NextControl, None),
            KeyBinding::new("shift-tab", PreviousControl, None),
            KeyBinding::new("escape", Dismiss, None),
            KeyBinding::new(if cfg!(target_os = "macos") { "cmd-0" } else { "ctrl-0" }, PreviewResize, None),
            KeyBinding::new(if cfg!(target_os = "macos") { "cmd-shift-p" } else { "ctrl-shift-p" }, PreviewToggleToolbar, None),
            KeyBinding::new(if cfg!(target_os = "macos") { "cmd-r" } else { "ctrl-r" }, PreviewReplay, None),
        ]);
        let bounds = Bounds::centered(
            None,
            size(
                px(design::WINDOW_WIDTH),
                px(design::WINDOW_HEIGHT + if design_preview { design::PREVIEW_BAR_HEIGHT } else { 0. }),
            ),
            cx,
        );
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(design::MIN_WINDOW_WIDTH), px(design::MIN_WINDOW_HEIGHT))),
            titlebar: Some(TitlebarOptions {
                title: Some(if design_preview { "Local Display – Design Preview" } else { crate::app_profile::application_name() }.into()),
                appears_transparent: cfg!(target_os = "macos"),
                ..Default::default()
            }),
            ..Default::default()
        };
        let window = cx.open_window(options, |window, cx| {
            cx.new(|cx| Desktop::new(config, design_preview, mode.live(), window, cx))
        });
        match window {
            Ok(window) => {
                let has_handle = window.update(cx, |_, window, _| window.window_handle().is_ok());
                result.set(has_handle.unwrap_or(false));
                #[cfg(target_os = "macos")]
                if mode.live() {
                    use display_platform_macos::updater;
                    updater::start();
                    if updater::status().ready {
                        let _ = window.update(cx, |_, _, cx| {
                            cx.spawn(async move |view, cx| {
                                let mut last = updater::status();
                                loop {
                                    cx.background_executor().timer(Duration::from_secs(1)).await;
                                    let status = updater::status();
                                    if status != last {
                                        last = status;
                                        if view.update(cx, |_, cx| cx.notify()).is_err() {
                                            break;
                                        }
                                    } else if view.upgrade().is_none() {
                                        break;
                                    }
                                }
                            }).detach();
                        });
                    }
                }
                #[cfg(target_os = "macos")]
                if preview && let Err(error) = crate::preview::open(cx, presented.clone()) {
                    tracing::error!(%error, "could not open synthetic video preview");
                    cx.quit();
                    return;
                }
                cx.activate(true);
                cx.on_window_closed(|cx| {
                    if cx.windows().is_empty() {
                        cx.quit();
                    }
                })
                .detach();
                if smoke {
                    let text = cx.text_system();
                    let font = text.resolve_font(&gpui::font(".SystemUIFont"));
                    let wide = text.advance(font, px(16.), 'M');
                    let narrow = text.advance(font, px(16.), 'i');
                    let native_font_metrics =
                        matches!((wide, narrow), (Ok(wide), Ok(narrow)) if wide.width > narrow.width);
                    cx.spawn(async move |cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(500))
                            .await;
                        tracing::info!(
                            native_window = result.get(),
                            native_font_metrics,
                            preview_painted = preview && presented.get(),
                            "GPUI smoke test completed"
                        );
                        // AppKit can exit the process when GPUI quits.
                        if !result.get() || !native_font_metrics || !presented.get() {
                            std::process::exit(1);
                        }
                        let _ = cx.update(|cx| cx.quit());
                    })
                    .detach();
                }
            }
            Err(error) => {
                tracing::error!(%error, "could not open desktop window");
                cx.quit();
            }
        }
    });
    if !opened.get() {
        return Err("No native GPUI window opened".into());
    }
    if !drawn.get() {
        return Err("The synthetic video preview did not render".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ending_pairing_invalidates_pending_consent_and_cached_routes() {
        let (answer, pending) = tokio::sync::watch::channel(None);
        let mut live = Live {
            pair_generation: 3,
            pair_status: Some(pairing::Status::Prompt {
                name: "Example".into(),
                code: None,
                answer,
            }),
            nearby: vec![NearbyDevice {
                name: "Example".into(),
                os: OperatingSystem::Mac,
                addresses: vec![([192, 168, 1, 2], 3000).into()],
                fingerprint: Some([42; 32]),
            }],
            ..Default::default()
        };
        live.end_pairing(Some(pairing::Status::Unavailable("Blocked".into())));
        assert!(pending.has_changed().is_err());
        assert_eq!(*pending.borrow(), None);
        assert!(live.nearby.is_empty());
        assert_ne!(live.pair_generation, 3);
        assert!(matches!(
            live.pair_status,
            Some(pairing::Status::Unavailable(_))
        ));
    }

    #[test]
    fn only_the_normal_launch_can_construct_live_services() {
        let preview = Launch::parse(&["--design-preview".into()]).unwrap();
        assert_eq!(preview, Launch::Design);
        assert!(!preview.live());
        assert!(!Launch::Smoke.live());
        assert!(!Launch::Video.live());
        assert!(!Launch::VideoSmoke.live());
        assert!(Launch::parse(&[]).unwrap().live());
        assert!(Launch::parse(&["--design-preview".into(), "--receive".into()]).is_none());
    }

    #[test]
    fn pairing_decision_cannot_be_replaced() {
        let mut decision = None;
        assert!(choose(&mut decision, false));
        assert!(!choose(&mut decision, true));
        assert_eq!(decision, Some(false));
    }
}
