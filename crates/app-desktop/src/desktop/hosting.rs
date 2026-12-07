use super::{
    Palette,
    permission::{Access, Onboarding, Preferences},
};
use display_platform_macos::{
    permissions::{load_host_onboarding, open_screen_recording_settings, save_host_onboarding},
    stream::{capture_access_available, request_capture_access},
};
use display_protocol::SessionKind;
use gpui::{Context, Div, ElementId, Render, Window, div, prelude::*};
use tokio::sync::watch;

pub(super) struct Hosting {
    onboarding: Onboarding,
    host: Option<watch::Sender<bool>>,
    receiver: Option<(String, String)>,
    notice: Option<String>,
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
            receiver: None,
            notice: None,
        }
    }

    pub(super) fn set_receiver(&mut self, label: &str, name: &str, cx: &mut Context<Self>) {
        if self.host.is_none() {
            self.receiver = Some((label.to_owned(), name.to_owned()));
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
        if self.onboarding.prefs.pending.is_none() && self.host.is_none() {
            return;
        }
        let before = self.onboarding.prefs;
        let available = capture_access_available();
        self.onboarding.check(available);
        if self.onboarding.prefs != before {
            self.persist();
        }
        if !available && let Some(host) = &self.host {
            host.send_replace(true);
            self.notice = Some("Screen Recording was turned off. The session is stopping.".into());
        }
        cx.notify();
    }

    fn choose(&mut self, selection: SessionKind, cx: &mut Context<Self>) {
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
        let session = match &self.receiver {
            Some((label, _)) => crate::session::open_paired_host(label, kind),
            None => crate::session::open_local_host(cx, kind),
        };
        match session {
            Ok((completion, stop)) => {
                self.host = Some(stop);
                self.onboarding.prefs.pending = None;
                self.onboarding.prefs.pending_remote = false;
                self.notice = None;
                self.persist();
                cx.spawn(async move |view, cx| {
                    let result = completion.await;
                    let _ = view.update(cx, |view, cx| {
                        view.host = None;
                        match result {
                            Ok(Ok(())) => {
                                if view.notice.as_deref() == Some("Stopping the display session…")
                                {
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

fn button(
    id: impl Into<ElementId>,
    label: &'static str,
    palette: &Palette,
    primary: bool,
) -> gpui::Stateful<Div> {
    let (background, text) = if primary {
        (palette.accent, palette.button_text)
    } else {
        (palette.background, palette.text)
    };
    div()
        .id(id)
        .cursor_pointer()
        .rounded_md()
        .px_3()
        .py_2()
        .text_sm()
        .border_1()
        .border_color(if primary { background } else { palette.border })
        .bg(background)
        .text_color(text)
        .hover(|button| button.opacity(0.86))
        .child(label)
}

impl Render for Hosting {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::system(window.appearance());
        let mut section = div().flex().flex_col().gap_2().child(
            div()
                .text_lg()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child("Host a display"),
        );

        let row = div().flex().flex_wrap().gap_2().items_center().mt_1();
        let destination = self.receiver.as_ref().map_or_else(
            || "Test on this Mac or select a paired receiver below.".into(),
            |(_, name)| format!("Receiver: {name}"),
        );
        section = section.child(div().text_sm().text_color(palette.muted).child(destination));
        if self.host.is_some() {
            section = section
                .child(
                    div()
                        .text_sm()
                        .text_color(palette.muted)
                        .child("Display hosting is on."),
                )
                .child(row.child(
                    button("stop-host", "Stop session", &palette, false).on_click(cx.listener(
                        |view, _, _, cx| {
                            if let Some(host) = &view.host {
                                host.send_replace(true);
                                view.notice = Some("Stopping the display session…".into());
                                cx.notify();
                            }
                        },
                    )),
                ));
        } else if let Some(kind) = self.onboarding.prefs.pending {
            let action = match kind {
                SessionKind::Extend => "Start extended display",
                SessionKind::Mirror => "Start mirroring",
            };
            let cancel = button("cancel-host", "Cancel", &palette, false)
                .on_click(cx.listener(|view, _, _, cx| view.cancel(cx)));
            let (message, actions) = match self.onboarding.access() {
                Access::Explain => (
                    "Local Display needs Screen Recording to send the display you choose to the receiver. This session sends video only.",
                    row.child(
                        button(
                            "request-recording",
                            "Allow Screen Recording",
                            &palette,
                            true,
                        )
                        .on_click(cx.listener(|view, _, _, cx| view.request(cx))),
                    ),
                ),
                Access::Settings => (
                    "In Screen & System Audio Recording, turn on Local Display. If you already enabled it, quit and relaunch.",
                    row.child(
                        button(
                            "open-recording-settings",
                            "Open System Settings",
                            &palette,
                            true,
                        )
                        .on_click(cx.listener(|view, _, _, cx| view.settings(cx))),
                    )
                    .child(
                        button("relaunch-host", "Quit & Relaunch", &palette, false)
                            .on_click(cx.listener(|view, _, _, cx| view.relaunch(cx))),
                    ),
                ),
                Access::Relaunch => (
                    "Screen Recording is enabled. Quit and relaunch to use it. Your selected session will be here when you return.",
                    row.child(
                        button("relaunch-host", "Quit & Relaunch", &palette, true)
                            .on_click(cx.listener(|view, _, _, cx| view.relaunch(cx))),
                    ),
                ),
                Access::Ready
                    if self.onboarding.prefs.pending_remote && self.receiver.is_none() =>
                {
                    ("Select the paired receiver again to resume hosting.", row)
                }
                Access::Ready => (
                    "Screen Recording is ready.",
                    row.child(
                        button("resume-host", action, &palette, true)
                            .on_click(cx.listener(|view, _, _, cx| view.start(cx))),
                    ),
                ),
            };
            section = section
                .child(div().text_sm().text_color(palette.muted).child(message))
                .child(actions.child(cancel));
        } else {
            section =
                section.child(
                    row.child(button("extend-host", "Extend", &palette, true).on_click(
                        cx.listener(|view, _, _, cx| view.choose(SessionKind::Extend, cx)),
                    ))
                    .child(
                        button("mirror-host", "Mirror", &palette, false).on_click(
                            cx.listener(|view, _, _, cx| view.choose(SessionKind::Mirror, cx)),
                        ),
                    ),
                );
        }
        if self.host.is_none() && self.receiver.is_some() {
            section = section.child(
                button("local-test", "Use this Mac", &palette, false).on_click(cx.listener(
                    |view, _, _, cx| {
                        view.receiver = None;
                        view.onboarding.prefs.pending_remote = false;
                        view.persist();
                        cx.notify();
                    },
                )),
            );
        }
        section.when_some(self.notice.clone(), |section, notice| {
            section.child(div().text_sm().text_color(palette.text).child(notice))
        })
    }
}
