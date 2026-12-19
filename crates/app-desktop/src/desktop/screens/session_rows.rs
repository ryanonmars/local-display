use super::*;
use crate::desktop::receiver::PeerSession;
use std::time::Duration;

impl Desktop {
    pub(in crate::desktop) fn session_busy(&self, cx: &Context<Self>) -> bool {
        #[cfg(target_os = "macos")]
        if self.live.is_some() && display_platform_macos::updater::status().installing {
            return true;
        }
        if self.incoming.is_some() {
            return true;
        }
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

    pub(in crate::desktop) fn can_connect_peer(&self, pin: Pin, cx: &Context<Self>) -> bool {
        if !self.can_share_with(pin) {
            return false;
        }
        if self.preview.is_some() {
            return !self.session_busy(cx);
        }
        #[cfg(target_os = "macos")]
        if let Some(host) = self.hosting() {
            return self.incoming.is_none()
                && !display_platform_macos::updater::status().installing
                && !self
                    .receiver()
                    .is_some_and(|receiver| receiver.read(cx).busy())
                && host.read(cx).can_start_peer(pin);
        }
        false
    }

    pub(in crate::desktop) fn peer_session(
        &self,
        pin: Pin,
        cx: &Context<Self>,
    ) -> Option<PeerSession> {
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
                    statistics: None,
                    local_is_host: true,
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
        self.show_statistics.remove(&pin);
        self.show_stat_details.remove(&pin);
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
                        if view.page == Page::Arrangement {
                            view.prepare_preview_arrangement();
                        }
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
        if !self.can_connect_peer(pin, cx) {
            return;
        }
        self.dismiss_peer_error(pin, cx);
        self.modes
            .open(&self.available[&pin], pin, self.live.is_some());
        self.dialog = Some(Dialog::Connect(pin));
        cx.notify();
    }

    fn can_share_with(&self, pin: Pin) -> bool {
        (cfg!(target_os = "macos") || self.preview.is_some())
            && self.trusted.contains_key(&pin)
            && self
                .available
                .get(&pin)
                .is_some_and(|device| device.can_receive)
    }

    pub(super) fn display_card_art(
        &self,
        pin: Pin,
        device: &crate::desktop::PairedDevice,
        p: Palette,
        phase: motion::Phase,
        motion_enabled: bool,
        direction: Option<bool>,
    ) -> Div {
        let platform = known_platform(device).or_else(|| self.available.get(&pin).map(|a| a.os));
        let computer = match platform {
            Some(OperatingSystem::Mac) => motion::Computer::Laptop,
            Some(OperatingSystem::Windows) => motion::Computer::Monitor,
            _ => motion::Computer::Display,
        };
        let id = device_id("display-illustration", pin);
        let id = self.preview.as_ref().map_or_else(
            || id.clone(),
            |preview| gpui::SharedString::from(format!("{id}-{}", preview.playback)),
        );
        div()
            .flex()
            .flex_col()
            .items_center()
            .px_3()
            .pt_3()
            .pb_3()
            .bg(p.elevated)
            .child(motion::illustrated_link(
                p,
                phase,
                motion_enabled,
                id,
                computer,
                true,
            ))
            .child(
                div()
                    .w(px(motion::CARD_CENTER_DISTANCE + LABEL_WIDTH))
                    .max_w_full()
                    .flex()
                    .justify_between()
                    .child(computer_label(
                        self.config.device_name(),
                        match direction {
                            Some(true) => "Host · This computer",
                            Some(false) => "Display · This computer",
                            None => "This computer",
                        },
                        p,
                    ))
                    .child(computer_label(
                        &device.name,
                        match direction {
                            Some(true) => "Display",
                            Some(false) => "Host",
                            None => platform.map_or("Trusted device", OperatingSystem::label),
                        },
                        p,
                    )),
            )
    }

    pub(super) fn available_display_card(&self, pin: Pin, p: Palette, cx: &Context<Self>) -> Div {
        let Some(device) = self.trusted.get(&pin) else {
            return div();
        };
        display_card(p)
            .child(self.display_card_art(pin, device, p, motion::Phase::Idle, false, None))
            .child(
                card_footer(p, true)
                    .child(
                        div()
                            .flex_1()
                            .child(status("Available", p.muted))
                            .child(detail(
                                if self.can_share_with(pin) {
                                    "Use as a display · Local network"
                                } else {
                                    "Can share its desktop · Local network"
                                },
                                p,
                            )),
                    )
                    .when(self.can_connect_peer(pin, cx), |footer| {
                        footer.child(button(
                            device_id("connect", pin),
                            "Connect…",
                            p,
                            Button::Primary,
                            cx,
                            move |view, _, cx| view.open_connection(pin, cx),
                        ))
                    }),
            )
    }

    pub(super) fn active_display_card(
        &self,
        pin: Pin,
        session: PeerSession,
        p: Palette,
        motion_enabled: bool,
        compact: bool,
        cx: &Context<Self>,
    ) -> Div {
        use PeerSession::*;
        use motion::Phase;
        let Some(device) = self.trusted.get(&pin) else {
            return div();
        };
        let local_is_host = match &session {
            Connected { local_is_host, .. } => *local_is_host,
            _ => !self
                .receiver()
                .is_some_and(|receiver| receiver.read(cx).peer_session(pin).is_some()),
        };
        #[cfg(target_os = "macos")]
        let link = self
            .hosting()
            .and_then(|host| host.read(cx).connection_type(pin))
            .unwrap_or("Local network");
        #[cfg(not(target_os = "macos"))]
        let link = "Local network";
        let show_statistics = self.show_statistics.contains(&pin);
        let show_details = self.show_stat_details.contains(&pin);
        let (label, copy, color, phase) = match &session {
            #[cfg(target_os = "macos")]
            Waiting => (
                "Waiting for receiver",
                "The other computer will open a display window when it accepts.".into(),
                p.accent,
                Phase::Connecting,
            ),
            Connecting => (
                "Connecting",
                "Preparing the display.".into(),
                p.accent,
                Phase::Connecting,
            ),
            Connected {
                kind,
                mode,
                local_is_host,
                ..
            } => (
                "Connected",
                format!(
                    "{} · {} · {} × {} · {}\u{a0}Hz",
                    if *local_is_host {
                        "Hosting"
                    } else {
                        "Receiving"
                    },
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
        let actions = div().flex().items_center().gap_1().flex_shrink_0();
        let actions = match session {
            Disconnecting => actions,
            Failed(_) => actions
                .child(button(
                    device_id("dismiss-peer-error", pin),
                    "Dismiss",
                    p,
                    Button::Quiet,
                    cx,
                    move |view, _, cx| view.dismiss_peer_error(pin, cx),
                ))
                .when(self.can_connect_peer(pin, cx), |actions| {
                    actions.child(button(
                        device_id("retry-peer", pin),
                        "Retry…",
                        p,
                        Button::Secondary,
                        cx,
                        move |view, _, cx| view.open_connection(pin, cx),
                    ))
                }),
            _ => actions.child(button(
                device_id("stop-peer", pin),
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
        #[cfg(target_os = "macos")]
        let input = if local_is_host && matches!(session, Connected { .. } | Interrupted) {
            self.remote_input_row(pin, p, cx)
                .map(|row| row.mx_3().py_2().border_t_1().border_color(p.border))
        } else {
            None
        };
        #[cfg(not(target_os = "macos"))]
        let input: Option<Div> = None;
        #[cfg(target_os = "macos")]
        let settings = self
            .hosting()
            .and_then(|host| host.read(cx).displayed(pin))
            .map(|_| {
                button(
                    device_id("display-settings", pin),
                    "Display Settings…",
                    p,
                    Button::Quiet,
                    cx,
                    move |view, _, cx| view.open_display_settings(pin, cx),
                )
                .min_h(px(27.))
            });
        #[cfg(not(target_os = "macos"))]
        let settings: Option<Div> = None;
        display_card(p)
            .when(!compact, |card| {
                card.child(self.display_card_art(
                    pin,
                    device,
                    p,
                    phase,
                    motion_enabled,
                    Some(local_is_host),
                ))
            })
            .child(
                card_footer(p, !compact)
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .when(compact, |info| {
                                info.child(heading(device.name.clone()).truncate())
                            })
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(status(label, color))
                                    .when(matches!(session, Connected { .. }), |row| {
                                        row.child(detail(link, p).truncate())
                                    }),
                            )
                            .child(detail(copy, p))
                            .when(
                                local_is_host && matches!(session, Connected { .. }),
                                |summary| {
                                    summary.child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .items_center()
                                            .gap_2()
                                            .children(settings)
                                            .child(on_activate(
                                                control(
                                                    device_id("arrange-connected-displays", pin),
                                                    p,
                                                    Button::Quiet,
                                                )
                                                .min_h(px(27.))
                                                .px_0()
                                                .mt_1()
                                                .child(icon("arrangement", p.accent, 15.))
                                                .child("Arrange Displays"),
                                                cx,
                                                |view, window, cx| {
                                                    view.navigate(Page::Arrangement, window, cx)
                                                },
                                            )),
                                    )
                                },
                            ),
                    )
                    .when(matches!(session, Connected { .. }), |row| {
                        row.child(
                            button(
                                device_id("stats-toggle", pin),
                                if show_statistics {
                                    "Hide stats"
                                } else {
                                    "Stats"
                                },
                                p,
                                Button::Quiet,
                                cx,
                                move |view, _, cx| {
                                    if !view.show_statistics.remove(&pin) {
                                        view.show_statistics.insert(pin);
                                    }
                                    cx.notify();
                                },
                            )
                            .flex_shrink_0(),
                        )
                    })
                    .child(actions),
            )
            .children(input)
            .when_some(
                match session {
                    Connected { statistics, .. } if show_statistics => Some(statistics),
                    _ => None,
                },
                |row, statistics| {
                    let statistics = statistics.as_deref().copied().unwrap_or_default();
                    let summary = if self.preview.is_some() {
                        "59 FPS DXGI present · 9.2 Mbps · 5 ms RTT · Simulated".into()
                    } else {
                        statistics
                            .summary()
                            .unwrap_or_else(|| "Waiting for session measurements…".into())
                    };
                    let panel = div()
                        .mx_3()
                        .py_2()
                        .border_t_1()
                        .border_color(p.border)
                        .child(heading(summary))
                        .when(
                            statistics.host.is_some() || statistics.receiver.is_some(),
                            |panel| {
                                panel
                                    .child(
                                        div()
                                            .flex()
                                            .gap_2()
                                            .child(button(
                                                device_id("show-session-details", pin),
                                                if show_details {
                                                    "Hide details"
                                                } else {
                                                    "Details"
                                                },
                                                p,
                                                Button::Quiet,
                                                cx,
                                                move |view, _, cx| {
                                                    if !view.show_stat_details.remove(&pin) {
                                                        view.show_stat_details.insert(pin);
                                                    }
                                                    cx.notify();
                                                },
                                            ))
                                            .child(button(
                                                device_id("copy-session-statistics", pin),
                                                "Copy report",
                                                p,
                                                Button::Quiet,
                                                cx,
                                                move |view, _, cx| view.copy_peer_report(pin, cx),
                                            )),
                                    )
                                    .when(show_details, |panel| {
                                        panel.children(
                                            crate::desktop::statistics::metric_groups(statistics)
                                                .into_iter()
                                                .map(|(name, rows)| {
                                                    div().mt_2().child(heading(name)).children(
                                                        rows.into_iter().map(|row| detail(row, p)),
                                                    )
                                                }),
                                        )
                                    })
                            },
                        );
                    row.child(motion::reveal(
                        panel,
                        device_id("peer-stats", pin),
                        motion_enabled,
                        motion::EXPAND,
                    ))
                },
            )
    }
}

const LABEL_WIDTH: f32 = motion::CARD_CENTER_DISTANCE - 16.;

fn computer_label(name: &str, platform: &str, p: Palette) -> Div {
    div()
        .w(px(LABEL_WIDTH))
        .min_w_0()
        .text_center()
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .w_full()
                .truncate()
                .child(name.to_owned()),
        )
        .child(detail(platform.to_owned(), p))
}

fn display_card(p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .overflow_hidden()
        .rounded(px(design::PANEL_RADIUS))
        .border_1()
        .border_color(p.border)
        .bg(p.surface)
}

fn card_footer(p: Palette, divider: bool) -> Div {
    div()
        .flex()
        .items_center()
        .min_h(px(48.))
        .gap_2()
        .px_3()
        .py_2()
        .when(divider, |footer| footer.border_t_1().border_color(p.border))
}

pub(super) fn device_id(prefix: &str, pin: Pin) -> gpui::SharedString {
    format!("{prefix}-{pin:02x?}").into()
}
