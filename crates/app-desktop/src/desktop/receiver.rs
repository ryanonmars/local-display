use super::{
    Palette,
    design::{self, Button},
};
#[cfg(windows)]
use crate::session::run_windows_receiver;
use crate::session::{ReceiverProgress, Request, parse_address};
use display_core::config::{DISPLAY_REFRESH_RATES, DISPLAY_RESOLUTIONS, supports_desktop_mode};
use display_protocol::{DisplayMode, SessionKind, SessionStatistics};
use gpui::{Context, Div, ElementId, FocusHandle, KeyDownEvent, Render, Window, div, prelude::*};
#[cfg(windows)]
use std::thread;
use std::{ffi::OsStr, net::SocketAddr, sync::Arc};
use tokio::sync::watch;

const MAX_ADDRESS_LENGTH: usize = 64;

fn next_preset<T: Copy + PartialEq>(current: T, choices: &[T]) -> T {
    choices
        .iter()
        .position(|&v| v == current)
        .and_then(|i| choices.get(i + 1))
        .or_else(|| choices.first())
        .copied()
        .unwrap_or(current)
}

#[derive(Clone, Debug)]
pub(super) enum PeerSession {
    #[cfg(target_os = "macos")]
    Waiting,
    Connecting,
    Connected {
        kind: SessionKind,
        mode: DisplayMode,
        statistics: Option<Arc<SessionStatistics>>,
        local_is_host: bool,
    },
    Interrupted,
    Disconnecting,
    Failed(String),
}

pub(super) struct ReceiverControl {
    address: String,
    routes: Vec<SocketAddr>,
    target: Option<String>,
    expected_pin: Option<[u8; 32]>,
    active_pin: Option<[u8; 32]>,
    manual: bool,
    focus: FocusHandle,
    labels: Vec<String>,
    label: Option<String>,
    mode: DisplayMode,
    stop: Option<watch::Sender<bool>>,
    notice: String,
    theme: display_core::config::Appearance,
    active_mode: Option<Request>,
    peer_state: Option<PeerSession>,
}

#[derive(Clone)]
enum Update {
    Progress(ReceiverProgress),
    Finished(Result<(), String>),
}

impl ReceiverControl {
    pub(super) fn new(mode: DisplayMode, cx: &mut Context<Self>) -> Self {
        let mut receiver = Self {
            address: String::new(),
            routes: Vec::new(),
            target: None,
            expected_pin: None,
            active_pin: None,
            manual: false,
            focus: cx.focus_handle(),
            labels: Vec::new(),
            label: None,
            mode,
            stop: None,
            notice: String::new(),
            theme: Default::default(),
            active_mode: None,
            peer_state: None,
        };
        receiver.reload_trust(cx);
        cx.on_app_quit(|view, _| {
            if let Some(stop) = &view.stop {
                stop.send_replace(true);
            }
            async {}
        })
        .detach();
        receiver
    }

    pub(super) fn set_target(
        &mut self,
        routes: Vec<SocketAddr>,
        pin: [u8; 32],
        label: &str,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        if self.stop.is_none()
            && let Some(address) = routes.first()
        {
            self.address = address.to_string();
            self.routes = routes;
            self.reload_trust(cx);
            self.label = Some(label.to_owned());
            self.target = Some(name.to_owned());
            self.expected_pin = Some(pin);
            self.notice.clear();
            self.peer_state = None;
            self.manual = false;
            cx.notify();
        }
    }

    pub(super) fn reload_trust(&mut self, cx: &mut Context<Self>) {
        match display_pairing::trusted_labels() {
            Ok(labels) => {
                if !self
                    .label
                    .as_ref()
                    .is_some_and(|label| labels.contains(label))
                {
                    self.label = labels.first().cloned();
                    self.target = None;
                    self.expected_pin = None;
                    self.routes.clear();
                }
                self.labels = labels;
            }
            Err(error) => self.notice = error.to_string(),
        }
        cx.notify();
    }

    fn edit(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let previous = self.address.clone();
        let key = &event.keystroke;
        if key.key == "backspace" {
            self.address.pop();
        } else if (key.modifiers.control || key.modifiers.platform) && key.key == "v" {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                let text = text.trim();
                if text.len() <= MAX_ADDRESS_LENGTH && text.chars().all(address_character) {
                    self.address = text.to_owned();
                }
            }
        } else if !key.modifiers.control && !key.modifiers.platform {
            let text = key.key_char.as_deref().unwrap_or(&key.key);
            if text.len() == 1
                && self.address.len() < MAX_ADDRESS_LENGTH
                && text.chars().all(address_character)
            {
                self.address.push_str(text);
            }
        }
        if self.address != previous {
            self.target = None;
            self.expected_pin = None;
            self.routes.clear();
        }
        cx.notify();
    }

    pub(super) fn connect(&mut self, kind: SessionKind, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if display_platform_macos::updater::status().installing {
            return;
        }
        if self.stop.is_some() {
            return;
        }
        let address = match parse_address(OsStr::new(&self.address)) {
            Ok(address) => address,
            Err(_) => {
                self.fail(
                    "Enter the host’s local IP address followed by its port.",
                    cx,
                );
                return;
            }
        };
        let Some(label) = self.label.clone() else {
            self.fail("Pair with the host before connecting.", cx);
            return;
        };
        let peer = match display_pairing::load_trusted_peer(&label) {
            Ok(peer)
                if self
                    .expected_pin
                    .is_none_or(|pin| pin == peer.fingerprint()) =>
            {
                peer
            }
            _ => {
                self.fail(
                    "This device’s trusted identity changed. Select it again.",
                    cx,
                );
                return;
            }
        };
        let pin = peer.fingerprint();
        let routes = if self.routes.is_empty() {
            vec![address]
        } else {
            self.routes.clone()
        };
        if !supports_desktop_mode(self.mode) {
            self.fail("Choose a supported resolution and refresh rate.", cx);
            return;
        }
        let request = Request {
            kind,
            mode: self.mode,
        };
        let (sender, mut updates) = watch::channel(Update::Progress(ReceiverProgress::Connecting));
        let stop = match begin(routes, peer, request, sender, cx) {
            Ok(stop) => stop,
            Err(error) => {
                self.fail(error.to_string(), cx);
                return;
            }
        };
        self.stop = Some(stop);
        self.active_pin = Some(pin);
        self.active_mode = Some(request);
        self.peer_state = Some(PeerSession::Connecting);
        self.notice = "Connecting…".into();
        cx.spawn(async move |view, cx| {
            loop {
                let update = match updates.changed().await {
                    Ok(()) => updates.borrow_and_update().clone(),
                    Err(_) => Update::Finished(Err("The receiver worker stopped.".into())),
                };
                let finished = matches!(update, Update::Finished(_));
                if view
                    .update(cx, |view, cx| {
                        match update {
                            Update::Progress(progress)
                                if matches!(progress, ReceiverProgress::Disconnecting)
                                    || view.stop.as_ref().is_some_and(|stop| !*stop.borrow()) =>
                            {
                                view.peer_state = Some(peer_progress(kind, progress.clone()));
                                view.notice = progress.to_string();
                            }
                            Update::Progress(_) => {}
                            Update::Finished(result) => {
                                view.stop = None;
                                view.active_pin = None;
                                view.active_mode = None;
                                view.peer_state =
                                    result.as_ref().err().cloned().map(PeerSession::Failed);
                                view.notice = result.err().unwrap_or_else(|| {
                                    if view.target.is_some() {
                                        String::new()
                                    } else {
                                        "Display session ended.".into()
                                    }
                                });
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                    || finished
                {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn fail(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.notice = message.into();
        self.peer_state = Some(PeerSession::Failed(self.notice.clone()));
        cx.notify();
    }
}

fn finished(result: crate::session::SessionResult) -> Update {
    Update::Finished(result.map_err(|error| error.to_string()))
}

fn peer_progress(kind: SessionKind, progress: ReceiverProgress) -> PeerSession {
    match progress {
        ReceiverProgress::Connecting | ReceiverProgress::WaitingForFrame => PeerSession::Connecting,
        ReceiverProgress::Connected(mode) => PeerSession::Connected {
            kind,
            mode,
            statistics: None,
            local_is_host: false,
        },
        ReceiverProgress::Reconnecting(_) => PeerSession::Interrupted,
        ReceiverProgress::Disconnecting => PeerSession::Disconnecting,
        // A measured sample still carries the mode if the watch channel
        // coalesced the earlier Connected event before the UI could read it.
        ReceiverProgress::Statistics {
            mode, statistics, ..
        } => PeerSession::Connected {
            kind,
            mode,
            statistics: Some(statistics),
            local_is_host: false,
        },
    }
}

#[cfg(windows)]
fn begin(
    routes: Vec<SocketAddr>,
    peer: display_transport::TrustedPeer,
    request: Request,
    sender: watch::Sender<Update>,
    _: &mut Context<ReceiverControl>,
) -> crate::session::SessionResult<watch::Sender<bool>> {
    let (stop, cancel) = watch::channel(false);
    let worker = thread::Builder::new()
        .name("local-display-windows-receiver".into())
        .spawn(move || {
            let result = run_windows_receiver(&routes, &peer, request, cancel, |message| {
                sender.send_replace(Update::Progress(message));
            });
            sender.send_replace(finished(result));
        });
    worker?;
    Ok(stop)
}

#[cfg(target_os = "macos")]
fn begin(
    routes: Vec<SocketAddr>,
    peer: display_transport::TrustedPeer,
    request: Request,
    sender: watch::Sender<Update>,
    cx: &mut Context<ReceiverControl>,
) -> crate::session::SessionResult<watch::Sender<bool>> {
    let status = sender.clone();
    let (completion, stop) =
        crate::session::open_paired_receiver(cx, routes, peer, request, move |message| {
            status.send_replace(Update::Progress(message));
        })?;
    cx.spawn(async move |_, _| {
        let result = completion
            .await
            .unwrap_or_else(|_| Err("The receiver worker stopped.".into()));
        sender.send_replace(finished(result));
    })
    .detach();
    Ok(stop)
}

fn address_character(character: char) -> bool {
    character.is_ascii_hexdigit() || ".:[]%".contains(character)
}

impl ReceiverControl {
    pub(super) fn busy(&self) -> bool {
        self.stop.is_some()
    }

    pub(super) fn show_session(&self) -> bool {
        self.busy() || !self.notice.is_empty()
    }

    pub(super) fn peer_session(&self, pin: [u8; 32]) -> Option<PeerSession> {
        if self.expected_pin != Some(pin) || self.target.is_none() {
            return None;
        }
        if self.stop.as_ref().is_some_and(|stop| *stop.borrow()) {
            return Some(PeerSession::Disconnecting);
        }
        self.peer_state.clone()
    }

    pub(super) fn stop_peer(&mut self, pin: [u8; 32], cx: &mut Context<Self>) {
        if self.active_pin == Some(pin) {
            self.stop(cx);
        }
    }

    pub(super) fn dismiss_peer_error(&mut self, pin: [u8; 32], cx: &mut Context<Self>) {
        if matches!(self.peer_session(pin), Some(PeerSession::Failed(_))) {
            self.peer_state = None;
            self.notice.clear();
            cx.notify();
        }
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(stop) = &self.stop {
            stop.send_replace(true);
            self.notice = "Disconnecting…".into();
            cx.notify();
        }
    }

    pub(super) fn set_mode(&mut self, mode: DisplayMode) {
        self.mode = mode;
    }

    pub(super) fn set_theme(
        &mut self,
        theme: display_core::config::Appearance,
        cx: &mut Context<Self>,
    ) {
        self.theme = theme;
        cx.notify();
    }

    pub(super) fn revoke_peer(&mut self, pin: [u8; 32], cx: &mut Context<Self>) {
        if self.active_pin == Some(pin)
            && let Some(stop) = &self.stop
        {
            stop.send_replace(true);
        }
        if self.expected_pin == Some(pin) {
            self.label = None;
            self.target = None;
            self.expected_pin = None;
            self.routes.clear();
            self.address.clear();
        }
        cx.notify();
    }

    pub(super) fn hide_manual(&mut self, cx: &mut Context<Self>) {
        self.manual = false;
        cx.notify();
    }
}

fn button(
    id: impl Into<ElementId>,
    label: impl Into<gpui::SharedString>,
    palette: &Palette,
) -> gpui::Stateful<Div> {
    design::control(id, *palette, Button::Secondary).child(label.into())
}

impl Render for ReceiverControl {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::new(self.theme, window.appearance());
        let heading = div()
            .text_lg()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child(
                self.target
                    .as_deref()
                    .unwrap_or("Receive a display")
                    .to_owned(),
            );
        let mut panel = design::panel(palette).child(heading);
        if self.stop.is_some() {
            if let Some(request) = self.active_mode {
                let label = if request.kind == SessionKind::Extend {
                    "Extended display"
                } else {
                    "Mirrored display"
                };
                panel = panel.child(design::detail(
                    format!(
                        "{label} · {} × {} · {} Hz · Local network",
                        request.mode.width,
                        request.mode.height,
                        request.mode.refresh_millihertz / 1000
                    ),
                    palette,
                ));
            }
            panel = panel.child(
                button("disconnect", "Disconnect", &palette)
                    .on_click(cx.listener(|view, _, _, cx| view.stop(cx))),
            );
        } else if self.manual || self.notice.is_empty() {
            let focused = self.focus.is_focused(window);
            let (width, height) = (self.mode.width, self.mode.height);
            let hz = f64::from(self.mode.refresh_millihertz) / 1000.0;
            let trust_buttons = self.labels.iter().enumerate().fold(
                div().flex().flex_wrap().gap_2(),
                |row, (index, label)| {
                    let selected = self.label.as_ref() == Some(label);
                    let label = label.clone();
                    row.child(
                        button(("trust", index), label.clone(), &palette)
                            .when(selected, |button| button.border_color(palette.accent))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.label = Some(label.clone());
                                view.target = None;
                                view.expected_pin = None;
                                view.routes.clear();
                                cx.notify();
                            })),
                    )
                },
            );
            panel = panel
                .child(div().text_sm().child(self.target.as_ref().map_or_else(
                    || "Choose a paired Mac in Displays, or connect by address.".into(),
                    |name| format!("Selected host: {name}"),
                )))
                .child(
                    div().child(
                        button(
                            "manual-address",
                            if self.manual {
                                "Hide manual connection"
                            } else {
                                "Manual connection"
                            },
                            &palette,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.manual = !view.manual;
                            cx.notify();
                        })),
                    ),
                )
                .when(self.manual, |panel| {
                    panel
                        .child(div().text_sm().child("Host address"))
                        .child(
                            div()
                                .id("host-address")
                                .track_focus(&self.focus)
                                .tab_index(0)
                                .rounded_md()
                                .border_1()
                                .border_color(if focused {
                                    palette.accent
                                } else {
                                    palette.border
                                })
                                .px_3()
                                .py_2()
                                .cursor_text()
                                .on_click(cx.listener(|view, _, window, cx| {
                                    window.focus(&view.focus);
                                    cx.notify();
                                }))
                                .on_key_down(cx.listener(Self::edit))
                                .when_else(
                                    self.address.is_empty(),
                                    |field| {
                                        field.text_color(palette.muted).child("IP address:port")
                                    },
                                    |field| field.child(self.address.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().text_sm().child("Paired host"))
                                .child(
                                    button("refresh-trust", "Refresh", &palette).on_click(
                                        cx.listener(|view, _, _, cx| view.reload_trust(cx)),
                                    ),
                                ),
                        )
                        .child(if self.labels.is_empty() {
                            div()
                                .text_sm()
                                .text_color(palette.muted)
                                .child("Pair with a nearby Mac to receive a display.")
                        } else {
                            trust_buttons
                        })
                })
                .when(self.target.is_some() || self.manual, |panel| {
                    panel
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    button("resolution", format!("{width} × {height}"), &palette)
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            let current = (view.mode.width, view.mode.height);
                                            (view.mode.width, view.mode.height) =
                                                next_preset(current, &DISPLAY_RESOLUTIONS);
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    button("refresh-rate", format!("{hz} Hz"), &palette).on_click(
                                        cx.listener(|view, _, _, cx| {
                                            view.mode.refresh_millihertz = next_preset(
                                                view.mode.refresh_millihertz,
                                                &DISPLAY_REFRESH_RATES,
                                            );
                                            cx.notify();
                                        }),
                                    ),
                                ),
                        )
                        .child(div().flex().flex_wrap().gap_2().when(
                            !self.labels.is_empty(),
                            |row| {
                                row.child(button("receive-extend", "Extend", &palette).on_click(
                                    cx.listener(|view, _, _, cx| {
                                        view.connect(SessionKind::Extend, cx)
                                    }),
                                ))
                                .child(
                                    button("receive-mirror", "Mirror", &palette).on_click(
                                        cx.listener(|view, _, _, cx| {
                                            view.connect(SessionKind::Mirror, cx)
                                        }),
                                    ),
                                )
                            },
                        ))
                });
        }
        if self.stop.is_none() && !self.notice.is_empty() && !self.manual {
            panel = panel.child(
                design::button(
                    "dismiss-receive",
                    "Dismiss",
                    palette,
                    Button::Quiet,
                    cx,
                    |view, _, cx| {
                        view.peer_state = None;
                        view.notice.clear();
                        cx.notify();
                    },
                )
                .mr_auto(),
            );
        }
        panel.when(!self.notice.is_empty(), |panel| {
            panel.child(
                div()
                    .text_sm()
                    .text_color(palette.muted)
                    .child(self.notice.clone()),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_receiver_cycles_exact_presets_including_fractional_rates() {
        let rates = [30_000, 50_000, 59_940];
        for (from, to) in [(30_000, 50_000), (50_000, 59_940), (59_940, 30_000)] {
            assert_eq!(next_preset(from, &rates), to);
        }
        assert_eq!(next_preset((3840, 2160), &DISPLAY_RESOLUTIONS), (1280, 720));
        assert_eq!(next_preset(59_940, &[]), 59_940);
    }

    #[test]
    fn progress_preserves_the_negotiated_mode_even_when_events_are_coalesced() {
        let kind = SessionKind::Mirror;
        let mode = DisplayMode {
            width: 1280,
            height: 720,
            refresh_millihertz: 60_000,
        };
        let statistics = SessionStatistics {
            host: Some(display_protocol::HostStatistics {
                transmitted_millifps: 59_000,
                ..Default::default()
            }),
            receiver: None,
        };
        let report = ReceiverProgress::Statistics {
            mode,
            statistics: Arc::new(statistics),
            arrival: None,
        };
        assert!(
            matches!(peer_progress(kind, report), PeerSession::Connected {
            kind: actual_kind, mode: actual_mode, statistics: Some(actual_statistics), local_is_host: false
        } if actual_kind == kind && actual_mode == mode && *actual_statistics == statistics)
        );
        assert!(matches!(
            peer_progress(kind, ReceiverProgress::Reconnecting(1)),
            PeerSession::Interrupted
        ));
        assert!(matches!(
            peer_progress(kind, ReceiverProgress::WaitingForFrame),
            PeerSession::Connecting
        ));
        assert!(matches!(
            peer_progress(kind, ReceiverProgress::Connected(mode)),
            PeerSession::Connected {
                statistics: None,
                local_is_host: false,
                ..
            }
        ));
    }
}
