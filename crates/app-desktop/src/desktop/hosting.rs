use super::{PairedDevice, Pin, receiver::PeerSession};
#[cfg(target_os = "macos")]
use super::{
    Palette,
    design::{self, Button},
    permission::{Access, Onboarding, Preferences},
};
use crate::session::HostProgress;
use display_core::display::{Choice, Receiver};
#[cfg(target_os = "macos")]
use display_platform_macos::{
    input,
    permissions::{load_host_onboarding, open_screen_recording_settings, save_host_onboarding},
    stream::{capture_access_available, request_capture_access},
};
use display_protocol::{DisplayMode, SessionKind};
use gpui::{Context, Window};
#[cfg(target_os = "macos")]
use gpui::{Render, div, prelude::*};
use std::{collections::BTreeMap, net::SocketAddr};
use tokio::sync::watch;

pub(super) fn available() -> bool {
    #[cfg(windows)]
    {
        static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *AVAILABLE.get_or_init(display_platform_windows::host::available)
    }
    #[cfg(target_os = "macos")]
    {
        true
    }
}

pub(super) struct RemoteReceiver {
    pub pin: [u8; 32],
    pub label: String,
    pub addresses: Vec<SocketAddr>,
    pub profile: Receiver,
    pub choice: Choice,
    pub defaults: Choice,
}

impl RemoteReceiver {
    fn remember(&self) {
        let result = if self.choice == self.defaults.for_receiver(self.profile) {
            super::modes::forget(self.pin)
        } else {
            super::modes::save(Some(self.pin), self.choice)
        };
        if result.is_err() {
            tracing::warn!("Unable to save display preferences");
        }
    }
}

// Revoke authorization before signaling stop, including during trust removal.
struct InputGrant(watch::Sender<bool>);

impl Drop for InputGrant {
    fn drop(&mut self) {
        self.0.send_replace(false);
    }
}

struct HostedDisplay {
    receiver: Option<RemoteReceiver>,
    stop: watch::Sender<bool>,
    input: Option<InputGrant>,
    progress: HostProgress,
    generation: u64,
    restart: Option<Choice>,
}

impl HostedDisplay {
    fn stop(&mut self) {
        self.restart = None;
        self.input = None;
        self.stop.send_replace(true);
    }

    fn forget(&mut self) {
        self.stop();
        self.receiver = None;
    }

    fn captured(&self) -> Option<(SessionKind, DisplayMode, u32)> {
        match self.progress {
            HostProgress::Active {
                kind,
                mode,
                display_id,
                ..
            } => Some((kind, mode, display_id)),
            _ => None,
        }
    }

    fn active(&self) -> Option<SessionKind> {
        if *self.stop.borrow() {
            return None;
        }
        match self.progress {
            HostProgress::Active { kind, .. } => Some(kind),
            _ => None,
        }
    }
}

type Sessions = BTreeMap<Option<Pin>, HostedDisplay>;

fn current_session(
    sessions: &mut Sessions,
    key: Option<Pin>,
    generation: u64,
) -> Option<&mut HostedDisplay> {
    sessions
        .get_mut(&key)
        .filter(|session| session.generation == generation)
}

pub(super) struct Hosting {
    #[cfg(target_os = "macos")]
    onboarding: Onboarding,
    sessions: Sessions,
    failures: BTreeMap<Pin, String>,
    #[cfg(target_os = "macos")]
    pub(super) accessibility: bool,
    #[cfg(target_os = "macos")]
    pending_receiver: Option<RemoteReceiver>,
    #[cfg(target_os = "macos")]
    notice: Option<String>,
    generation: u64,
    #[cfg(target_os = "macos")]
    theme: display_core::config::Appearance,
    #[cfg(target_os = "macos")]
    local_mode: DisplayMode,
}

impl Hosting {
    pub(super) fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        #[cfg(target_os = "macos")]
        cx.observe_window_activation(_window, |view, window, cx| {
            if window.is_window_active() {
                view.check(cx);
            }
        })
        .detach();
        cx.on_app_quit(|view, _| {
            for session in view.sessions.values_mut() {
                session.stop();
            }
            async {}
        })
        .detach();

        #[cfg(target_os = "macos")]
        let prefs = Preferences::from_bits(load_host_onboarding());
        Self {
            #[cfg(target_os = "macos")]
            onboarding: Onboarding::new(prefs, capture_access_available()),
            sessions: BTreeMap::new(),
            failures: BTreeMap::new(),
            #[cfg(target_os = "macos")]
            accessibility: input::available(),
            #[cfg(target_os = "macos")]
            pending_receiver: None,
            #[cfg(target_os = "macos")]
            notice: None,
            generation: 0,
            #[cfg(target_os = "macos")]
            theme: Default::default(),
            #[cfg(target_os = "macos")]
            local_mode: display_core::config::Config::new("Local Display")
                .expect("valid name")
                .default_mode,
        }
    }

    pub(super) fn choose_remote(&mut self, receiver: RemoteReceiver, cx: &mut Context<Self>) {
        if !self.can_start_peer(receiver.pin) {
            return;
        }
        let kind = receiver.choice.kind;
        self.failures.remove(&receiver.pin);
        #[cfg(target_os = "macos")]
        self.choose(kind, Some(receiver), cx);
        #[cfg(windows)]
        self.start_session(kind, Some(receiver), cx);
    }
}

#[cfg(target_os = "macos")]
impl Hosting {
    pub(super) fn choose_local(&mut self, kind: SessionKind, cx: &mut Context<Self>) {
        if !self.busy() {
            self.choose(kind, None, cx);
        }
    }

    fn persist(&mut self) -> bool {
        if save_host_onboarding(self.onboarding.prefs.bits()) {
            true
        } else {
            self.notice = Some("Local Display could not save your hosting setup.".into());
            false
        }
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        self.accessibility = input::available();
        let before = self.onboarding.prefs;
        let available = capture_access_available();
        self.onboarding.check(available);
        if self.onboarding.prefs != before {
            self.persist();
        }
        if !available && self.busy() {
            for session in self.sessions.values_mut() {
                session.stop();
            }
            self.notice =
                Some("Screen Recording was turned off. Display sessions are stopping.".into());
        }
        cx.notify();
    }

    fn choose(
        &mut self,
        kind: SessionKind,
        receiver: Option<RemoteReceiver>,
        cx: &mut Context<Self>,
    ) {
        if display_platform_macos::updater::status().installing {
            return;
        }
        self.notice = None;
        self.onboarding.prefs.pending = Some(kind);
        self.onboarding.prefs.pending_remote = receiver.is_some();
        self.pending_receiver = receiver;
        self.check(cx);
        self.persist();
        if self.onboarding.access() == Access::Ready {
            self.start(cx);
        }
    }

    fn request(&mut self, cx: &mut Context<Self>) {
        self.check(cx);
        let previous = self.onboarding.prefs;
        if self.onboarding.begin_request() {
            if self.persist() {
                request_capture_access();
                self.check(cx);
            } else {
                self.onboarding.prefs = previous;
                cx.notify();
            }
        }
    }

    fn settings(&mut self, cx: &mut Context<Self>) {
        self.notice = None;
        if !open_screen_recording_settings() {
            self.notice = Some(
                "Open System Settings → Privacy & Security → Screen & System Audio Recording."
                    .into(),
            );
        }
        cx.notify();
    }

    fn relaunch(&mut self, cx: &mut Context<Self>) {
        if !self.busy() && self.onboarding.prefs.pending.is_some() && self.persist() {
            cx.restart();
        }
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.pending_receiver = None;
        self.clear_pending();
        self.notice = None;
        cx.notify();
    }

    fn clear_pending(&mut self) {
        self.onboarding.prefs.pending = None;
        self.onboarding.prefs.pending_remote = false;
        self.persist();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.check(cx);
        let Some(kind) = self.onboarding.prefs.pending else {
            return;
        };
        if self.onboarding.access() != Access::Ready
            || self.onboarding.prefs.pending_remote && self.pending_receiver.is_none()
            || match &self.pending_receiver {
                Some(peer) => !self.can_start_peer(peer.pin),
                None => self.busy(),
            }
        {
            return;
        }
        let receiver = self.pending_receiver.take();
        self.clear_pending();
        self.start_session(kind, receiver, cx);
    }
}

impl Hosting {
    fn start_session(
        &mut self,
        kind: SessionKind,
        receiver: Option<RemoteReceiver>,
        cx: &mut Context<Self>,
    ) {
        let key = receiver.as_ref().map(|peer| peer.pin);
        let (send, mut progress) = watch::channel(HostProgress::Waiting);
        let supports_input = cfg!(target_os = "macos") || kind == SessionKind::Extend;
        let (input, authorization) = watch::channel(
            supports_input
                && receiver.as_ref().is_some_and(|peer| {
                    display_pairing::remote_input_allowed(&peer.label, peer.pin)
                }),
        );
        let session = match &receiver {
            Some(peer) => {
                let plan = peer.profile.resolve(peer.choice);
                crate::session::open_paired_host(
                    &peer.label,
                    peer.pin,
                    &peer.addresses,
                    crate::session::Request {
                        kind,
                        mode: plan.encoded,
                    },
                    #[cfg(target_os = "macos")]
                    plan.workspace.map(|w| w.scale),
                    #[cfg(windows)]
                    None,
                    send,
                    authorization,
                )
            }
            #[cfg(target_os = "macos")]
            None => crate::session::open_local_host(
                cx,
                crate::session::Request {
                    kind,
                    mode: self.local_mode,
                },
                send,
            ),
            #[cfg(windows)]
            None => return,
        };
        let (completion, stop) = match session {
            Ok(session) => session,
            Err(error) => {
                self.record_failure(key, error.to_string());
                cx.notify();
                return;
            }
        };
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.sessions.insert(
            key,
            HostedDisplay {
                receiver,
                stop,
                input: key.filter(|_| supports_input).map(|_| InputGrant(input)),
                progress: HostProgress::Waiting,
                generation,
                restart: None,
            },
        );
        cx.spawn(async move |view, cx| {
            while progress.changed().await.is_ok() {
                let state = progress.borrow_and_update().clone();
                if view
                    .update(cx, |view, cx| {
                        let Some(session) = current_session(&mut view.sessions, key, generation)
                        else {
                            return;
                        };
                        if *session.stop.borrow() {
                            return;
                        }
                        if matches!(state, HostProgress::Active { .. })
                            && !matches!(session.progress, HostProgress::Active { .. })
                            && let Some(peer) = &session.receiver
                        {
                            peer.remember();
                        }
                        #[cfg(target_os = "macos")]
                        if session
                            .input
                            .as_ref()
                            .is_some_and(|grant| *grant.0.borrow())
                        {
                            view.accessibility = input::available();
                        }
                        session.progress = state;
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |view, cx| {
            let result = completion.await;
            let _ = view.update(cx, |view, cx| {
                if current_session(&mut view.sessions, key, generation).is_none() {
                    return;
                }
                let mut session = view.sessions.remove(&key).expect("current session");
                let still_trusted = key.is_none() || session.receiver.is_some();
                // The worker has released its capture and virtual display. Reopen
                // only this peer when its settings changed.
                match result {
                    Ok(Ok(())) => {
                        if let Some(choice) = session.restart
                            && let Some(mut peer) = session.receiver.take()
                        {
                            peer.choice = choice;
                            view.choose_remote(peer, cx);
                        }
                    }
                    Ok(Err(error)) if still_trusted => {
                        view.record_failure(key, error.to_string());
                    }
                    Err(_) if still_trusted => {
                        view.record_failure(key, "The display session ended unexpectedly.".into());
                    }
                    _ => {}
                }
                #[cfg(target_os = "macos")]
                view.check(cx);
                #[cfg(windows)]
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn record_failure(&mut self, key: Option<Pin>, error: String) {
        if let Some(pin) = key {
            self.failures.insert(pin, error);
        } else {
            #[cfg(target_os = "macos")]
            {
                self.notice = Some(error);
            }
        }
    }
}

#[cfg(target_os = "macos")]
impl Hosting {
    pub(super) fn show_session(&self) -> bool {
        self.sessions.contains_key(&None) || self.permission_pending() || self.notice.is_some()
    }

    pub(super) fn set_preferences(
        &mut self,
        config: &display_core::config::Config,
        cx: &mut Context<Self>,
    ) {
        self.theme = config.appearance;
        self.local_mode = config.default_mode;
        cx.notify();
    }

    pub(super) fn permission_label(&self) -> &'static str {
        match self.onboarding.access() {
            Access::Explain => "Not requested",
            Access::Settings if self.onboarding.prefs.had_access() => "Access revoked",
            Access::Settings => "Approval needed",
            Access::Relaunch => "Relaunch required",
            Access::Ready => "Granted",
        }
    }

    pub(super) fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.settings(cx);
    }
}

impl Hosting {
    pub(super) fn forget_receiver(&mut self, pin: Pin, cx: &mut Context<Self>) {
        if let Some(session) = self.sessions.get_mut(&Some(pin)) {
            session.forget();
        }
        self.failures.remove(&pin);
        #[cfg(target_os = "macos")]
        if self
            .pending_receiver
            .as_ref()
            .is_some_and(|peer| peer.pin == pin)
        {
            self.cancel(cx);
        }
        cx.notify();
    }

    pub(super) fn set_remote_input(&self, pin: Pin, allowed: bool) {
        if let Some(grant) = self
            .sessions
            .get(&Some(pin))
            .and_then(|session| session.input.as_ref())
        {
            grant.0.send_if_modified(|current| {
                let changed = *current != allowed;
                *current = allowed;
                changed
            });
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn request_input_access(&mut self, cx: &mut Context<Self>) {
        self.accessibility = input::available() || input::request_access();
        cx.notify();
        if !self.accessibility {
            // The prompt can finish after window activation, including when
            // System Settings is already open on another display.
            cx.spawn(async move |view, cx| {
                for _ in 0..30 {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(1))
                        .await;
                    let waiting = view.update(cx, |view, cx| {
                        if view.accessibility {
                            return false;
                        }
                        if input::available() {
                            view.accessibility = true;
                            cx.notify();
                        }
                        !view.accessibility
                    });
                    if !matches!(waiting, Ok(true)) {
                        break;
                    }
                }
            })
            .detach();
        }
    }

    pub(super) fn recheck_trust(
        &mut self,
        trusted: &BTreeMap<Pin, PairedDevice>,
        cx: &mut Context<Self>,
    ) {
        for (&key, session) in &mut self.sessions {
            if let Some(pin) = key {
                match trusted.get(&pin) {
                    None => session.forget(),
                    Some(device) if !device.remote_input => {
                        if let Some(grant) = &session.input {
                            grant.0.send_replace(false);
                        }
                    }
                    Some(_) => {}
                }
            }
        }
        self.failures.retain(|pin, _| trusted.contains_key(pin));
        #[cfg(target_os = "macos")]
        if self
            .pending_receiver
            .as_ref()
            .is_some_and(|peer| !trusted.contains_key(&peer.pin))
        {
            self.cancel(cx);
        }
        cx.notify();
    }

    pub(super) fn busy(&self) -> bool {
        !self.sessions.is_empty()
    }

    pub(super) fn can_start_peer(&self, pin: Pin) -> bool {
        !self.sessions.contains_key(&None) && !self.sessions.contains_key(&Some(pin))
    }

    pub(super) fn permission_pending(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.onboarding.prefs.pending.is_some()
        }
        #[cfg(windows)]
        {
            false
        }
    }

    pub(super) fn active_extensions(&self) -> impl Iterator<Item = (u32, Pin)> + '_ {
        self.sessions.iter().filter_map(|(&pin, session)| {
            let (kind, _, id) = session.captured().filter(|_| !*session.stop.borrow())?;
            (kind == SessionKind::Extend).then_some((id, pin?))
        })
    }

    pub(super) fn active_mirror(&self) -> Option<Pin> {
        self.sessions
            .iter()
            .find_map(|(&pin, session)| (session.active()? == SessionKind::Mirror).then_some(pin?))
    }

    #[cfg(target_os = "macos")]
    pub(super) fn captured_displays(
        &self,
    ) -> impl Iterator<Item = (SessionKind, DisplayMode, u32)> + '_ {
        self.sessions.values().filter_map(HostedDisplay::captured)
    }

    pub(super) fn peer_session(&self, pin: Pin) -> Option<PeerSession> {
        if let Some(session) = self.sessions.get(&Some(pin)) {
            return Some(if *session.stop.borrow() {
                PeerSession::Disconnecting
            } else {
                match &session.progress {
                    HostProgress::Active {
                        kind,
                        mode,
                        statistics,
                        ..
                    } => PeerSession::Connected {
                        kind: *kind,
                        mode: *mode,
                        statistics: Some(statistics.clone()),
                        local_is_host: true,
                    },
                    HostProgress::Interrupted => PeerSession::Interrupted,
                    HostProgress::Starting => PeerSession::Connecting,
                    HostProgress::Waiting => PeerSession::Waiting,
                }
            });
        }
        self.failures.get(&pin).cloned().map(PeerSession::Failed)
    }

    pub(super) fn connection_type(&self, pin: Pin) -> Option<&'static str> {
        match &self.sessions.get(&Some(pin))?.progress {
            HostProgress::Active { link, .. } => Some(*link),
            _ => None,
        }
    }

    pub(super) fn stop_peer(&mut self, pin: Pin, cx: &mut Context<Self>) {
        if let Some(session) = self.sessions.get_mut(&Some(pin)) {
            session.stop();
            cx.notify();
        }
    }

    pub(super) fn dismiss_peer_error(&mut self, pin: Pin, cx: &mut Context<Self>) {
        if self.failures.remove(&pin).is_some() {
            cx.notify();
        }
    }

    pub(super) fn displayed(&self, pin: Pin) -> Option<&RemoteReceiver> {
        let session = self.sessions.get(&Some(pin))?;
        session.active()?;
        session.receiver.as_ref()
    }

    pub(super) fn reconfigure(
        &mut self,
        pin: Pin,
        choice: Choice,
        defaults: Choice,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.sessions.get_mut(&Some(pin)) else {
            return;
        };
        if session.active().is_none() {
            return;
        }
        let Some(peer) = &mut session.receiver else {
            return;
        };
        peer.defaults = defaults;
        if peer.profile.resolve(choice) == peer.profile.resolve(peer.choice) {
            peer.choice = choice;
            peer.remember();
        } else {
            session.stop();
            session.restart = Some(choice);
        }
        cx.notify();
    }
}

#[cfg(target_os = "macos")]
impl Render for Hosting {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::new(self.theme, window.appearance());
        let mut section = design::panel(p);
        let mut actions = div().flex().flex_wrap().gap_2().items_center();
        if let Some(session) = self.sessions.get(&None) {
            let (state, copy, tone) = match &session.progress {
                HostProgress::Active { kind, mode, .. } => {
                    let label = if *kind == SessionKind::Extend {
                        "Extended display"
                    } else {
                        "Mirrored display"
                    };
                    (
                        "Connected",
                        format!(
                            "{label} · {} × {} · {} Hz",
                            mode.width,
                            mode.height,
                            mode.refresh_millihertz / 1000
                        ),
                        p.success,
                    )
                }
                HostProgress::Interrupted => (
                    "Ready to reconnect",
                    "Waiting for the receiver to return.".into(),
                    p.warning,
                ),
                HostProgress::Starting => (
                    "Connecting",
                    "Preparing the requested display.".into(),
                    p.accent,
                ),
                _ => (
                    "Waiting for receiver",
                    "The other computer will open a display window when it accepts.".into(),
                    p.accent,
                ),
            };
            let stopping = *session.stop.borrow();
            section = section
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .gap_2()
                        .child(design::heading("This Mac"))
                        .child(design::status(
                            if stopping { "Disconnecting" } else { state },
                            tone,
                        )),
                )
                .child(design::detail(copy, p))
                .when(!stopping, |section| {
                    section.child(actions.child(design::button(
                        "stop-host",
                        "Disconnect",
                        p,
                        Button::Secondary,
                        cx,
                        |view, _, cx| {
                            if let Some(session) = view.sessions.get_mut(&None) {
                                session.stop();
                                cx.notify();
                            }
                        },
                    )))
                });
        } else if let Some(kind) = self.onboarding.prefs.pending {
            let (title, message) = match self.onboarding.access() {
                Access::Explain => {
                    actions = actions.child(design::button(
                        "request-recording",
                        "Allow Screen Recording",
                        p,
                        Button::Primary,
                        cx,
                        |view, _, cx| view.request(cx),
                    ));
                    (
                        "Allow Screen Recording",
                        "macOS needs your permission to share a display. Receiving a display works without Screen Recording.",
                    )
                }
                Access::Settings => {
                    actions = actions
                        .child(design::button(
                            "recording-settings",
                            "Open System Settings",
                            p,
                            Button::Primary,
                            cx,
                            |view, _, cx| view.settings(cx),
                        ))
                        .child(design::button(
                            "retry-relaunch",
                            "Quit & Relaunch",
                            p,
                            Button::Secondary,
                            cx,
                            |view, _, cx| view.relaunch(cx),
                        ));
                    (
                        self.permission_label(),
                        "Enable this app in Screen & System Audio Recording. If you already enabled it, quit and relaunch.",
                    )
                }
                Access::Relaunch => {
                    actions = actions.child(design::button(
                        "relaunch-host",
                        "Quit & Relaunch",
                        p,
                        Button::Primary,
                        cx,
                        |view, _, cx| view.relaunch(cx),
                    ));
                    (
                        "Restart to share your screen",
                        "Screen Recording is enabled. Your chosen mode will be ready when the app reopens.",
                    )
                }
                Access::Ready
                    if self.onboarding.prefs.pending_remote && self.pending_receiver.is_none() =>
                {
                    (
                        "Resume hosting",
                        "Select your paired receiver again to resume hosting.",
                    )
                }
                Access::Ready => {
                    let label = if kind == SessionKind::Extend {
                        "Start extended display"
                    } else {
                        "Start mirroring"
                    };
                    actions = actions.child(design::button(
                        "resume-host",
                        label,
                        p,
                        Button::Primary,
                        cx,
                        |view, _, cx| view.start(cx),
                    ));
                    ("Ready to share", "Screen Recording is allowed on this Mac.")
                }
            };
            actions = actions.child(design::button(
                "cancel-host",
                "Cancel",
                p,
                Button::Quiet,
                cx,
                |view, _, cx| view.cancel(cx),
            ));
            section = section
                .child(design::heading(title))
                .child(design::detail(message, p))
                .child(actions);
        } else {
            section = section
                .child(design::heading("Display session ended"))
                .child(design::button(
                    "dismiss-host-notice",
                    "Dismiss",
                    p,
                    Button::Quiet,
                    cx,
                    |view, _, cx| view.cancel(cx),
                ));
        }
        section.when_some(self.notice.clone(), |section, notice| {
            section.child(design::notification(notice, p.warning, p))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopping_one_peer_revokes_only_its_input_and_preserves_the_other_session() {
        fn session(
            generation: u64,
        ) -> (HostedDisplay, watch::Receiver<bool>, watch::Receiver<bool>) {
            let (stop, stopped) = watch::channel(false);
            let (grant, allowed) = watch::channel(true);
            (
                HostedDisplay {
                    receiver: None,
                    stop,
                    input: Some(InputGrant(grant)),
                    progress: HostProgress::Waiting,
                    generation,
                    restart: None,
                },
                stopped,
                allowed,
            )
        }

        let a = Some([1; 32]);
        let b = Some([2; 32]);
        let (first, first_stopped, first_allowed) = session(1);
        let (second, second_stopped, second_allowed) = session(2);
        let mut sessions = BTreeMap::from([(a, first), (b, second)]);
        assert!(current_session(&mut sessions, a, 2).is_none());
        current_session(&mut sessions, a, 1).unwrap().stop();
        sessions.remove(&a);
        assert!(*first_stopped.borrow());
        assert!(!*first_allowed.borrow());
        assert!(!*second_stopped.borrow());
        assert!(*second_allowed.borrow());
        assert!(current_session(&mut sessions, b, 2).is_some());
        let (replacement, _, _) = session(3);
        sessions.insert(a, replacement);
        assert!(current_session(&mut sessions, a, 1).is_none());
    }
}
