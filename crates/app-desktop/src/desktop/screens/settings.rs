use super::*;

impl Desktop {
    pub(super) fn appearance_control(&self, p: Palette, cx: &Context<Self>, compact: bool) -> Div {
        if compact {
            let label = match self.config.appearance {
                Appearance::System => "System appearance",
                Appearance::Light => "Light appearance",
                Appearance::Dark => "Dark appearance",
            };
            return div().child(
                button(
                    "preview-theme",
                    label,
                    p,
                    Button::Quiet,
                    cx,
                    |view, _, cx| {
                        let mut candidate = view.config.clone();
                        candidate.appearance = match candidate.appearance {
                            Appearance::System => Appearance::Light,
                            Appearance::Light => Appearance::Dark,
                            Appearance::Dark => Appearance::System,
                        };
                        view.apply_config(candidate, cx);
                    },
                )
                .w_full()
                .px_1(),
            );
        }
        div()
            .flex()
            .items_center()
            .gap_1()
            .bg(p.elevated)
            .p_1()
            .rounded(px(design::RADIUS))
            .flex_shrink_0()
            .children(
                [
                    ("System", Appearance::System),
                    ("Light", Appearance::Light),
                    ("Dark", Appearance::Dark),
                ]
                .into_iter()
                .enumerate()
                .map(|(i, (label, appearance))| {
                    button(
                        ("appearance", i),
                        label,
                        p,
                        if appearance == self.config.appearance {
                            Button::Selected
                        } else {
                            Button::Quiet
                        },
                        cx,
                        move |view, _, cx| {
                            let mut candidate = view.config.clone();
                            candidate.appearance = appearance;
                            view.apply_config(candidate, cx);
                        },
                    )
                    .px_2()
                }),
            )
    }

    pub(super) fn settings(&self, p: Palette, cx: &Context<Self>) -> Div {
        let name = self.config.device_name().to_owned();
        let group = |label| div().flex().flex_col().gap_1().child(heading(label));
        let general = group("General")
            .child(
                design::settings_row("Device name", Some(&name), p).child(button(
                    "rename-local",
                    "Edit",
                    p,
                    Button::Secondary,
                    cx,
                    move |view, window, cx| {
                        view.start_edit(Dialog::DeviceName, name.clone(), window, cx)
                    },
                )),
            )
            .child(
                design::settings_row("Appearance", None, p)
                    .child(self.appearance_control(p, cx, false)),
            );
        let display = group("Display")
            .child(
                design::settings_row("Default mode", None, p).child(self.mode_control(
                    p,
                    cx,
                    self.config.default_kind,
                    true,
                )),
            )
            .child(
                div()
                    .py_3()
                    .border_b_1()
                    .border_color(p.border)
                    .child(self.mode_options(p, cx, self.config.default_mode, true)),
            );
        let privacy = group("Privacy & security").child(design::settings_row(
            "Local connections",
            Some("Displays use encrypted connections to devices you trust."),
            p,
        ));
        #[cfg(target_os = "macos")]
        let privacy = {
            let label = self
                .hosting()
                .map(|view| view.read(cx).permission_label())
                .unwrap_or("Granted");
            privacy.child(
                design::settings_row(
                    "Screen Recording",
                    Some("Required only on the Mac sharing a display."),
                    p,
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_end()
                        .gap_1()
                        .child(status(
                            label,
                            if label == "Granted" {
                                p.success
                            } else {
                                p.warning
                            },
                        ))
                        .child(button(
                            "privacy-settings",
                            "Manage…",
                            p,
                            Button::Quiet,
                            cx,
                            |view, _, cx| {
                                if let Some(hosting) = view.hosting() {
                                    hosting.update(cx, |host, cx| host.open_settings(cx));
                                }
                            },
                        )),
                ),
            )
        };
        let mut advanced = group("Advanced").child(
            design::settings_row(
                "Troubleshooting",
                Some("Local diagnostics and connection tools."),
                p,
            )
            .child(button(
                "advanced",
                if self.advanced { "Hide" } else { "Show" },
                p,
                Button::Secondary,
                cx,
                |view, _, cx| {
                    view.advanced = !view.advanced;
                    cx.notify();
                },
            )),
        );
        if self.advanced {
            #[cfg(target_os = "macos")]
            if let Some(hosting) = self.hosting() {
                let busy = hosting.read(cx).busy();
                advanced = advanced.child(
                    design::settings_row(
                        "Test on this Mac",
                        Some("Open a receiver window on the same computer."),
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
                                    cx.notify();
                                }
                            },
                        ))
                    }),
                );
            }
            #[cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]
            if let Some(receiver) = self.receiver() {
                advanced = advanced.child(receiver);
            }
        }
        div()
            .flex()
            .flex_col()
            .gap_5()
            .child(self.screen_title(
                p,
                cx,
                "Settings",
                "Appearance, display defaults and privacy.",
                false,
            ))
            .child(general)
            .child(display)
            .child(privacy)
            .child(advanced)
            .child(group("About").child(design::settings_row(
                "Local Display",
                Some(concat!(
                    "Version ",
                    env!("CARGO_PKG_VERSION"),
                    " · Development build"
                )),
                p,
            )))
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
