use super::*;

fn settings_group(label: &'static str, rows: impl IntoIterator<Item = Div>, p: Palette) -> Div {
    let outline = gpui::Rgba {
        a: 0.75,
        ..p.border
    };
    let divider = gpui::Rgba {
        a: 0.60,
        ..p.border
    };
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(heading(label).text_color(p.secondary))
        .child(
            div()
                .flex()
                .flex_col()
                .px_3()
                .rounded(px(design::RADIUS))
                .border_1()
                .border_color(outline)
                .bg(p.surface)
                .children(rows.into_iter().enumerate().map(|(index, row)| {
                    row.when(index > 0, |row| row.border_t_1().border_color(divider))
                })),
        )
}

impl Desktop {
    fn appearance_control(&self, p: Palette, cx: &Context<Self>) -> Div {
        design::segments(p).children(
            [
                ("System", Appearance::System),
                ("Light", Appearance::Light),
                ("Dark", Appearance::Dark),
            ]
            .into_iter()
            .enumerate()
            .map(|(i, (label, appearance))| {
                on_activate(
                    design::segment(("appearance", i), p, appearance == self.config.appearance)
                        .child(label),
                    cx,
                    move |view, _, cx| {
                        let mut candidate = view.config.clone();
                        candidate.appearance = appearance;
                        view.apply_config(candidate, cx);
                    },
                )
            }),
        )
    }

    pub(super) fn settings(&self, p: Palette, cx: &Context<Self>) -> Div {
        if self.advanced {
            return self.diagnostics(p, cx);
        }

        let name = self.config.device_name().to_owned();
        let mode = self.config.default_mode;
        let general = settings_group(
            "General",
            [
                design::settings_row("Device name", None, p).child(
                    div()
                        .flex()
                        .items_center()
                        .min_w_0()
                        .gap_2()
                        .child(
                            detail(name.clone(), p)
                                .min_w_0()
                                .max_w(px(200.))
                                .whitespace_nowrap()
                                .text_ellipsis(),
                        )
                        .child(
                            button(
                                "rename-local",
                                "Edit",
                                p,
                                Button::Secondary,
                                cx,
                                move |view, window, cx| {
                                    view.start_edit(Dialog::DeviceName, name.clone(), window, cx)
                                },
                            )
                            .flex_shrink_0(),
                        ),
                ),
                design::settings_row("Appearance", None, p).child(self.appearance_control(p, cx)),
            ],
            p,
        );
        let display = settings_group(
            "Display defaults",
            [
                design::settings_row("Default mode", None, p).child(self.mode_control(
                    p,
                    cx,
                    self.config.default_kind,
                    true,
                )),
                design::settings_row("Resolution", None, p)
                    .child(self.resolution_control(p, cx, mode, true)),
                design::settings_row("Refresh rate", None, p)
                    .child(self.refresh_control(p, cx, mode, true)),
            ],
            p,
        );
        let privacy = [design::settings_row("Local connections", None, p)
            .child(detail("Encrypted sessions", p))];
        #[cfg(target_os = "macos")]
        let privacy = {
            let label = self
                .hosting()
                .map(|view| view.read(cx).permission_label())
                .unwrap_or("Granted");
            privacy
                .into_iter()
                .chain([design::settings_row("Screen Recording", None, p).child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(status(
                            label,
                            if label == "Granted" {
                                p.success
                            } else {
                                p.warning
                            },
                        ))
                        .child(design::tooltip(
                            button(
                                "privacy-settings",
                                "Manage…",
                                p,
                                Button::Secondary,
                                cx,
                                |view, _, cx| {
                                    if let Some(hosting) = view.hosting() {
                                        hosting.update(cx, |host, cx| host.open_settings(cx));
                                    }
                                },
                            ),
                            "Required for sharing a display from this Mac",
                            p,
                        )),
                )])
        };

        div()
            .w_full()
            .max_w(px(544.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(title("Settings"))
                    .child(button(
                        "advanced",
                        "Diagnostics",
                        p,
                        Button::Quiet,
                        cx,
                        |view, _, cx| {
                            view.advanced = true;
                            cx.notify();
                        },
                    )),
            )
            .child(general)
            .child(display)
            .child(settings_group("Privacy & security", privacy, p))
    }

    fn diagnostics(&self, p: Palette, cx: &Context<Self>) -> Div {
        let diagnostics = div()
            .w_full()
            .max_w(px(544.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(title("Diagnostics"))
                    .child(button(
                        "advanced-back",
                        "Back",
                        p,
                        Button::Quiet,
                        cx,
                        |view, _, cx| {
                            view.advanced = false;
                            cx.notify();
                        },
                    )),
            );
        #[cfg(target_os = "macos")]
        let diagnostics = if let Some(hosting) = self.hosting() {
            let busy = hosting.read(cx).busy();
            diagnostics.child(settings_group(
                "Local test",
                [design::settings_row(
                    "Test on this Mac",
                    Some("Open a receiver window on this computer."),
                    p,
                )
                .when(!busy, |row| {
                    row.child(button(
                        "local-test",
                        "Start test",
                        p,
                        Button::Secondary,
                        cx,
                        |view, _, cx| {
                            if let Some(hosting) = view.hosting() {
                                hosting.update(cx, |host, cx| {
                                    host.clear_receiver(cx);
                                    host.set_preferences(&view.config, cx);
                                    host.choose(view.config.default_kind, cx);
                                });
                                view.destination = None;
                                view.page = Page::Displays;
                                view.advanced = false;
                                cx.notify();
                            }
                        },
                    ))
                })],
                p,
            ))
        } else {
            diagnostics
        };
        #[cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]
        let diagnostics = if let Some(receiver) = self.receiver() {
            diagnostics.child(receiver)
        } else {
            diagnostics
        };
        diagnostics.child(settings_group(
            "About",
            [design::settings_row("Local Display", None, p).child(detail(
                concat!(
                    "Version ",
                    env!("CARGO_PKG_VERSION"),
                    " · Development build"
                ),
                p,
            ))],
            p,
        ))
    }

    pub(super) fn start_edit(
        &mut self,
        dialog: Dialog,
        original: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dialog = Some(dialog);
        self.input = original;
        self.select_all = true;
        self.notice = None;
        window.focus(&self.input_focus);
        cx.notify();
    }

    fn edit_input(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if key.key == "enter" {
            cx.stop_propagation();
            self.rename(window, cx);
            return;
        }
        let command = key.modifiers.platform || key.modifiers.control;
        if command && key.key == "a" {
            self.select_all = true;
        } else if command && key.key == "c" && self.select_all {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(self.input.clone()));
        } else if key.key == "backspace" || (command && key.key == "x" && self.select_all) {
            if command && key.key == "x" {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(self.input.clone()));
            }
            if self.select_all {
                self.input.clear();
            } else {
                self.input.pop();
            }
            self.select_all = false;
        } else {
            let text = if command && key.key == "v" {
                cx.read_from_clipboard().and_then(|text| text.text())
            } else if !command {
                key.key_char.clone()
            } else {
                None
            };
            let Some(text) = text.filter(|text| !text.chars().any(char::is_control)) else {
                return;
            };
            let length = if self.select_all { 0 } else { self.input.len() };
            if length + text.len() <= 63 {
                if self.select_all {
                    self.input.clear();
                }
                self.input.push_str(&text);
                self.select_all = false;
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn edit_dialog(&self, p: Palette, cx: &Context<Self>) -> Div {
        let local = self.dialog == Some(Dialog::DeviceName);
        let field = div()
            .id("name-input")
            .track_focus(&self.input_focus)
            .tab_index(0)
            .rounded(px(design::RADIUS))
            .border_1()
            .border_color(p.border)
            .focus(move |style| style.border_color(p.accent))
            .cursor_text()
            .bg(p.background)
            .px_3()
            .py_2()
            .min_h(px(37.))
            .on_key_down(cx.listener(Self::edit_input))
            .on_click(cx.listener(|view, _, window, cx| {
                window.focus(&view.input_focus);
                view.select_all = true;
                cx.notify();
            }))
            .child(
                div()
                    .when(self.select_all, |label| label.bg(p.tint))
                    .child(self.input.clone()),
            );
        panel(p)
            .child(title(if local {
                "Edit device name"
            } else {
                "Rename this device"
            }))
            .child(detail(
                if local {
                    "This name appears when nearby computers are ready to pair."
                } else {
                    "The nickname is saved on this computer."
                },
                p,
            ))
            .child(field)
            .child(div().flex().justify_end().gap_2().child(button(
                "save-name",
                "Save",
                p,
                Button::Primary,
                cx,
                |view, window, cx| view.rename(window, cx),
            )))
    }
}
