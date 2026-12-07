mod pair_view;
mod preview;
mod settings;

use super::{
    Desktop, Dialog, Dismiss, NextControl, Page, Pin, PreviousControl,
    design::{
        self, Button, Palette, button, control, detail, device_icon, heading, icon, on_activate,
        panel, status, title,
    },
    design_preview, desktop_os, known_platform, pairing, relevant,
};
use display_core::config::{Appearance, DISPLAY_REFRESH_RATES, DISPLAY_RESOLUTIONS};
use display_discovery::OperatingSystem;
use display_protocol::{DisplayMode, SessionKind};
use gpui::{
    AnimationExt as _, AnyElement, Context, Div, FontWeight, KeyDownEvent, MouseButton, Window,
    div, prelude::*, px,
};

fn mode_label(kind: SessionKind) -> &'static str {
    match kind {
        SessionKind::Extend => "Extend",
        SessionKind::Mirror => "Mirror",
    }
}

fn refresh(mode: DisplayMode) -> String {
    format!("{} Hz", mode.refresh_millihertz / 1000)
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::new(self.config.appearance, window.appearance());
        let dialog = self.dialog.is_some();
        let workspace_id = match self.dialog {
            Some(Dialog::Add) => "pairing",
            Some(Dialog::Device(_)) => "device",
            Some(Dialog::Forget(_)) => "forget",
            Some(Dialog::Connect(_)) => "connection",
            Some(Dialog::DeviceName | Dialog::Nickname(_)) => "edit-name",
            None => match self.page {
                Page::Displays => "displays",
                Page::Devices => "my-devices",
                Page::Settings if self.advanced => "diagnostics",
                Page::Settings => "settings",
            },
        };
        let mut main = if dialog {
            self.render_dialog(p, cx)
        } else {
            match self.page {
                Page::Displays => self.displays(p, cx),
                Page::Devices => self.devices(p, cx),
                Page::Settings => self.settings(p, cx),
            }
        };
        if let Some((message, error)) = self.notice.clone() {
            main = main.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        design::notification(message, if error { p.error } else { p.success }, p)
                            .flex_1(),
                    )
                    .child(button(
                        "dismiss-notice",
                        "Dismiss",
                        p,
                        Button::Quiet,
                        cx,
                        |view, _, cx| {
                            view.notice = None;
                            cx.notify();
                        },
                    )),
            );
        }
        let main = if dialog {
            main.with_animation(
                "dialog-enter",
                gpui::Animation::new(design::REVEAL_TIME),
                |layer, fraction| layer.opacity(0.88 + 0.12 * fraction),
            )
            .into_any_element()
        } else {
            main.into_any_element()
        };
        let content = div()
            .id(workspace_id)
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .child(
                div()
                    .max_w(px(824.))
                    .mx_auto()
                    .w_full()
                    .min_h_full()
                    .px(px(22.))
                    .pt(px(if cfg!(target_os = "macos") { 14. } else { 20. }))
                    .pb(px(18.))
                    .child(main),
            );
        div()
            .id("local-display")
            .track_focus(&self.focus)
            .bg(p.background)
            .text_color(p.text)
            .text_size(px(13.))
            .line_height(px(18.))
            .size_full()
            .flex()
            .flex_col()
            .on_action(
                cx.listener(|_: &mut Desktop, _: &NextControl, window, _| window.focus_next()),
            )
            .on_action(
                cx.listener(|_: &mut Desktop, _: &PreviousControl, window, _| window.focus_prev()),
            )
            .on_action(cx.listener(|view, _: &super::PreviewResize, window, cx| {
                if let Some(preview) = &view.preview {
                    let compact = window.viewport_size().width
                        > px((design::WINDOW_WIDTH + design::MIN_WINDOW_WIDTH) / 2.);
                    let (width, height) = if compact {
                        (design::MIN_WINDOW_WIDTH, design::MIN_WINDOW_HEIGHT)
                    } else {
                        (design::WINDOW_WIDTH, design::WINDOW_HEIGHT)
                    };
                    let toolbar = if preview.toolbar_hidden {
                        0.
                    } else {
                        design::PREVIEW_BAR_HEIGHT
                    };
                    window.resize(gpui::size(px(width), px(height + toolbar)));
                    cx.notify();
                }
            }))
            .on_action(
                cx.listener(|view, _: &super::PreviewToggleToolbar, window, cx| {
                    if let Some(preview) = &mut view.preview {
                        preview.toolbar_hidden = !preview.toolbar_hidden;
                        preview.menu = false;
                        let delta = px(design::PREVIEW_BAR_HEIGHT);
                        let viewport = window.viewport_size();
                        let height = if preview.toolbar_hidden {
                            (viewport.height - delta).max(px(design::MIN_WINDOW_HEIGHT))
                        } else {
                            viewport.height + delta
                        };
                        window.resize(gpui::size(viewport.width, height));
                        cx.notify();
                    }
                }),
            )
            .on_action(cx.listener(|view, _: &Dismiss, window, cx| {
                if let Some(preview) = &mut view.preview
                    && preview.menu
                {
                    preview.menu = false;
                    window.focus(&view.focus);
                    cx.notify();
                } else if view.dialog.is_none() && view.page == Page::Settings && view.advanced {
                    view.advanced = false;
                    window.focus(&view.focus);
                    cx.notify();
                } else {
                    view.close_dialog(window, cx);
                }
            }))
            .when(cfg!(target_os = "macos"), |root| {
                root.child(
                    div()
                        .id("title-drag")
                        .h(px(30.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .w(px(design::SIDEBAR_WIDTH))
                                .h_full()
                                .flex_shrink_0()
                                .bg(p.sidebar)
                                .border_r_1()
                                .border_color(p.border),
                        )
                        .when(
                            self.preview
                                .as_ref()
                                .is_some_and(|preview| preview.toolbar_hidden),
                            |bar| {
                                bar.child(
                                    detail("Design preview", p)
                                        .ml_auto()
                                        .mr_3()
                                        .text_size(px(11.)),
                                )
                            },
                        )
                        .on_mouse_down(MouseButton::Left, |event, window, _| {
                            if event.click_count == 2 {
                                window.zoom_window();
                            } else {
                                window.start_window_move();
                            }
                        }),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.sidebar(p, cx))
                    .child(content),
            )
            .when_some(
                self.preview
                    .as_ref()
                    .filter(|preview| !preview.toolbar_hidden),
                |root, preview| root.child(self.preview_controls(p, preview, cx)),
            )
    }
}

impl Desktop {
    fn sidebar(&self, p: Palette, cx: &Context<Self>) -> Div {
        let navigation = [
            ("displays-nav", Page::Displays, "display", "Displays"),
            ("devices-nav", Page::Devices, "devices", "My Devices"),
            ("settings-nav", Page::Settings, "settings", "Settings"),
        ];
        let ready = self.preview.is_some()
            || self
                .live
                .as_ref()
                .is_some_and(|live| live.presence.is_some());
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .w(px(design::SIDEBAR_WIDTH))
            .h_full()
            .px(px(10.))
            .pt(px(7.))
            .pb(px(12.))
            .bg(p.sidebar)
            .border_r_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px_2()
                    .mb(px(16.))
                    .child(
                        div()
                            .size(px(25.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.))
                            .bg(p.tint)
                            .child(icon("mark", p.accent, 17.)),
                    )
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(13.))
                            .child("Local Display"),
                    ),
            )
            .children(navigation.into_iter().map(|(id, page, glyph, label)| {
                let selected = self.page == page;
                let el = control(
                    id,
                    p,
                    if selected {
                        Button::Selected
                    } else {
                        Button::Quiet
                    },
                )
                .justify_start()
                .min_h(px(33.))
                .px_2()
                .mb(px(2.))
                .child(icon(glyph, if selected { p.accent } else { p.muted }, 15.))
                .child(label);
                on_activate(el, cx, move |view, window, cx| {
                    view.close_dialog(window, cx);
                    view.page = page;
                    view.advanced = false;
                    #[cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]
                    if page != Page::Settings
                        && let Some(receiver) = view.receiver()
                    {
                        receiver.update(cx, |control, cx| control.hide_manual(cx));
                    }
                    view.notice = None;
                    cx.notify();
                })
            }))
            .child(div().flex_1())
            .child(div().px_2().child(status(
                if ready {
                    "Local discovery"
                } else {
                    "Discovery unavailable"
                },
                if ready { p.success } else { p.muted },
            )))
    }

    fn add_button(&self, p: Palette, cx: &Context<Self>, id: &'static str) -> gpui::Stateful<Div> {
        on_activate(
            control(id, p, Button::Secondary)
                .child(icon("plus", p.accent, 15.))
                .child("Add Device"),
            cx,
            |view, _, cx| view.add_device(cx),
        )
    }

    fn screen_title(
        &self,
        p: Palette,
        cx: &Context<Self>,
        name: &'static str,
        copy: &'static str,
        add: bool,
    ) -> Div {
        div()
            .flex()
            .justify_between()
            .gap_3()
            .items_center()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .gap(px(2.))
                    .child(title(name))
                    .child(detail(copy, p)),
            )
            .when(add, |row| {
                row.child(self.add_button(p, cx, "add-device").flex_shrink_0())
            })
    }

    fn displays(&self, p: Palette, cx: &Context<Self>) -> Div {
        let mut body = div().flex().flex_col().gap_4().child(self.screen_title(
            p,
            cx,
            "Displays",
            "Extend or mirror to a trusted device.",
            true,
        ));
        #[cfg(target_os = "macos")]
        if let Some(stats) = self.preview.as_ref().and_then(|preview| preview.overlay) {
            return body.child(crate::session::receiver_overlay_preview(stats));
        }
        body = body.child(self.this_computer(p));
        if let Some(session) = self.preview.as_ref().and_then(|preview| preview.session) {
            body = body.child(self.preview_session(session, p, cx));
        }
        #[cfg(target_os = "macos")]
        if let Some(hosting) = self.hosting().filter(|host| host.read(cx).show_session()) {
            body = body.child(hosting);
        }
        #[cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]
        if let Some(receiver) = self.receiver().filter(|view| view.read(cx).show_session()) {
            body = body.child(receiver);
        }
        let online = self
            .trusted
            .iter()
            .filter(|(pin, _)| self.available.get(*pin).is_some_and(relevant))
            .collect::<Vec<_>>();
        let section = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading("Available displays"));
        let section = if online.is_empty() {
            section.child(design::empty(
                "devices",
                "No displays available",
                "Your trusted devices will appear here when they’re ready.",
                p,
            ))
        } else {
            section.child(div().children(online.into_iter().map(|(pin, device)| {
                let pin = *pin;
                self.device_row(
                    &device.name,
                    known_platform(device).or_else(|| self.available.get(&pin).map(|a| a.os)),
                    "Local network",
                    p,
                )
                .border_t_1()
                .border_color(p.border)
                .child(button(
                    gpui::SharedString::from(format!("connect-{}", device.label)),
                    "Connect…",
                    p,
                    Button::Secondary,
                    cx,
                    move |view, _, cx| {
                        view.kind = view.config.default_kind;
                        view.mode = view.config.default_mode;
                        view.receive_session = cfg!(windows)
                            || view
                                .available
                                .get(&pin)
                                .is_some_and(|device| !device.can_receive && device.can_host);
                        view.dialog = Some(Dialog::Connect(pin));
                        cx.notify();
                    },
                ))
            })))
        };
        body.child(section)
    }

    fn this_computer(&self, p: Palette) -> Div {
        let glyph = if desktop_os() == OperatingSystem::Mac {
            "laptop"
        } else {
            "display"
        };
        div()
            .min_h(px(58.))
            .flex()
            .items_center()
            .gap_3()
            .py_2()
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .w(px(48.))
                    .h(px(36.))
                    .flex_shrink_0()
                    .rounded(px(design::RADIUS))
                    .bg(p.tint)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon(glyph, p.accent, 26.)),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(15.))
                            .line_height(px(19.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate()
                            .child(self.config.device_name().to_owned()),
                    )
                    .child(detail(
                        format!("This computer · {}", desktop_os().label()),
                        p,
                    )),
            )
    }

    fn device_row(
        &self,
        name: &str,
        os: Option<OperatingSystem>,
        description: &str,
        p: Palette,
    ) -> Div {
        let copy = os
            .map(|os| format!("{} · {description}", os.label()))
            .unwrap_or_else(|| description.to_owned());
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .py(px(7.))
            .min_h(px(48.))
            .child(device_icon(os, p))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(heading(name.to_owned()).truncate())
                    .child(detail(copy, p).truncate()),
            )
    }

    fn devices(&self, p: Palette, cx: &Context<Self>) -> Div {
        let list = if self.trusted.is_empty() {
            design::empty(
                "lock",
                "No trusted devices",
                "Pair a computer once to use it again without a code.",
                p,
            )
        } else {
            div()
                .w_full()
                .children(self.trusted.iter().map(|(pin, device)| {
                    let pin = *pin;
                    let online = self.available.contains_key(&pin);
                    self.device_row(&device.name, known_platform(device), "Trusted device", p)
                        .border_t_1()
                        .border_color(p.border)
                        .child(status(
                            if online { "Online" } else { "Offline" },
                            if online { p.success } else { p.muted },
                        ))
                        .child(on_activate(
                            design::tooltip(
                                control(
                                    gpui::SharedString::from(format!(
                                        "device-details-{}",
                                        device.label
                                    )),
                                    p,
                                    Button::Quiet,
                                )
                                .px(px(7.))
                                .child(icon("more", p.muted, 16.)),
                                "Manage device",
                                p,
                            ),
                            cx,
                            move |view, _, cx| {
                                view.dialog = Some(Dialog::Device(pin));
                                cx.notify();
                            },
                        ))
                }))
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(self.screen_title(
                p,
                cx,
                "My Devices",
                "Manage the computers trusted by this installation.",
                true,
            ))
            .child(list)
    }

    fn render_dialog(&self, p: Palette, cx: &Context<Self>) -> Div {
        let content = match self.dialog {
            Some(Dialog::Connect(pin)) => {
                return div()
                    .w_full()
                    .max_w(px(450.))
                    .mx_auto()
                    .pt(px(10.))
                    .child(self.connection_dialog(pin, p, cx));
            }
            Some(Dialog::Add) => self.pair_dialog(p, cx).into_any_element(),
            Some(Dialog::Device(pin) | Dialog::Forget(pin)) => {
                self.device_dialog(pin, p, cx).into_any_element()
            }
            Some(Dialog::DeviceName | Dialog::Nickname(_)) => {
                self.edit_dialog(p, cx).into_any_element()
            }
            None => div().into_any_element(),
        };
        div()
            .w_full()
            .max_w(px(564.))
            .mx_auto()
            .flex()
            .flex_col()
            .gap_3()
            .child(on_activate(
                control("back-from-dialog", p, Button::Quiet)
                    .mr_auto()
                    .px_2()
                    .child(icon("back", p.muted, 14.))
                    .child("Back"),
                cx,
                |view, window, cx| {
                    match view.dialog {
                        Some(Dialog::Forget(pin) | Dialog::Nickname(pin)) => {
                            view.dialog = Some(Dialog::Device(pin))
                        }
                        _ => view.close_dialog(window, cx),
                    }
                    view.notice = None;
                    cx.notify();
                },
            ))
            .child(content)
    }

    fn device_dialog(&self, pin: Pin, p: Palette, cx: &Context<Self>) -> Div {
        let Some(device) = self.trusted.get(&pin) else {
            return panel(p).child(heading("This device is no longer trusted"));
        };
        if self.dialog == Some(Dialog::Forget(pin)) {
            return panel(p).child(title(format!("Forget {}?", device.name)))
                .child(detail("This installation will remove its trust for this device. You’ll need to pair again to connect.", p))
                .child(div().flex().justify_end().gap_2()
                    .child(button("cancel-forget", "Cancel", p, Button::Quiet, cx, move |view, _, cx| { view.dialog = Some(Dialog::Device(pin)); cx.notify(); }))
                    .child(button("forget-confirm", "Forget device", p, Button::Danger, cx, move |view, window, cx| view.forget(pin, window, cx))));
        }
        let name = device.name.clone();
        let online = self.available.contains_key(&pin);
        panel(p)
            .child(
                self.device_row(&device.name, known_platform(device), "Trusted device", p)
                    .px_0()
                    .child(status(
                        if online { "Online" } else { "Offline" },
                        if online { p.success } else { p.muted },
                    )),
            )
            .child(detail(
                "Local Display verifies this device’s saved identity before connecting.",
                p,
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(button(
                        "rename-peer",
                        "Rename",
                        p,
                        Button::Secondary,
                        cx,
                        move |view, window, cx| {
                            view.start_edit(Dialog::Nickname(pin), name.clone(), window, cx);
                        },
                    ))
                    .child(
                        button(
                            "forget-peer",
                            "Forget device…",
                            p,
                            Button::Quiet,
                            cx,
                            move |view, _, cx| {
                                view.dialog = Some(Dialog::Forget(pin));
                                cx.notify();
                            },
                        )
                        .text_color(p.error),
                    ),
            )
    }

    fn connection_dialog(&self, pin: Pin, p: Palette, cx: &Context<Self>) -> Div {
        let Some(device) = self.trusted.get(&pin) else {
            return panel(p).child(heading("This device is no longer trusted"));
        };
        let ready = self.available.get(&pin).is_some_and(relevant);
        #[cfg(target_os = "macos")]
        let ready = ready && !self.hosting().is_some_and(|host| host.read(cx).busy());
        #[cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]
        let ready = ready && !self.receiver().is_some_and(|recv| recv.read(cx).busy());
        let choose_mode = self.receive_session || self.preview.is_some();
        let both_roles = cfg!(target_os = "macos")
            && self.available.get(&pin).is_some_and(|peer| {
                peer.can_receive && peer.can_host && peer.os == OperatingSystem::Mac
            });
        let role = |i: usize, label, receive| {
            on_activate(
                design::segment(("desktop-role", i), p, self.receive_session == receive)
                    .child(label),
                cx,
                move |view, _, cx| {
                    view.receive_session = receive;
                    cx.notify();
                },
            )
        };

        panel(p)
            .gap_2()
            .child(title("Connect to display"))
            .child(self.device_row(&device.name, known_platform(device), "Local network", p))
            .child(
                div()
                    .border_t_1()
                    .border_color(p.border)
                    .pt_2()
                    .flex()
                    .flex_col()
                    .when(both_roles, |form| {
                        form.child(
                            design::settings_row("Direction", None, p).child(
                                design::segments(p)
                                    .child(role(0, "Share this Mac", false))
                                    .child(role(1, "Receive", true)),
                            ),
                        )
                    })
                    .child(
                        design::settings_row("Mode", None, p)
                            .child(self.mode_control(p, cx, self.kind, false)),
                    )
                    .when(choose_mode, |form| {
                        form.child(
                            design::settings_row("Resolution", None, p)
                                .child(self.resolution_control(p, cx, self.mode, false)),
                        )
                        .child(
                            design::settings_row("Refresh rate", None, p)
                                .child(self.refresh_control(p, cx, self.mode, false)),
                        )
                    })
                    .when(!choose_mode, |form| {
                        form.child(
                            detail(
                                "Set the resolution and refresh rate on the receiving computer.",
                                p,
                            )
                            .mt_1(),
                        )
                    }),
            )
            .when(!ready, |form| {
                form.child(detail(
                    "Device unavailable or a session is already running.",
                    p,
                ))
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .items_center()
                    .pt_2()
                    .child(button(
                        "cancel-connection",
                        "Cancel",
                        p,
                        Button::Quiet,
                        cx,
                        |view, window, cx| view.close_dialog(window, cx),
                    ))
                    .when(ready, |row| {
                        row.child(button(
                            "start-connection",
                            if choose_mode {
                                "Connect"
                            } else {
                                "Start sharing"
                            },
                            p,
                            Button::Primary,
                            cx,
                            move |view, _, cx| view.connect(pin, cx),
                        ))
                    }),
            )
    }

    fn mode_control(
        &self,
        p: Palette,
        cx: &Context<Self>,
        selected: SessionKind,
        persist: bool,
    ) -> Div {
        design::segments(p).children(
            [SessionKind::Extend, SessionKind::Mirror]
                .into_iter()
                .enumerate()
                .map(|(i, kind)| {
                    let control = design::segment(("kind", i), p, kind == selected)
                        .when(!persist, |control| {
                            control.child(icon(
                                if kind == SessionKind::Extend {
                                    "extend"
                                } else {
                                    "mirror"
                                },
                                if kind == selected { p.accent } else { p.muted },
                                15.,
                            ))
                        })
                        .child(mode_label(kind));
                    let control = design::tooltip(
                        control,
                        if kind == SessionKind::Extend {
                            "Use the receiver as additional desktop space"
                        } else {
                            "Show a copy of the host’s main display"
                        },
                        p,
                    );
                    on_activate(control, cx, move |view, _, cx| {
                        if persist {
                            let mut candidate = view.config.clone();
                            candidate.default_kind = kind;
                            view.apply_config(candidate, cx);
                        } else {
                            view.kind = kind;
                            cx.notify();
                        }
                    })
                }),
        )
    }

    fn resolution_control(
        &self,
        p: Palette,
        cx: &Context<Self>,
        mode: DisplayMode,
        persist: bool,
    ) -> Div {
        let names = [
            ("720p", "1280 × 720"),
            ("1080p", "1920 × 1080"),
            ("1440p", "2560 × 1440"),
            ("4K", "3840 × 2160"),
        ];
        design::segments(p).children(DISPLAY_RESOLUTIONS.into_iter().zip(names).enumerate().map(
            |(i, ((width, height), (label, description)))| {
                let control = design::segment(
                    ("resolution", i),
                    p,
                    (mode.width, mode.height) == (width, height),
                )
                .child(label);
                on_activate(
                    design::tooltip(control, description, p),
                    cx,
                    move |view, _, cx| {
                        view.change_display_mode(persist, cx, |mode| DisplayMode {
                            width,
                            height,
                            ..mode
                        });
                    },
                )
            },
        ))
    }

    fn refresh_control(
        &self,
        p: Palette,
        cx: &Context<Self>,
        mode: DisplayMode,
        persist: bool,
    ) -> Div {
        design::segments(p).children(DISPLAY_REFRESH_RATES.into_iter().enumerate().map(
            |(i, refresh_millihertz)| {
                let control = design::segment(
                    ("refresh", i),
                    p,
                    mode.refresh_millihertz == refresh_millihertz,
                )
                .child(refresh(DisplayMode {
                    refresh_millihertz,
                    ..mode
                }));
                on_activate(control, cx, move |view, _, cx| {
                    view.change_display_mode(persist, cx, |mode| DisplayMode {
                        refresh_millihertz,
                        ..mode
                    });
                })
            },
        ))
    }

    fn change_display_mode(
        &mut self,
        persist: bool,
        cx: &mut Context<Self>,
        change: impl FnOnce(DisplayMode) -> DisplayMode,
    ) {
        if persist {
            let mut candidate = self.config.clone();
            candidate.default_mode = change(candidate.default_mode);
            self.apply_config(candidate, cx);
        } else {
            self.mode = change(self.mode);
            cx.notify();
        }
    }
}
