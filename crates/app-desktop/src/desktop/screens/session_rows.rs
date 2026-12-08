use super::*;
use crate::desktop::receiver::PeerSession;
use std::time::Duration;

impl Desktop {
    pub(in crate::desktop) fn session_busy(&self, cx: &Context<Self>) -> bool {
        if let Some(preview) = &self.preview {
            return preview.session.is_some_and(design_preview::Session::busy);
        }
        #[cfg(target_os = "macos")]
        if self.hosting().is_some_and(|host| {
            let host = host.read(cx);
            host.busy() || host.permission_pending()
        }) {
            return true;
        }
        self.receiver()
            .is_some_and(|receiver| receiver.read(cx).busy())
    }

    pub(super) fn peer_session(&self, pin: Pin, cx: &Context<Self>) -> Option<PeerSession> {
        if let Some(preview) = &self.preview {
            if self.destination != Some(pin) {
                return None;
            }
            use design_preview::Session::*;
            return match preview.session? {
                Connecting => Some(PeerSession::Connecting),
                state @ (Extend | Mirror) => Some(PeerSession::Connected {
                    kind: if matches!(state, Extend) {
                        SessionKind::Extend
                    } else {
                        SessionKind::Mirror
                    },
                    mode: self.mode,
                    stats: Some("59 fps · 9.2 Mb/s · 5 ms network RTT".into()),
                }),
                Interrupted => Some(PeerSession::Interrupted),
                Disconnecting => Some(PeerSession::Disconnecting),
                Failed => Some(PeerSession::Failed(
                    "The receiver stopped responding. Try again when it’s ready.".into(),
                )),
                Permission | Granted | Denied => None,
            };
        }
        #[cfg(target_os = "macos")]
        if let Some(session) = self
            .hosting()
            .and_then(|host| host.read(cx).peer_session(pin))
        {
            return Some(session);
        }
        self.receiver()
            .and_then(|receiver| receiver.read(cx).peer_session(pin))
    }

    fn stop_peer(&mut self, pin: Pin, cx: &mut Context<Self>) {
        self.show_statistics = false;
        if let Some(preview) = &mut self.preview {
            preview.playback = preview.playback.wrapping_add(1);
            preview.session = Some(design_preview::Session::Disconnecting);
            let playback = preview.playback;
            cx.spawn(async move |view, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(700))
                    .await;
                let _ = view.update(cx, |view, cx| {
                    if let Some(preview) = view
                        .preview
                        .as_mut()
                        .filter(|preview| preview.playback == playback)
                    {
                        preview.session = None;
                        view.destination = None;
                        cx.notify();
                    }
                });
            })
            .detach();
            cx.notify();
            return;
        }
        #[cfg(target_os = "macos")]
        if let Some(host) = self.hosting() {
            host.update(cx, |host, cx| host.stop_peer(pin, cx));
        }
        if let Some(receiver) = self.receiver() {
            receiver.update(cx, |receiver, cx| receiver.stop_peer(pin, cx));
        }
    }

    pub(in crate::desktop) fn dismiss_peer_error(&mut self, pin: Pin, cx: &mut Context<Self>) {
        if let Some(preview) = &mut self.preview {
            preview.session = None;
        }
        #[cfg(target_os = "macos")]
        if let Some(host) = self.hosting() {
            host.update(cx, |host, cx| host.dismiss_peer_error(pin, cx));
        }
        if let Some(receiver) = self.receiver() {
            receiver.update(cx, |receiver, cx| receiver.dismiss_peer_error(pin, cx));
        }
        cx.notify();
    }

    pub(super) fn open_connection(&mut self, pin: Pin, cx: &mut Context<Self>) {
        if self.session_busy(cx) || !self.available.get(&pin).is_some_and(relevant) {
            return;
        }
        self.dismiss_peer_error(pin, cx);
        self.kind = self.config.default_kind;
        self.mode = self.config.default_mode;
        self.receive_session = cfg!(windows)
            || self
                .available
                .get(&pin)
                .is_some_and(|device| !device.can_receive && device.can_host);
        self.dialog = Some(Dialog::Connect(pin));
        cx.notify();
    }

    pub(super) fn active_device_row(
        &self,
        pin: Pin,
        session: PeerSession,
        p: Palette,
        motion_enabled: bool,
        cx: &Context<Self>,
    ) -> Div {
        use PeerSession::*;
        use motion::Phase;
        let Some(device) = self.trusted.get(&pin) else {
            return div();
        };
        let (label, copy, color, phase) = match &session {
            #[cfg(target_os = "macos")]
            Waiting => (
                "Waiting for receiver",
                "Select this Mac in Displays on the receiving computer.".into(),
                p.accent,
                Phase::Connecting,
            ),
            Connecting => (
                "Connecting",
                "Preparing the display.".into(),
                p.accent,
                Phase::Connecting,
            ),
            Connected { kind, mode, .. } => (
                "Connected",
                format!(
                    "{} · {} × {} · {}\u{a0}Hz",
                    if *kind == SessionKind::Extend {
                        "Extended display"
                    } else {
                        "Mirrored display"
                    },
                    mode.width,
                    mode.height,
                    mode.refresh_millihertz / 1000
                ),
                p.success,
                Phase::Connected,
            ),
            Interrupted => (
                "Interrupted",
                "Waiting for the connection to return.".into(),
                p.warning,
                Phase::Interrupted,
            ),
            Disconnecting => (
                "Disconnecting",
                "Closing the display session.".into(),
                p.muted,
                Phase::Disconnecting,
            ),
            Failed(error) => ("Connection failed", error.clone(), p.error, Phase::Failed),
        };
        let link_id = device_id("session-link", pin);
        let link_id = if let Some(preview) = &self.preview {
            gpui::SharedString::from(format!("{link_id}-{}", preview.playback))
        } else {
            link_id
        };
        let actions = div().flex().items_center().gap_1().flex_shrink_0();
        let actions = match session {
            Disconnecting => actions,
            Failed(_) => actions
                .child(button(
                    "dismiss-peer-error",
                    "Dismiss",
                    p,
                    Button::Quiet,
                    cx,
                    move |view, _, cx| view.dismiss_peer_error(pin, cx),
                ))
                .when(self.available.get(&pin).is_some_and(relevant), |actions| {
                    actions.child(button(
                        "retry-peer",
                        "Retry…",
                        p,
                        Button::Secondary,
                        cx,
                        move |view, _, cx| view.open_connection(pin, cx),
                    ))
                }),
            _ => actions.child(button(
                "stop-peer",
                if matches!(session, Connected { .. }) {
                    "Disconnect"
                } else {
                    "Cancel"
                },
                p,
                Button::Secondary,
                cx,
                move |view, _, cx| view.stop_peer(pin, cx),
            )),
        };
        div()
            .flex()
            .flex_col()
            .pb_3()
            .child(
                self.device_row(&device.name, known_platform(device), "Local network", p)
                    .child(actions),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(motion::link(p, phase, motion_enabled, link_id))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(status(label, color))
                            .child(detail(copy, p)),
                    )
                    .when(matches!(session, Connected { .. }), |row| {
                        row.child(
                            button(
                                "stats-toggle",
                                if self.show_statistics {
                                    "Hide stats"
                                } else {
                                    "Stats"
                                },
                                p,
                                Button::Quiet,
                                cx,
                                |view, _, cx| {
                                    view.show_statistics = !view.show_statistics;
                                    cx.notify();
                                },
                            )
                            .flex_shrink_0(),
                        )
                    }),
            )
            .when_some(
                if self.show_statistics {
                    match session {
                        Connected { stats, .. } => Some(stats),
                        _ => None,
                    }
                } else {
                    None
                },
                |row, stats| {
                    let copy = stats.unwrap_or_else(|| {
                        "Statistics are available from the receiver when samples arrive.".into()
                    });
                    row.child(motion::reveal(
                        div()
                            .mt_2()
                            .pt_2()
                            .border_t_1()
                            .border_color(p.border)
                            .when(self.preview.is_some(), |panel| {
                                panel.child(heading("Simulated statistics"))
                            })
                            .child(detail(copy, p)),
                        "peer-stats",
                        motion_enabled,
                        motion::EXPAND,
                    ))
                },
            )
    }
}

pub(super) fn device_id(prefix: &str, pin: Pin) -> gpui::SharedString {
    format!("{prefix}-{pin:02x?}").into()
}
