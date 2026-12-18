use super::{
    PairedDevice, Palette, Pin,
    design::{self, Button},
    permission::{Access, Onboarding, Preferences},
    receiver::PeerSession,
};
use display_core::display::{Choice, Receiver};
use display_platform_macos::{
    input,
    permissions::{load_host_onboarding, open_screen_recording_settings, save_host_onboarding},
    stream::{capture_access_available, request_capture_access},
};
use display_protocol::{DisplayMode, SessionKind};
use gpui::{Context, Render, Window, div, prelude::*};
use std::{collections::BTreeMap, net::SocketAddr};
use tokio::sync::watch;

pub(super) struct RemoteReceiver {
    pub pin: [u8; 32],
    pub label: String,
    pub name: String,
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

// A live switch belongs to one outgoing session only. Publish false before
// closing so even a worker already reading the watch value sees revocation.
struct InputGrant {
    pin: Pin,
    allowed: watch::Sender<bool>,
}

impl InputGrant {
    fn set(&self, pin: Pin, allowed: bool) {
        if pin == self.pin {
            self.allowed.send_if_modified(|current| {
                let changed = *current != allowed;
                *current = allowed;
                changed
            });
        }
    }
}

impl Drop for InputGrant {
    fn drop(&mut self) {
        self.allowed.send_replace(false);
    }
}

pub(super) struct Hosting {
    onboarding: Onboarding,
    host: Option<watch::Sender<bool>>,
    input: Option<InputGrant>,
    pub(super) accessibility: bool,
    receiver: Option<RemoteReceiver>,
    restart: Option<Choice>,
    notice: Option<String>,
    session: Option<crate::session::HostProgress>,
    generation: u64,
    theme: display_core::config::Appearance,
    local_mode: display_protocol::DisplayMode,
}

impl Hosting {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_window_activation(window, |view, window, cx| {
            if window.is_window_active() {
                view.check(cx);
            }
        })
        .detach();
        cx.on_app_quit(|view, _| {
            view.restart = None;
            view.input = None;
            if let Some(host) = &view.host {
                host.send_replace(true);
            }
            async {}
        })
        .detach();

        let prefs = Preferences::from_bits(load_host_onboarding());
        Self {
            onboarding: Onboarding::new(prefs, capture_access_available()),
            host: None,
            input: None,
            accessibility: input::available(),
            receiver: None,
            restart: None,
            notice: None,
            session: None,
            generation: 0,
            theme: Default::default(),
            local_mode: display_core::config::Config::new("Local Display")
                .expect("valid name")
                .default_mode,
        }
    }

    pub(super) fn set_receiver(&mut self, receiver: RemoteReceiver, cx: &mut Context<Self>) {
        if self.host.is_none() {
            self.receiver = Some(receiver);
            if self.onboarding.prefs.pending.is_some() {
                self.onboarding.prefs.pending_remote = true;
                self.persist();
            }
            cx.notify();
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
        if !available && let Some(host) = &self.host {
            self.input = None;
            host.send_replace(true);
            self.notice = Some("Screen Recording was turned off. The session is stopping.".into());
        }
        cx.notify();
    }

    pub(super) fn choose(&mut self, selection: SessionKind, cx: &mut Context<Self>) {
        if display_platform_macos::updater::status().installing {
            return;
        }
        if self.host.is_some() {
            return;
        }
        self.notice = None;
        self.onboarding.prefs.pending = Some(selection);
        self.onboarding.prefs.pending_remote = self.receiver.is_some();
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
        if self.host.is_none() && self.onboarding.prefs.pending.is_some() && self.persist() {
            cx.restart();
        }
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.onboarding.prefs.pending = None;
        self.onboarding.prefs.pending_remote = false;
        self.notice = None;
        self.persist();
        cx.notify();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.check(cx);
        let Some(kind) = self.onboarding.prefs.pending else {
            return;
        };
        if self.host.is_some() || self.onboarding.access() != Access::Ready {
            return;
        }
        if self.onboarding.prefs.pending_remote && self.receiver.is_none() {
            return;
        }
        let (send, mut progress) = watch::channel(crate::session::HostProgress::Waiting);
        let (input, authorization) = watch::channel(
            self.receiver
                .as_ref()
                .is_some_and(|peer| display_pairing::remote_input_allowed(&peer.label, peer.pin)),
        );
        let session = match &self.receiver {
            Some(receiver) => crate::session::open_paired_host(
                &receiver.label,
                receiver.pin,
                &receiver.addresses,
                crate::session::Request {
                    kind,
                    mode: receiver.profile.resolve(receiver.choice).encoded,
                },
                receiver
                    .profile
                    .resolve(receiver.choice)
                    .workspace
                    .map(|w| w.scale),
                send,
                authorization,
            ),
            None => crate::session::open_local_host(
                cx,
                crate::session::Request {
                    kind,
                    mode: self.local_mode,
                },
                send,
            ),
        };
        match session {
            Ok((completion, stop)) => {
                self.host = Some(stop);
                self.input = self.receiver.as_ref().map(|peer| InputGrant {
                    pin: peer.pin,
                    allowed: input,
                });
                self.session = Some(crate::session::HostProgress::Waiting);
                self.generation = self.generation.wrapping_add(1);
                let generation = self.generation;
                cx.spawn(async move |view, cx| {
                    while progress.changed().await.is_ok() {
                        let state = progress.borrow_and_update().clone();
                        if view
                            .update(cx, |view, cx| {
                                if view.generation == generation
                                    && view.host.as_ref().is_some_and(|stop| !*stop.borrow())
                                {
                                    if matches!(state, crate::session::HostProgress::Active { .. })
                                        && !matches!(
                                            view.session,
                                            Some(crate::session::HostProgress::Active { .. })
                                        )
                                        && let Some(peer) = &view.receiver
                                    {
                                        peer.remember();
                                    }
                                    if view
                                        .input
                                        .as_ref()
                                        .is_some_and(|grant| *grant.allowed.borrow())
                                    {
                                        view.accessibility = input::available();
                                    }
                                    view.session = Some(state);
                                    cx.notify();
                                }
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
                self.onboarding.prefs.pending = None;
                self.onboarding.prefs.pending_remote = false;
                self.notice = None;
                self.persist();
                cx.spawn(async move |view, cx| {
                    let result = completion.await;
                    let _ = view.update(cx, |view, cx| {
                        view.host = None;
                        view.input = None;
                        view.session = None;
                        let restart = view.restart.take();
                        match result {
                            Ok(Ok(())) => {
                                // Completion owns capture teardown and display removal.
                                // Never start a second lease before that barrier.
                                if let Some(choice) = restart
                                    && let Some(peer) = &mut view.receiver
                                {
                                    peer.choice = choice;
                                    view.choose(choice.kind, cx);
                                    return;
                                }
                                if view.notice.as_deref() == Some("Disconnecting…") {
                                    view.notice = None;
                                }
                            }
                            Ok(Err(error)) => view.notice = Some(error.to_string()),
                            Err(_) => {
                                view.notice = Some("The display session ended unexpectedly.".into())
                            }
                        }
                        view.check(cx);
                        cx.notify();
                    });
                })
                .detach();
            }
            Err(error) => self.notice = Some(error.to_string()),
        }
        cx.notify();
    }
}

impl Hosting {
    pub(super) fn show_session(&self) -> bool {
        self.host.is_some() || self.onboarding.prefs.pending.is_some() || self.notice.is_some()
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

    pub(super) fn clear_receiver(&mut self, cx: &mut Context<Self>) {
        self.input = None;
        if let Some(stop) = &self.host {
            stop.send_replace(true);
        }
        self.restart = None;
        self.receiver = None;
        self.cancel(cx);
    }

    pub(super) fn forget_receiver(&mut self, forgotten: [u8; 32], cx: &mut Context<Self>) {
        if self
            .receiver
            .as_ref()
            .is_some_and(|receiver| receiver.pin == forgotten)
        {
            self.clear_receiver(cx);
        }
    }

    pub(super) fn set_remote_input(&self, pin: Pin, allowed: bool) {
        if let Some(input) = &self.input {
            input.set(pin, allowed);
        }
    }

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
        let Some(peer) = &self.receiver else { return };
        match trusted.get(&peer.pin) {
            None => self.clear_receiver(cx),
            Some(device) if !device.remote_input => self.set_remote_input(peer.pin, false),
            Some(_) => {}
        }
    }

    pub(super) fn busy(&self) -> bool {
        self.host.is_some()
    }

    pub(super) fn permission_pending(&self) -> bool {
        self.onboarding.prefs.pending.is_some()
    }

    pub(super) fn active_extension(&self) -> Option<(u32, super::Pin)> {
        let (kind, _, id) = self.captured_display()?;
        let receiver = self.receiver.as_ref()?;
        (kind == SessionKind::Extend && !*self.host.as_ref()?.borrow())
            .then_some((id, receiver.pin))
    }

    pub(super) fn captured_display(&self) -> Option<(SessionKind, DisplayMode, u32)> {
        match self.session.as_ref()? {
            crate::session::HostProgress::Active {
                kind,
                mode,
                display_id,
                ..
            } => Some((*kind, *mode, *display_id)),
            _ => None,
        }
    }

    pub(super) fn peer_session(&self, pin: [u8; 32]) -> Option<PeerSession> {
        use crate::session::HostProgress;

        if self
            .receiver
            .as_ref()
            .is_none_or(|receiver| receiver.pin != pin)
        {
            return None;
        }
        if let Some(stop) = &self.host {
            return Some(if *stop.borrow() {
                PeerSession::Disconnecting
            } else {
                match &self.session {
                    Some(HostProgress::Active {
                        kind,
                        mode,
                        statistics,
                        ..
                    }) => PeerSession::Connected {
                        kind: *kind,
                        mode: *mode,
                        statistics: Some(statistics.clone()),
                        local_is_host: true,
                    },
                    Some(HostProgress::Interrupted) => PeerSession::Interrupted,
                    Some(HostProgress::Starting) => PeerSession::Connecting,
                    Some(HostProgress::Waiting) | None => PeerSession::Waiting,
                }
            });
        }
        if self.onboarding.prefs.pending.is_none() {
            return self.notice.clone().map(PeerSession::Failed);
        }
        None
    }

    pub(super) fn stop_peer(&mut self, pin: [u8; 32], cx: &mut Context<Self>) {
        if self
            .receiver
            .as_ref()
            .is_some_and(|receiver| receiver.pin == pin)
        {
            self.stop(cx);
        }
    }

    pub(super) fn dismiss_peer_error(&mut self, pin: [u8; 32], cx: &mut Context<Self>) {
        if matches!(self.peer_session(pin), Some(PeerSession::Failed(_))) {
            self.notice = None;
            cx.notify();
        }
    }

    pub(super) fn displayed(&self) -> Option<&RemoteReceiver> {
        self.captured_display()?;
        if *self.host.as_ref()?.borrow() {
            return None;
        }
        self.receiver.as_ref()
    }

    pub(super) fn reconfigure(
        &mut self,
        pin: super::Pin,
        choice: Choice,
        defaults: Choice,
        cx: &mut Context<Self>,
    ) {
        let Some(peer) = self.displayed().filter(|peer| peer.pin == pin) else {
            return;
        };
        let unchanged = peer.profile.resolve(choice) == peer.profile.resolve(peer.choice);
        if let Some(receiver) = &mut self.receiver {
            receiver.defaults = defaults;
            if unchanged {
                receiver.choice = choice;
                receiver.remember();
                cx.notify();
                return;
            }
        }
        self.stop(cx);
        self.restart = Some(choice);
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.restart = None;
        self.input = None;
        if let Some(stop) = &self.host {
            stop.send_replace(true);
            self.notice = Some("Disconnecting…".into());
        }
        cx.notify();
    }
}

impl Render for Hosting {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::new(self.theme, window.appearance());
        let mut section = design::panel(p);
        let name = self
            .receiver
            .as_ref()
            .map_or("This Mac", |receiver| receiver.name.as_str())
            .to_owned();
        let mut actions = div().flex().flex_wrap().gap_2().items_center();
        if self.host.is_some() {
            let (state, copy, tone) = match self.session.as_ref() {
                Some(crate::session::HostProgress::Active { kind, mode, .. }) => {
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
                Some(crate::session::HostProgress::Interrupted) => (
                    "Ready to reconnect",
                    "Waiting for the receiver to return.".into(),
                    p.warning,
                ),
                Some(crate::session::HostProgress::Starting) => (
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
            section = section
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .gap_2()
                        .child(design::heading(name))
                        .child(design::status(state, tone)),
                )
                .child(design::detail(copy, p))
                .child(actions.child(design::button(
                    "stop-host",
                    "Disconnect",
                    p,
                    Button::Secondary,
                    cx,
                    |view, _, cx| view.stop(cx),
                )));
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
                    if self.onboarding.prefs.pending_remote && self.receiver.is_none() =>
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
    fn input_changes_are_scoped_to_the_selected_session_and_revoke_on_drop() {
        let (allowed, mut receiver) = watch::channel(false);
        let grant = InputGrant {
            pin: [1; 32],
            allowed,
        };
        grant.set([2; 32], true);
        assert!(!*receiver.borrow_and_update());
        grant.set([1; 32], true);
        assert!(*receiver.borrow_and_update());
        grant.set([2; 32], false);
        assert!(*receiver.borrow_and_update());
        grant.set([1; 32], false);
        assert!(!*receiver.borrow_and_update());
        grant.set([1; 32], true);
        drop(grant);
        assert!(!*receiver.borrow());
        assert!(receiver.has_changed().is_err());
    }
}
