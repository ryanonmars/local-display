mod pair_view;
mod preview;
mod session_rows;
mod settings;

use super::{
    Desktop, Dialog, Dismiss, NextControl, Page, Pin, PreviousControl,
    design::{
        self, Button, Palette, button, control, detail, device_icon, heading, icon, on_activate,
        panel, status, title,
    },
    design_preview, desktop_os, known_platform, motion, pairing, relevant,
};
use display_core::config::{Appearance, DISPLAY_REFRESH_RATES, DISPLAY_RESOLUTIONS};
use display_discovery::OperatingSystem;
use display_protocol::{DisplayMode, SessionKind};
use gpui::{
    Animation, AnimationExt as _, AnyElement, App, Context, Div, FontWeight, KeyDownEvent,
    MouseButton, Window, div, prelude::*, px,
};
use session_rows::device_id;
use std::time::Instant;

fn mode_label(kind: SessionKind) -> &'static str {
    match kind {
        SessionKind::Extend => "Extend",
        SessionKind::Mirror => "Mirror",
    }
}

fn host_action(kind: SessionKind) -> &'static str {
    match kind {
        SessionKind::Extend => "Extend my desktop",
        SessionKind::Mirror => "Mirror my desktop",
    }
}

fn refresh(mode: DisplayMode) -> String {
    format!("{} Hz", mode.refresh_millihertz / 1000)
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::new(self.config.appearance, window.appearance());
        let motion_enabled = motion::enabled(
            window,
            self.preview
                .as_ref()
                .and_then(|preview| preview.reduce_motion),
        );
        let modal = self.dialog.filter(|dialog| {
            matches!(
                dialog,
                Dialog::Add | Dialog::Connect(_) | Dialog::IncomingDisplay
            )
        });
        self.sync_modal_focus(modal, window, cx);
        let page_dialog = self.dialog.filter(|_| modal.is_none());
        let arrangement = self.page == Page::Arrangement && page_dialog.is_none();
        let workspace_id = match page_dialog {
            Some(Dialog::Add | Dialog::Connect(_) | Dialog::IncomingDisplay) => {
                unreachable!("sheets render over the page")
            }
            Some(Dialog::Device(_)) => "device",
            Some(Dialog::Forget(_)) => "forget",
            Some(Dialog::DeviceName | Dialog::Nickname(_)) => "edit-name",
            None => match self.page {
                Page::Displays => "displays",
                Page::Arrangement => "arrangement",
                Page::Devices => "my-devices",
                Page::Settings if self.advanced => "diagnostics",
                Page::Settings => "settings",
            },
        };
        let mut main = if page_dialog.is_some() {
            self.render_dialog(p, cx)
        } else {
            match self.page {
                Page::Displays => self.displays(p, motion_enabled && modal.is_none(), cx),
                Page::Arrangement => self.arrangement_page(p, motion_enabled, window, cx),
                Page::Devices => self.devices(p, cx),
                Page::Settings => self.settings(p, cx),
            }
        };
        if !arrangement && let Some((message, error)) = self.notice.clone() {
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
        let main = motion::reveal(main, workspace_id, motion_enabled, motion::STANDARD);
        let content = div()
            .id(workspace_id)
            .flex_1()
            .min_w_0()
            .h_full()
            .when(!arrangement, |content| content.overflow_y_scroll())
            .child(
                div()
                    .when(!arrangement, |workspace| workspace.max_w(px(824.)))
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
                cx.listener(|view, _: &NextControl, window, cx| view.step_focus(window, cx, false)),
            )
            .on_action(cx.listener(|view, _: &PreviousControl, window, cx| {
                view.step_focus(window, cx, true)
            }))
            .on_action(cx.listener(|view, _: &super::PreviewReplay, _, cx| view.replay_preview(cx)))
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
                } else if view.dialog.is_none()
                    && view.page == Page::Arrangement
                    && view.arrangement.cancel_interaction()
                {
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
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.sidebar(p, motion_enabled, cx))
                    .child(content)
                    .when_some(
                        self.sheet(modal, p, motion_enabled, cx),
                        |workspace, sheet| workspace.child(sheet),
                    ),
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
    fn sync_modal_focus(&mut self, modal: Option<Dialog>, window: &mut Window, cx: &Context<Self>) {
        if modal == self.shown_modal {
            return;
        }
        if modal.is_some() {
            if self.shown_modal.is_none() && self.preview.is_none() {
                self.modal_origin = window.focused(cx).map(|focus| (self.page, focus));
            }
            self.modal_closed = None;
            window.focus(&self.modal_focus);
        } else {
            self.modal_closed = Some(Instant::now());
            let source_exists = match self.shown_modal {
                Some(Dialog::Connect(pin)) => {
                    !self.session_busy(cx) && self.available.get(&pin).is_some_and(relevant)
                }
                _ => true,
            };
            if let Some((page, focus)) = self.modal_origin.take()
                && source_exists
                && page == self.page
            {
                window.focus(&focus);
            } else {
                window.focus(&self.focus);
            }
        }
        self.shown_modal = modal;
    }

    fn step_focus(&self, window: &mut Window, cx: &App, backwards: bool) {
        let start = window.focused(cx);
        let mut previous = start.clone();
        loop {
            if backwards {
                window.focus_prev();
            } else {
                window.focus_next();
            }
            if self.shown_modal.is_none() || self.modal_focus.contains_focused(window, cx) {
                break;
            }
            let current = window.focused(cx);
            if current == start || current == previous {
                window.focus(&self.modal_focus);
                break;
            }
            previous = current;
        }
    }

    fn sheet(
        &self,
        modal: Option<Dialog>,
        p: Palette,
        motion_enabled: bool,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let scrim = div().absolute().inset_0().bg(gpui::rgba(0x15131868));
        let Some(modal) = modal else {
            let elapsed = self.modal_closed?.elapsed();
            if !motion_enabled || elapsed >= motion::MODAL {
                return None;
            }
            return Some(
                scrim
                    .with_animation(
                        "sheet-exit",
                        Animation::new(motion::MODAL),
                        |layer, fraction| layer.opacity(1. - motion::ease_out(fraction)),
                    )
                    .into_any_element(),
            );
        };
        let (id, body) = match modal {
            Dialog::Add => (
                "pairing-sheet",
                panel(p).child(self.pair_dialog(p, cx, motion_enabled)),
            ),
            Dialog::Connect(pin) => ("connection-sheet", self.connection_dialog(pin, p, cx)),
            Dialog::IncomingDisplay => (
                "incoming-display-sheet",
                self.incoming_display_dialog(p, cx),
            ),
            _ => return None,
        };
        let body = div()
            .id(id)
            .occlude()
            .track_focus(&self.modal_focus)
            .tab_group()
            .w_full()
            .max_w(px(448.))
            .max_h_full()
            .overflow_y_scroll()
            .shadow_lg()
            .rounded(px(design::PANEL_RADIUS))
            .child(body);
        let overlay = div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .child(scrim.id("sheet-backdrop").occlude().on_click(cx.listener(
                |view, _, window, cx| {
                    view.close_dialog(window, cx);
                },
            )))
            .child(body);
        Some(motion::reveal(overlay, id, motion_enabled, motion::MODAL))
    }

    fn sidebar(&self, p: Palette, motion_enabled: bool, cx: &Context<Self>) -> Div {
        let navigation = [
            ("displays-nav", Page::Displays, "display", "Displays"),
            (
                "arrangement-nav",
                Page::Arrangement,
                "arrangement",
                "Arrangement",
            ),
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
                .child(motion::reveal(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(icon(glyph, if selected { p.accent } else { p.muted }, 15.))
                        .child(label),
                    (id, usize::from(selected)),
                    selected && motion_enabled,
                    motion::FAST,
                ));
                on_activate(el, cx, move |view, window, cx| {
                    view.navigate(page, window, cx);
                })
            }))
            .child(div().flex_1())
            .child(div().px_2().child(status(
                if self.network_blocked() {
                    "Network blocked"
                } else if ready {
                    "Local discovery"
                } else {
                    "Discovery unavailable"
                },
                if self.network_blocked() {
                    p.warning
                } else if ready {
                    p.success
                } else {
                    p.muted
                },
            )))
    }

    fn add_button(&self, p: Palette, cx: &Context<Self>, id: &'static str) -> gpui::Stateful<Div> {
        #[cfg(target_os = "macos")]
        if self.network_blocked() {
            return button(
                id,
                "Privacy & security",
                p,
                Button::Secondary,
                cx,
                Self::network_settings,
            );
        }
        on_activate(
            control(id, p, Button::Secondary)
                .child(icon("plus", p.accent, 15.))
                .child("Add Device"),
            cx,
            |view, _, cx| view.add_device(cx),
        )
    }

    #[cfg(target_os = "macos")]
    fn network_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog == Some(Dialog::Add) {
            self.close_dialog(window, cx);
        }
        if !display_platform_macos::permissions::open_network_settings() {
            self.notice = Some((
                "Open System Settings → Privacy & Security → Local Network.".into(),
                true,
            ));
            cx.notify();
        }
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

    fn displays(&self, p: Palette, motion_enabled: bool, cx: &Context<Self>) -> Div {
        let receiver_only = cfg!(windows) && self.preview.is_none();
        let available_heading = if receiver_only {
            "Available hosts"
        } else {
            "Available displays"
        };
        let mut body = div().flex().flex_col().gap_3().child(self.screen_title(
            p,
            cx,
            "Displays",
            if receiver_only {
                "Use this computer as a display. Start sharing from your Mac."
            } else {
                "Extend or mirror your desktop to a trusted display."
            },
            true,
        ));
        #[cfg(target_os = "macos")]
        if let Some(stats) = self.preview.as_ref().and_then(|preview| preview.overlay) {
            return body
                .child(detail("Simulated receiver preview", p))
                .child(crate::session::receiver_overlay_preview(stats));
        }

        if let Some(session) = self.preview.as_ref().and_then(|preview| preview.session)
            && matches!(
                session,
                design_preview::Session::Permission
                    | design_preview::Session::Granted
                    | design_preview::Session::Denied
            )
        {
            body = body.child(self.preview_permission(session, p, cx));
        }
        #[cfg(target_os = "macos")]
        if let Some(hosting) = self.hosting().filter(|view| {
            view.read(cx).show_session()
                && self
                    .destination
                    .is_none_or(|pin| view.read(cx).peer_session(pin).is_none())
        }) {
            body = body.child(hosting);
        }
        if let Some(receiver) = self.receiver().filter(|view| {
            view.read(cx).show_session()
                && self
                    .destination
                    .is_none_or(|pin| view.read(cx).peer_session(pin).is_none())
        }) {
            body = body.child(receiver);
        }

        let active = self
            .destination
            .filter(|pin| self.trusted.contains_key(pin))
            .and_then(|pin| self.peer_session(pin, cx).map(|session| (pin, session)));
        let mut available = self
            .trusted
            .iter()
            .filter(|(pin, _)| self.available.get(*pin).is_some_and(relevant))
            .collect::<Vec<_>>();
        available.sort_by(|a, b| a.1.name.cmp(&b.1.name));
        let selected = self
            .illustration_peer
            .filter(|candidate| available.iter().any(|(pin, _)| *pin == candidate))
            .or_else(|| available.first().map(|(pin, _)| **pin));
        let active_pin = active.as_ref().map(|(pin, _)| *pin);
        let featured = active_pin.or(selected);
        let busy = self.session_busy(cx);
        if let Some((pin, session)) = active {
            body = body.child(self.active_display_card(pin, session, p, motion_enabled, cx));
        } else if let Some(pin) = selected {
            body = body.child(self.available_display_card(pin, p, busy, cx));
        } else if self.network_blocked() {
            return body
                .child(self.this_computer(p))
                .child(heading(available_heading))
                .child(design::grouped_surface(
                    [design::empty(
                        "devices",
                        "Local network access blocked",
                        "Allow Local Display in System Settings → Privacy & Security → Local Network.",
                        p,
                    )],
                    p,
                ));
        } else {
            return body
                .child(self.this_computer(p))
                .child(heading(available_heading))
                .child(design::grouped_surface(
                    [design::empty(
                        "devices",
                        if receiver_only {
                            "No hosts available"
                        } else {
                            "No displays available"
                        },
                        "Trusted devices appear here when they’re ready.",
                        p,
                    )],
                    p,
                ));
        }

        if available.iter().any(|(pin, _)| Some(**pin) != featured) {
            let rows = available
                .into_iter()
                .filter(|(pin, _)| Some(**pin) != active_pin)
                .map(|(&pin, device)| {
                    let os =
                        known_platform(device).or_else(|| self.available.get(&pin).map(|a| a.os));
                    let row = self
                        .device_row(&device.name, os, "Local network", p)
                        .child(status(
                            if featured == Some(pin) {
                                "Selected"
                            } else {
                                "Available"
                            },
                            if featured == Some(pin) {
                                p.accent
                            } else {
                                p.muted
                            },
                        ))
                        .when(!busy && featured != Some(pin), |row| {
                            row.child(button(
                                device_id("show-display", pin),
                                "Select",
                                p,
                                Button::Quiet,
                                cx,
                                move |view, _, cx| {
                                    if view.session_busy(cx) {
                                        return;
                                    }
                                    if let Some(pin) = view.destination {
                                        view.dismiss_peer_error(pin, cx);
                                    }
                                    view.illustration_peer = Some(pin);
                                    cx.notify();
                                },
                            ))
                        });
                    div().child(motion::reveal(
                        row,
                        device_id("available", pin),
                        motion_enabled,
                        motion::DEVICE,
                    ))
                });
            body = body
                .child(heading(available_heading))
                .when(busy, |body| {
                    body.child(detail("One display can connect at a time.", p))
                })
                .child(design::grouped_surface(rows, p));
        }
        body
    }

    fn this_computer(&self, p: Palette) -> Div {
        let computer = if desktop_os() == OperatingSystem::Mac {
            motion::Computer::Laptop
        } else {
            motion::Computer::Monitor
        };
        div()
            .flex()
            .items_center()
            .gap_5()
            .px_5()
            .py_2()
            .rounded(px(design::PANEL_RADIUS))
            .border_1()
            .border_color(p.border)
            .bg(p.surface)
            .child(motion::computer(p, computer, true, 128.))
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
            design::grouped_surface(
                self.trusted.iter().map(|(pin, device)| {
                    let pin = *pin;
                    let online = self.available.contains_key(&pin);
                    self.device_row(&device.name, known_platform(device), "Trusted device", p)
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
                }),
                p,
            )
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
            Some(Dialog::Add | Dialog::Connect(_) | Dialog::IncomingDisplay) => return div(),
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
        let cancel = button(
            "cancel-connection",
            "Cancel",
            p,
            Button::Quiet,
            cx,
            |view, window, cx| view.close_dialog(window, cx),
        );
        let Some(device) = self.trusted.get(&pin) else {
            return panel(p)
                .child(title("Connect to display"))
                .child(detail("This device is no longer trusted.", p))
                .child(div().flex().justify_end().child(cancel));
        };
        let available = self.available.get(&pin);
        let mobile = available.is_some_and(|peer| peer.os.is_mobile());
        let busy = self.session_busy(cx);
        let copy = match self.kind {
            SessionKind::Extend => "Move apps and windows onto the other computer’s display.",
            SessionKind::Mirror => "Show a copy of your main display on the other computer.",
        };
        let availability = if available.is_none() {
            Some("This device is offline.")
        } else if !available.is_some_and(|peer| peer.can_receive) {
            Some("This device can’t act as a display.")
        } else if busy {
            Some("Disconnect the current display before sharing again.")
        } else {
            None
        };

        panel(p)
            .gap_2()
            .child(title(host_action(self.kind)))
            .child(self.display_card_art(pin, device, p, motion::Phase::Idle, false, Some(true)))
            .child(design::grouped_surface(
                [
                    design::settings_row("Mode", None, p)
                        .child(self.mode_control(p, cx, self.kind, false)),
                    design::settings_row("Resolution", None, p)
                        .child(self.resolution_control(p, cx, self.mode, false, mobile)),
                    design::settings_row("Refresh rate", None, p)
                        .child(self.refresh_control(p, cx, self.mode, false)),
                ],
                p,
            ))
            .child(detail(copy, p))
            .when_some(availability, |form, message| {
                form.child(detail(message, p).text_color(p.warning))
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .items_center()
                    .pt_2()
                    .child(cancel)
                    .when(availability.is_none(), |row| {
                        row.child(button(
                            "start-connection",
                            host_action(self.kind),
                            p,
                            Button::Primary,
                            cx,
                            move |view, _, cx| view.connect(pin, cx),
                        ))
                    }),
            )
    }

    fn incoming_display_dialog(&self, p: Palette, cx: &Context<Self>) -> Div {
        let Some((offer, _)) = &self.incoming else {
            return div();
        };
        let Some(device) = self.trusted.get(&offer.pin) else {
            return div();
        };
        panel(p)
            .gap_2()
            .child(title("Use this computer as a display?"))
            .child(self.display_card_art(
                offer.pin,
                device,
                p,
                motion::Phase::Idle,
                false,
                Some(false),
            ))
            .child(detail(
                format!(
                    "{} · {} × {} · {}",
                    match offer.kind {
                        SessionKind::Extend => "Extend the host’s desktop",
                        SessionKind::Mirror => "Mirror the host’s desktop",
                    },
                    offer.mode.width,
                    offer.mode.height,
                    refresh(offer.mode),
                ),
                p,
            ))
            .child(detail(
                "This computer will show the host’s desktop in a receiver window.",
                p,
            ))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .pt_2()
                    .child(button(
                        "decline-display",
                        "Decline",
                        p,
                        Button::Quiet,
                        cx,
                        |view, _, cx| view.answer_offer(false, cx),
                    ))
                    .child(button(
                        "accept-display",
                        "Accept",
                        p,
                        Button::Primary,
                        cx,
                        |view, _, cx| view.answer_offer(true, cx),
                    )),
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
        mobile: bool,
    ) -> Div {
        let names = [
            ("720p", "1280 × 720"),
            ("1080p", "1920 × 1080"),
            ("1440p", "2560 × 1440"),
            ("4K", "3840 × 2160"),
        ];
        let choices = DISPLAY_RESOLUTIONS
            .into_iter()
            .zip(names)
            .enumerate()
            .filter(|(_, ((width, height), _))| {
                !mobile
                    || display_receiver::supports_standard_mobile_mode(DisplayMode {
                        width: *width,
                        height: *height,
                        refresh_millihertz: mode.refresh_millihertz,
                    })
            });
        design::segments(p).children(choices.map(|(i, ((width, height), (label, description)))| {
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
        }))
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
