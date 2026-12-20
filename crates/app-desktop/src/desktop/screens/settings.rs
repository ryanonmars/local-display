use super::*;

fn settings_group(label: &'static str, rows: impl IntoIterator<Item = Div>, p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(heading(label).text_color(p.secondary))
        .child(design::grouped_surface(rows, p))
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
        let display = settings_group("Display defaults", self.display_controls(true, p, cx), p);
        let privacy = [design::settings_row("Incoming display requests", None, p).child(
            design::segments(p).children(
                [("Ask", false), ("Auto-accept", true)]
                    .into_iter()
                    .map(|(label, accept)| {
                        on_activate(
                            design::tooltip(
                                design::segment(
                                    ("accept-trusted-displays", usize::from(accept)),
                                    p,
                                    self.config.auto_accept_trusted_displays == accept,
                                ).child(label),
                                "Allow trusted devices to use this computer as a display over an encrypted local connection",
                                p,
                            ),
                            cx,
                            move |view, _, cx| {
                                let mut candidate = view.config.clone();
                                candidate.auto_accept_trusted_displays = accept;
                                view.apply_config(candidate, cx);
                            },
                        )
                    }),
            ),
        )];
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
                .chain([self.accessibility_row(p, cx)])
        };

        let settings = div()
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
            .when(self.hosting().is_some() || self.preview.is_some(), |page| {
                page.child(display)
            })
            .child(settings_group("Privacy & security", privacy, p));
        #[cfg(target_os = "macos")]
        let settings = settings.children(self.software_updates(p, cx));
        #[cfg(windows)]
        let settings = settings.children(self.portable_software_updates(p, cx));
        settings
    }

    #[cfg(target_os = "macos")]
    fn software_updates(&self, p: Palette, cx: &Context<Self>) -> Option<Div> {
        use display_platform_macos::updater;

        self.live.as_ref()?;
        let update = updater::status();
        if !update.configured {
            return None;
        }
        let label = if !update.ready {
            Some("Update checking is unavailable in this installation.")
        } else if update.waiting_for_session {
            Some("Installation will start when the display session ends.")
        } else if update.installing {
            Some("Installing the approved update…")
        } else if self.session_busy(cx) {
            Some("Finish the display session to check for updates.")
        } else {
            None
        };
        let version = design::settings_row("Installed version", label, p)
            .child(detail(
                updater::installed_version().unwrap_or_else(|| env!("CARGO_PKG_VERSION").into()),
                p,
            ))
            .when(update.ready && label.is_none(), |row| {
                row.child(button(
                    "check-updates",
                    "Check for Updates…",
                    p,
                    Button::Secondary,
                    cx,
                    |_, _, _| updater::check(),
                ))
            });
        let preferences = [
            (
                "Automatic checks",
                "Disabled",
                "Enabled",
                update.automatic,
                updater::set_automatic as fn(bool),
            ),
            (
                "Release channel",
                "Stable",
                "Include previews",
                update.preview,
                updater::set_preview as fn(bool),
            ),
        ];
        let rows =
            std::iter::once(version).chain(preferences.into_iter().filter(|_| update.ready).map(
                |(name, off, on, current, save)| {
                    design::settings_row(name, None, p).child(
                        design::segments(p).children([(off, false), (on, true)].into_iter().map(
                            |(label, value)| {
                                on_activate(
                                    design::segment(
                                        (name, usize::from(value)),
                                        p,
                                        current == value,
                                    )
                                    .child(label),
                                    cx,
                                    move |_, _, cx| {
                                        save(value);
                                        cx.notify();
                                    },
                                )
                            },
                        )),
                    )
                },
            ));
        Some(settings_group("Software updates", rows, p))
    }

    #[cfg(windows)]
    fn portable_software_updates(&self, p: Palette, cx: &Context<Self>) -> Option<Div> {
        let update = self.portable_updates.as_ref()?;
        let session_active = self.session_busy(cx);
        let controls_enabled = !update.busy && !session_active;
        let mut rows = vec![
            design::settings_row(
                "Installed version",
                session_active.then_some("Finish the display session to check for updates."),
                p,
            )
            .child(detail(update.installed_version().to_string(), p))
            .when(controls_enabled, |row| {
                row.child(button(
                    "check-portable-updates",
                    "Check for Updates…",
                    p,
                    Button::Secondary,
                    cx,
                    |view, _, cx| view.check_portable_updates(true, cx),
                ))
            }),
        ];
        if !update.busy {
            type SavePreference = fn(&mut Desktop, bool, &mut Context<Desktop>);
            let preferences = [
                (
                    "Automatic checks",
                    "Disabled",
                    "Enabled",
                    update.automatic(),
                    Self::set_portable_update_automatic as SavePreference,
                ),
                (
                    "Release channel",
                    "Stable",
                    "Include previews",
                    update.preview(),
                    Self::set_portable_update_channel,
                ),
            ];
            rows.extend(
                preferences
                    .into_iter()
                    .map(|(name, off, on, current, save)| {
                        design::settings_row(name, None, p).child(
                            design::segments(p).children(
                                [(off, false), (on, true)]
                                    .into_iter()
                                    .map(|(label, value)| {
                                        on_activate(
                                            design::segment(
                                                (name, usize::from(value)),
                                                p,
                                                current == value,
                                            )
                                            .child(label),
                                            cx,
                                            move |view, _, cx| save(view, value, cx),
                                        )
                                    }),
                            ),
                        )
                    }),
            );
        }
        if let Some(release) = &update.available {
            rows.push(
                design::settings_row("Available version", None, p)
                    .child(detail(release.version().to_string(), p))
                    .when(controls_enabled, |row| {
                        row.child(button(
                            "save-portable-update",
                            "Download…",
                            p,
                            Button::Secondary,
                            cx,
                            |view, _, cx| view.save_portable_update(cx),
                        ))
                    }),
            );
            if !release.notes().is_empty() {
                rows.push(
                    div()
                        .px_3()
                        .py_2()
                        .child(detail(release.notes().to_owned(), p)),
                );
            }
            if controls_enabled {
                rows.push(
                    div()
                        .flex()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .child(button(
                            "defer-portable-update",
                            "Later",
                            p,
                            Button::Quiet,
                            cx,
                            |view, _, cx| view.defer_portable_update(false, cx),
                        ))
                        .child(button(
                            "skip-portable-update",
                            "Skip This Version",
                            p,
                            Button::Quiet,
                            cx,
                            |view, _, cx| view.defer_portable_update(true, cx),
                        )),
                );
            }
        }
        if let Some(message) = &update.status {
            rows.push(div().px_3().py_2().child(detail(message.clone(), p)));
        }
        if let Some(path) = update.saved.clone() {
            rows.push(div().px_3().py_2().child(button(
                "reveal-portable-update",
                "Show in Folder",
                p,
                Button::Quiet,
                cx,
                move |_, _, cx| cx.reveal_path(&path),
            )));
        }
        Some(settings_group("Software updates", rows, p))
    }

    #[cfg(windows)]
    fn prepare_displays(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session_busy(cx) {
            self.notice = Some((
                "Disconnect active sessions before preparing displays.".into(),
                true,
            ));
            cx.notify();
            return;
        }
        let prompt = window.prompt(
            gpui::PromptLevel::Warning,
            "Prepare the virtual displays?",
            Some("This disconnects the kit’s virtual monitors from the Windows desktop and saves them as inactive. Move any open windows to a physical display first."),
            &["Cancel", "Prepare displays"],
            cx,
        );
        cx.spawn(async move |view, cx| {
            if !matches!(prompt.await, Ok(1)) {
                return;
            }
            let Ok(true) = view.update(cx, |view, cx| {
                let idle = !view.session_busy(cx);
                view.notice = Some(if idle {
                    ("Checking virtual monitors…".into(), false)
                } else {
                    ("A session started. Preparation cancelled.".into(), true)
                });
                cx.notify();
                idle
            }) else {
                return;
            };
            let result = cx
                .background_executor()
                .spawn(async { display_platform_windows::virtual_display::prepare() })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.notice = Some(match result {
                    Ok(()) => (
                        "Virtual monitors verified inactive. Retry Extend.".into(),
                        false,
                    ),
                    Err(error) => {
                        crate::local_diagnostics::extend_log(&format!(
                            "Preparation failed: {error}"
                        ));
                        (error, true)
                    }
                });
                cx.notify();
            });
        })
        .detach();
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
        let diagnostics = if self.hosting().is_some() {
            let busy = self.session_busy(cx);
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
                            if view.session_busy(cx) {
                                return;
                            }
                            if let Some(hosting) = view.hosting() {
                                hosting.update(cx, |host, cx| {
                                    host.set_preferences(&view.config, cx);
                                    host.choose_local(view.config.default_kind, cx);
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
            if self.session_busy(cx) && !receiver.read(cx).busy() {
                diagnostics.child(detail(
                    "Finish the current session before connecting by address.",
                    p,
                ))
            } else {
                diagnostics.child(receiver)
            }
        } else {
            diagnostics
        };
        diagnostics
            .when(self.preview.is_none(), |page| {
                page.child(settings_group(
                    "Local diagnostics",
                    [
                        #[cfg(target_os = "macos")]
                        design::settings_row(
                            "Local Network",
                            Some(if self.network_blocked() {
                                "Access blocked. Allow Local Display in Local Network."
                            } else if self.available.is_empty() {
                                "Missing a device? Check access in Local Network."
                            } else {
                                "A trusted device has responded."
                            }),
                            p,
                        )
                        .child(button(
                            "network-privacy",
                            "Privacy & security",
                            p,
                            Button::Secondary,
                            cx,
                            Self::network_settings,
                        )),
                        design::settings_row("Application logs", None, p).child(button(
                            "open-log-folder",
                            "Open Log Folder",
                            p,
                            Button::Secondary,
                            cx,
                            |view, _, cx| match crate::local_diagnostics::log_directory().and_then(
                                |path| {
                                    std::fs::create_dir_all(&path)?;
                                    Ok(path)
                                },
                            ) {
                                Ok(path) => cx.open_with_system(&path),
                                Err(error) => {
                                    view.notice = Some((
                                        format!("Could not open the log folder: {error}"),
                                        true,
                                    ));
                                    cx.notify();
                                }
                            },
                        )),
                        #[cfg(windows)]
                        design::settings_row("Windows Extend", Some("Startup and cleanup log"), p)
                            .child(button(
                                "open-extend-log",
                                "Open Extend Log",
                                p,
                                Button::Secondary,
                                cx,
                                |view, _, cx| match crate::local_diagnostics::extend_path() {
                                    Ok(path) if path.is_file() => cx.open_with_system(&path),
                                    _ => {
                                        view.notice = Some((
                                            "No Extend log available. Try Extend first.".into(),
                                            true,
                                        ));
                                        cx.notify();
                                    }
                                },
                            )),
                        #[cfg(windows)]
                        design::settings_row(
                            "Virtual monitors",
                            Some("Save an inactive layout"),
                            p,
                        )
                        .child(button(
                            "prepare-vdd",
                            "Prepare displays",
                            p,
                            Button::Secondary,
                            cx,
                            Self::prepare_displays,
                        )),
                        design::settings_row("Session report", None, p)
                            .when(self.latest_report.is_none(), |row| {
                                row.child(detail("No session measurements yet", p))
                            })
                            .when(self.latest_report.is_some(), |row| {
                                row.child(
                                    div()
                                        .flex()
                                        .gap_1()
                                        .child(button(
                                            "copy-diagnostics",
                                            "Copy",
                                            p,
                                            Button::Quiet,
                                            cx,
                                            |view, _, cx| view.copy_report(cx),
                                        ))
                                        .child(button(
                                            "export-diagnostics",
                                            "Export…",
                                            p,
                                            Button::Secondary,
                                            cx,
                                            |view, _, cx| view.export_report(cx),
                                        )),
                                )
                            }),
                    ],
                    p,
                ))
            })
            .child(settings_group(
                "About",
                [design::settings_row("Local Display", None, p)
                    .child(detail(crate::local_diagnostics::version(), p))],
                p,
            ))
    }

    pub(in crate::desktop) fn copy_report(&mut self, cx: &mut Context<Self>) {
        if let Some(report) = &self.latest_report {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(report.clone()));
            self.notice = Some(("Session report copied.".into(), false));
            cx.notify();
        }
    }

    fn export_report(&mut self, cx: &mut Context<Self>) {
        let Some(report) = self.latest_report.clone() else {
            return;
        };
        let Some(dirs) = directories::UserDirs::new() else {
            self.notice = Some(("A folder for the export is unavailable.".into(), true));
            cx.notify();
            return;
        };
        let path = cx.prompt_for_new_path(
            dirs.document_dir().unwrap_or_else(|| dirs.home_dir()),
            Some("local-display-session.txt"),
        );
        cx.spawn(async move |view, cx| {
            let result = match path.await {
                Ok(Ok(Some(path))) => {
                    cx.background_executor()
                        .spawn(async move {
                            use std::io::Write;
                            std::fs::File::create_new(path)
                                .and_then(|mut file| file.write_all(report.as_bytes()))
                                .map_err(|error| error.to_string())
                        })
                        .await
                }
                Ok(Ok(None)) => return,
                Ok(Err(error)) => Err(error.to_string()),
                Err(_) => return,
            };
            let _ = view.update(cx, |view, cx| {
                view.notice = Some(match result {
                    Ok(()) => ("Session report saved.".into(), false),
                    Err(error) => (format!("Could not save the session report: {error}"), true),
                });
                cx.notify();
            });
        })
        .detach();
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
