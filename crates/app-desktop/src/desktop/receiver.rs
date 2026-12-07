use super::Palette;
use crate::session::{Request, parse_address, run_windows_receiver};
use display_protocol::{DisplayMode, SessionKind};
use gpui::{Context, Div, ElementId, FocusHandle, KeyDownEvent, Render, Window, div, prelude::*};
use std::{ffi::OsStr, net::SocketAddr, thread};
use tokio::sync::watch;

const MAX_ADDRESS_LENGTH: usize = 64;
const MODES: [(u16, u16); 4] = [(1280, 720), (1920, 1080), (2560, 1440), (3840, 2160)];

pub(super) struct ReceiverControl {
    address: String,
    routes: Vec<SocketAddr>,
    target: Option<String>,
    manual: bool,
    focus: FocusHandle,
    labels: Vec<String>,
    label: Option<String>,
    mode: usize,
    fps: u32,
    stop: Option<watch::Sender<bool>>,
    notice: String,
}

#[derive(Clone)]
enum Update {
    Progress(String),
    Finished(String),
}

impl ReceiverControl {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        let mut receiver = Self {
            address: String::new(),
            routes: Vec::new(),
            target: None,
            manual: false,
            focus: cx.focus_handle(),
            labels: Vec::new(),
            label: None,
            mode: 0,
            fps: 60,
            stop: None,
            notice: String::new(),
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
                    self.routes.clear();
                }
                self.labels = labels;
                self.notice.clear();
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
        } else if key.modifiers.control && key.key == "v" {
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
            self.routes.clear();
        }
        cx.notify();
    }

    fn connect(&mut self, kind: SessionKind, cx: &mut Context<Self>) {
        if self.stop.is_some() {
            return;
        }
        let address = match parse_address(OsStr::new(&self.address)) {
            Ok(address) => address,
            Err(_) => {
                self.notice = "Enter a local IP and port, such as 192.168.1.20:45820.".into();
                cx.notify();
                return;
            }
        };
        let Some(label) = self.label.clone() else {
            self.notice = "Pair with the host before connecting.".into();
            cx.notify();
            return;
        };
        let routes = if self.routes.is_empty() {
            vec![address]
        } else {
            self.routes.clone()
        };
        let (width, height) = MODES[self.mode];
        let request = Request {
            kind,
            mode: DisplayMode {
                width,
                height,
                refresh_millihertz: self.fps * 1000,
            },
        };
        let (stop, cancel) = watch::channel(false);
        let (sender, mut updates) = watch::channel(Update::Progress("Connecting…".into()));
        let worker = thread::Builder::new()
            .name("local-display-windows-receiver".into())
            .spawn(move || {
                let result = run_windows_receiver(&routes, &label, request, cancel, |message| {
                    sender.send_replace(Update::Progress(message));
                });
                let message = match result {
                    Ok(()) => "Display session ended.".into(),
                    Err(error) => error.to_string(),
                };
                sender.send_replace(Update::Finished(message));
            });
        if let Err(error) = worker {
            self.notice = error.to_string();
            cx.notify();
            return;
        }
        self.stop = Some(stop);
        self.notice = "Connecting…".into();
        cx.spawn(async move |view, cx| {
            loop {
                let update = match updates.changed().await {
                    Ok(()) => updates.borrow_and_update().clone(),
                    Err(_) => Update::Finished("The receiver worker stopped.".into()),
                };
                let finished = matches!(update, Update::Finished(_));
                if view
                    .update(cx, |view, cx| {
                        match update {
                            Update::Progress(message)
                                if view.stop.as_ref().is_some_and(|stop| !*stop.borrow()) =>
                            {
                                view.notice = message;
                            }
                            Update::Progress(_) => {}
                            Update::Finished(message) => {
                                view.stop = None;
                                view.notice = message;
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
}

fn address_character(character: char) -> bool {
    character.is_ascii_hexdigit() || ".:[]%".contains(character)
}

fn button(
    id: impl Into<ElementId>,
    label: impl Into<gpui::SharedString>,
    palette: &Palette,
) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .cursor_pointer()
        .rounded_md()
        .px_3()
        .py_2()
        .text_sm()
        .border_1()
        .border_color(palette.border)
        .hover(|button| button.bg(palette.border))
        .child(label.into())
}

impl Render for ReceiverControl {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::system(window.appearance());
        let heading = div()
            .text_lg()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child("Receive a display");
        let mut panel = div().flex().flex_col().gap_2().child(heading);
        if self.stop.is_some() {
            panel = panel.child(button("disconnect", "Disconnect", &palette).on_click(
                cx.listener(|view, _, _, cx| {
                    if let Some(stop) = &view.stop {
                        stop.send_replace(true);
                        view.notice = "Disconnecting…".into();
                        cx.notify();
                    }
                }),
            ));
        } else {
            let focused = self.focus.is_focused(window);
            let (width, height) = MODES[self.mode];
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
                                view.routes.clear();
                                cx.notify();
                            })),
                    )
                },
            );
            panel = panel
                .child(div().text_sm().child(self.target.as_ref().map_or_else(
                    || "Select a paired Mac above.".into(),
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
                                        field.text_color(palette.muted).child("192.168.1.20:45820")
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
                                            view.mode = (view.mode + 1) % MODES.len();
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    button("refresh-rate", format!("{} Hz", self.fps), &palette)
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.fps = 90 - view.fps;
                                            cx.notify();
                                        })),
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
