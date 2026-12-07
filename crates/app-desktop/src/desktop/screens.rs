mod pair_view;
mod preview;
mod settings;

use super::{
    Desktop, Dialog, Dismiss, NextControl, Page, Picker, Pin, PreviousControl,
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

fn resolution(mode: DisplayMode) -> String {
    format!("{} × {}", mode.width, mode.height)
}
fn refresh(mode: DisplayMode) -> String {
    format!("{} Hz", mode.refresh_millihertz / 1000)
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::new(self.config.appearance, window.appearance());
        let dialog = self.dialog.is_some();
        let compact = window.viewport_size().height < px(470.);
        let workspace_id = match self.dialog {
            Some(Dialog::Add) => "pairing",
            Some(Dialog::Device(_)) => "device",
            Some(Dialog::Forget(_)) => "forget",
            Some(Dialog::Connect(_)) => "connection",
            Some(Dialog::DeviceName | Dialog::Nickname(_)) => "edit-name",
            None => match self.page {
                Page::Displays => "displays",
                Page::Devices => "my-devices",
                Page::Settings => "settings",
            },
        };
        let mut main = if dialog {
            self.render_dialog(p, cx)
        } else {
            match self.page {
                Page::Displays => self.displays(p, cx, compact),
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
                    .max_w(px(790.))
                    .mx_auto()
                    .w_full()
                    .min_h_full()
                    .px(px(28.))
                    .pt(px(if cfg!(target_os = "macos") { 13. } else { 25. }))
                    .pb(px(28.))
                    .child(main),
            );
        div()
            .id("local-display")
            .track_focus(&self.focus)
            .bg(p.background)
            .text_color(p.text)
            .text_size(px(14.))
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
                if view.preview.is_some() {
                    let compact = window.viewport_size().width > px(650.);
                    let bounds = if compact {
                        gpui::size(px(600.), px(420.))
                    } else {
                        gpui::size(px(820.), px(570.))
                    };
                    window.resize(bounds);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|view, _: &Dismiss, window, cx| {
                if view.picker.take().is_some() {
                    cx.notify();
                } else if view.preview.as_ref().is_some_and(|preview| preview.menu) {
                    if let Some(preview) = &mut view.preview {
                        preview.menu = false;
                    }
                    cx.notify();
                } else {
                    view.close_dialog(window, cx);
                }
            }))
            .when(cfg!(target_os = "macos"), |root| {
                root.child(
                    div()
                        .id("title-drag")
                        .h(px(34.))
                        .flex_shrink_0()
                        .bg(p.sidebar)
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
    }
}

impl Desktop {
    fn sidebar(&self, p: Palette, cx: &Context<Self>) -> Div {
        let navigation = [
            ("displays-nav", Page::Displays, "display", "Displays"),
            ("devices-nav", Page::Devices, "devices", "My Devices"),
            ("settings-nav", Page::Settings, "settings", "Settings"),
        ];
        let mut sidebar = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .w(px(design::SIDEBAR_WIDTH))
            .h_full()
            .px(px(12.))
            .pt(px(8.))
            .pb(px(14.))
            .bg(p.sidebar)
            .border_r_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px_2()
                    .mb(px(24.))
                    .child(
                        div()
                            .size(px(30.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(8.))
                            .bg(p.tint)
                            .child(icon("mark", p.accent, 20.)),
                    )
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(14.))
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
                .mb(px(4.))
                .child(icon(glyph, if selected { p.accent } else { p.muted }, 16.))
                .child(label);
                on_activate(el, cx, move |view, window, cx| {
                    view.close_dialog(window, cx);
                    view.page = page;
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
            .child(div().flex_1());
        if let Some(preview) = &self.preview {
            sidebar = sidebar.child(self.preview_controls(p, preview, cx));
        } else {
            let ready = self
                .live
                .as_ref()
                .is_some_and(|live| live.presence.is_some());
            sidebar = sidebar.child(
                div()
                    .px_2()
                    .border_t_1()
                    .border_color(p.border)
                    .pt_3()
                    .child(status(
                        if ready {
                            "Local discovery"
                        } else {
                            "Discovery unavailable"
                        },
                        if ready { p.success } else { p.muted },
                    )),
            );
        }
        sidebar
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
            .items_start()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .gap_1()
                    .child(title(name))
                    .child(detail(copy, p)),
            )
            .when(add, |row| {
                row.child(self.add_button(p, cx, "add-device").mt_1().flex_shrink_0())
            })
    }

    fn displays(&self, p: Palette, cx: &Context<Self>, compact: bool) -> Div {
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(if compact { 13. } else { 19. }))
            .child(self.screen_title(
                p,
                cx,
                "Displays",
                "Extend or mirror your desktop over your local network.",
                true,
            ));
        #[cfg(target_os = "macos")]
        if let Some(stats) = self.preview.as_ref().and_then(|preview| preview.overlay) {
            return body.child(crate::session::receiver_overlay_preview(stats));
        }
        body = body.child(self.this_computer(p, compact));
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
            section.child(
                panel(p).p_0().child(
                    design::empty(
                        "devices",
                        "No displays available",
                        "Your trusted devices will appear here when they’re ready.",
                        p,
                    )
                    .when(compact, |state| state.min_h(px(130.)).py_3()),
                ),
            )
        } else {
            section.child(
                div()
                    .rounded(px(design::PANEL_RADIUS))
                    .border_1()
                    .border_color(p.border)
                    .bg(p.surface)
                    .children(online.into_iter().enumerate().map(|(i, (pin, device))| {
                        let pin = *pin;
                        let mut row = self.device_row(
                            &device.name,
                            known_platform(device)
                                .or_else(|| self.available.get(&pin).map(|a| a.os)),
                            "Local network",
                            p,
                        );
                        if i > 0 {
                            row = row.border_t_1().border_color(p.border);
                        }
                        row.child(button(
                            gpui::SharedString::from(format!("connect-{}", device.label)),
                            "Connect…",
                            p,
                            Button::Primary,
                            cx,
                            move |view, _, cx| {
                                view.kind = view.config.default_kind;
                                view.mode = view.config.default_mode;
                                view.receive_session = cfg!(windows)
                                    || view.available.get(&pin).is_some_and(|device| {
                                        !device.can_receive && device.can_host
                                    });
                                view.dialog = Some(Dialog::Connect(pin));
                                view.picker = None;
                                cx.notify();
                            },
                        ))
                    })),
            )
        };
        body.child(section)
    }

    fn this_computer(&self, p: Palette, compact: bool) -> Div {
        // Vector silhouettes use native shapes and follow the UI scale.
        let glyph = if desktop_os() == OperatingSystem::Mac {
            "laptop"
        } else {
            "display"
        };
        div()
            .min_h(px(if compact { 80. } else { 105. }))
            .flex()
            .items_center()
            .gap(px(18.))
            .px(px(18.))
            .py(px(if compact { 9. } else { 14. }))
            .rounded(px(design::PANEL_RADIUS))
            .bg(p.elevated)
            .child(
                div()
                    .size(px(if compact { 52. } else { 70. }))
                    .rounded(px(15.))
                    .bg(p.surface)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon(glyph, p.accent, if compact { 31. } else { 43. })),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(p.muted)
                            .child("This computer"),
                    )
                    .child(
                        div()
                            .text_size(px(19.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate()
                            .child(self.config.device_name().to_owned()),
                    )
                    .child(detail(desktop_os().label(), p)),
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
            .gap_3()
            .px_3()
            .py_3()
            .min_h(px(62.))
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
            panel(p).p_0().child(design::empty(
                "lock",
                "No trusted devices",
                "Pair a computer once to use it again without a code.",
                p,
            ))
        } else {
            div()
                .w_full()
                .bg(p.surface)
                .rounded(px(design::PANEL_RADIUS))
                .border_1()
                .border_color(p.border)
                .children(self.trusted.iter().enumerate().map(|(i, (pin, device))| {
                    let pin = *pin;
                    let online = self.available.contains_key(&pin);
                    self.device_row(&device.name, known_platform(device), "Trusted device", p)
                        .when(i > 0, |row| row.border_t_1().border_color(p.border))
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
                                .child(icon("chevron", p.muted, 15.)),
                                "Device details",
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
            .gap_5()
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
        let mut body = div().flex().flex_col().gap_4().child(on_activate(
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
        ));
        body = body.child(match self.dialog {
            Some(Dialog::Add) => self.pair_dialog(p, cx).into_any_element(),
            Some(Dialog::Device(pin) | Dialog::Forget(pin)) => {
                self.device_dialog(pin, p, cx).into_any_element()
            }
            Some(Dialog::Connect(pin)) => self.connection_dialog(pin, p, cx).into_any_element(),
            Some(Dialog::DeviceName | Dialog::Nickname(_)) => {
                self.edit_dialog(p, cx).into_any_element()
            }
            None => div().into_any_element(),
        });
        body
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
            button(
                ("desktop-role", i),
                label,
                p,
                if self.receive_session == receive {
                    Button::Selected
                } else {
                    Button::Quiet
                },
                cx,
                move |view, _, cx| {
                    view.receive_session = receive;
                    view.picker = None;
                    cx.notify();
                },
            )
        };
        panel(p)
            .child(
                self.device_row(&device.name, known_platform(device), "Local network", p)
                    .px_0(),
            )
            .child(
                div()
                    .border_t_1()
                    .border_color(p.border)
                    .pt_3()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .when(both_roles, |panel| {
                        panel.child(
                            div()
                                .flex()
                                .gap_2()
                                .child(role(0, "Share this Mac", false))
                                .child(role(1, "Receive", true)),
                        )
                    })
                    .child(self.mode_control(p, cx, self.kind, false))
                    .when(choose_mode, |view| {
                        view.child(self.mode_options(p, cx, self.mode, false))
                    })
                    .child(detail(
                        if choose_mode {
                            if self.kind == SessionKind::Extend {
                                "Use this screen as additional desktop space."
                            } else {
                                "Show a copy of the host’s main display."
                            }
                        } else {
                            "Choose the resolution and refresh rate on the receiving computer."
                        },
                        p,
                    )),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .items_center()
                    .when(!ready, |row| {
                        row.child(detail(
                            "Device unavailable or a session is already running.",
                            p,
                        ))
                    })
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
        div()
            .flex()
            .gap_1()
            .p_1()
            .rounded(px(design::RADIUS))
            .bg(p.elevated)
            .mr_auto()
            .children(
                [SessionKind::Extend, SessionKind::Mirror]
                    .into_iter()
                    .enumerate()
                    .map(|(i, kind)| {
                        button(
                            ("kind", i),
                            mode_label(kind),
                            p,
                            if kind == selected {
                                Button::Selected
                            } else {
                                Button::Quiet
                            },
                            cx,
                            move |view, _, cx| {
                                if persist {
                                    let mut candidate = view.config.clone();
                                    candidate.default_kind = kind;
                                    view.apply_config(candidate, cx);
                                } else {
                                    view.kind = kind;
                                    cx.notify();
                                }
                            },
                        )
                    }),
            )
    }

    fn mode_options(
        &self,
        p: Palette,
        cx: &Context<Self>,
        mode: DisplayMode,
        persist: bool,
    ) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(self.selector(Picker::Resolution, "Resolution", resolution(mode), p, cx))
                    .child(self.selector(Picker::Refresh, "Refresh rate", refresh(mode), p, cx)),
            )
            .when_some(self.picker, |body, picker| {
                let modes: Vec<_> = match picker {
                    Picker::Resolution => DISPLAY_RESOLUTIONS
                        .iter()
                        .map(|&(width, height)| DisplayMode {
                            width,
                            height,
                            ..mode
                        })
                        .collect(),
                    Picker::Refresh => DISPLAY_REFRESH_RATES
                        .iter()
                        .map(|&refresh_millihertz| DisplayMode {
                            refresh_millihertz,
                            ..mode
                        })
                        .collect(),
                };
                body.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .p_2()
                        .rounded(px(design::RADIUS))
                        .bg(p.elevated)
                        .children(modes.into_iter().enumerate().map(|(i, new)| {
                            button(
                                ("select-mode", i),
                                if picker == Picker::Resolution {
                                    resolution(new)
                                } else {
                                    refresh(new)
                                },
                                p,
                                if new == mode {
                                    Button::Selected
                                } else {
                                    Button::Quiet
                                },
                                cx,
                                move |view, _, cx| {
                                    view.picker = None;
                                    if persist {
                                        let mut candidate = view.config.clone();
                                        candidate.default_mode = new;
                                        view.apply_config(candidate, cx);
                                    } else {
                                        view.mode = new;
                                        cx.notify();
                                    }
                                },
                            )
                        })),
                )
            })
    }

    fn selector(
        &self,
        picker: Picker,
        label: &'static str,
        value: String,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(detail(label, p))
            .child(on_activate(
                control(label, p, Button::Secondary)
                    .justify_between()
                    .child(value)
                    .child(icon("down", p.muted, 14.)),
                cx,
                move |view, _, cx| {
                    view.picker = (view.picker != Some(picker)).then_some(picker);
                    cx.notify();
                },
            ))
    }
}
