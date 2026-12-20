use super::*;
use display_core::display::{Plan, Scaling, Target};
use display_protocol::{REFRESH_RATES, STANDARD_RESOLUTIONS, TABLET_EXTENSIONS};

fn describe(plan: Plan) -> String {
    let m = plan.encoded;
    let video = format!(
        "{} × {} px · {} Hz",
        m.width,
        m.height,
        m.refresh_millihertz / 1000
    );
    match plan.workspace {
        Some(_) if cfg!(windows) => format!("Extend · {video}"),
        Some(w) => format!(
            "{} × {} pt · {}×  →  {video}",
            w.points.0, w.points.1, w.scale
        ),
        None => format!("Mirror · {video}"),
    }
}

impl Desktop {
    pub(super) fn connection_dialog(&self, pin: Pin, p: Palette, cx: &Context<Self>) -> Div {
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
                .child(detail("This device is no longer trusted.", p))
                .child(cancel);
        };
        let current = self.modes.active;
        let peer = self.modes.receiver;
        let plan = peer.resolve(self.modes.draft);
        let changed = current.is_none_or(|c| peer.resolve(c) != plan);
        let action = if !changed {
            "Save"
        } else if current.is_some() {
            "Restart display"
        } else {
            host_action(plan.kind)
        };
        let warning = if current.is_some() {
            (!self.display_settings_active(pin, cx))
                .then_some("This session ended. Reconnect from Displays.")
        } else if !self.available.get(&pin).is_some_and(|d| d.can_receive) {
            Some("This display is unavailable.")
        } else if !self.can_connect_peer(pin, cx) {
            Some("This display is busy.")
        } else {
            None
        };
        let warning = warning.or(self
            .modes
            .extension_setup
            .filter(|_| plan.kind == SessionKind::Extend));
        let panel_info = peer
            .panel
            .map(|(w, h)| {
                let portrait = self
                    .available
                    .get(&pin)
                    .and_then(|d| d.screen)
                    .is_some_and(|s| s.portrait);
                let (w, h) = if portrait { (h, w) } else { (w, h) };
                format!("{}  ·  {w} × {h} px panel", device.name)
            })
            .unwrap_or_else(|| device.name.clone());
        let info = match current {
            Some(c) if cfg!(windows) && c.kind == SessionKind::Mirror => {
                "Restarting briefly pauses mirroring."
            }
            Some(_) => "Restarting briefly disconnects the display. Move open windows first.",
            None if plan.kind == SessionKind::Mirror => {
                "Fits the main display without changing its resolution."
            }
            None => "These settings are remembered for this display.",
        };
        let controls = self.display_controls(false, p, cx);
        let controls = controls.into_iter().chain(
            self.remote_input_row(pin, p, cx)
                .filter(|_| cfg!(target_os = "macos") || plan.kind == SessionKind::Extend),
        );
        panel(p)
            .gap_2()
            .child(title(if current.is_some() {
                "Display settings"
            } else {
                host_action(plan.kind)
            }))
            .child(detail(panel_info, p).truncate())
            .when_some(current, |form, c| {
                let active = peer.resolve(c);
                let m = active.encoded;
                let label = if let Some((w, h)) = self
                    .current_workspace(pin, cx)
                    .filter(|_| !cfg!(windows) && active.workspace.is_some())
                {
                    format!(
                        "Current   {w} × {h} pt  ·  {} × {} px video  ·  {}",
                        m.width,
                        m.height,
                        refresh(m)
                    )
                } else {
                    format!("Current   {}", describe(active))
                };
                form.child(detail(label, p))
            })
            .child(design::grouped_surface(controls, p))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(p.accent)
                    .child(describe(plan)),
            )
            .child(
                detail(warning.unwrap_or(info), p)
                    .when(warning.is_some(), |t| t.text_color(p.warning)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .pt_1()
                    .child(button(
                        "default-choice",
                        "Use defaults",
                        p,
                        Button::Quiet,
                        cx,
                        |view, _, cx| {
                            view.modes.draft =
                                view.modes.defaults.for_receiver(view.modes.receiver);
                            cx.notify();
                        },
                    ))
                    .child(div().flex().gap_2().child(cancel).when(
                        (changed || current != Some(self.modes.draft)) && warning.is_none(),
                        |row| {
                            row.child(button(
                                "start-connection",
                                action,
                                p,
                                Button::Primary,
                                cx,
                                move |view, _, cx| view.apply_choice(pin, cx),
                            ))
                        },
                    )),
            )
    }

    pub(super) fn display_controls(
        &self,
        global: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> Vec<Div> {
        let choice = if global {
            self.modes.defaults
        } else {
            self.modes.draft
        };
        let peer = self.modes.receiver;
        let mut rows = vec![
            design::settings_row(if global { "Default mode" } else { "Mode" }, None, p).child(
                design::segments(p).children(
                    [SessionKind::Extend, SessionKind::Mirror]
                        .into_iter()
                        .enumerate()
                        .map(|(i, kind)| {
                            let selected = kind == choice.kind;
                            let item = design::segment(("kind", i), p, selected)
                                .when(!global, |v| {
                                    v.child(icon(
                                        if kind == SessionKind::Extend {
                                            "extend"
                                        } else {
                                            "mirror"
                                        },
                                        if selected { p.accent } else { p.muted },
                                        15.,
                                    ))
                                })
                                .child(mode_label(kind));
                            on_activate(item, cx, move |view, _, cx| {
                                view.edit_choice(global, |c| c.kind = kind, cx)
                            })
                        }),
                ),
            ),
        ];
        let tablet = !global
            && matches!(peer.target, Target::Tablet { extra_modes: true })
            && choice.kind == SessionKind::Extend;
        let recommended = if global {
            "Recommended".into()
        } else {
            let (w, h) = peer.recommended(choice.kind);
            let label = if peer.panel == Some((w, h)) {
                "Native · Recommended"
            } else {
                "Recommended"
            };
            format!("{label}  {w} × {h}")
        };
        let resolution = |index: usize, size, label: String| {
            on_activate(
                design::segment(("resolution", index), p, choice.resolution == size).child(label),
                cx,
                move |view, _, cx| {
                    view.edit_choice(
                        global,
                        |c| {
                            c.resolution = size;
                            if size.is_none() || size.and_then(Scaling::required).is_some() {
                                c.scaling = Scaling::Automatic;
                            }
                        },
                        cx,
                    )
                },
            )
        };
        let auto = resolution(0, None, recommended);
        if !global {
            rows.push(
                design::settings_row("Resolution", None, p).child(design::segments(p).child(auto)),
            );
        }
        if tablet {
            rows.push(
                design::settings_row("Tablet", None, p).child(
                    design::segments(p).children(
                        TABLET_EXTENSIONS
                            .into_iter()
                            .enumerate()
                            .filter(|(_, size)| {
                                *size != peer.recommended(choice.kind)
                                    || choice.resolution == Some(*size)
                            })
                            .map(|(i, (w, h))| {
                                resolution(5 + i, Some((w, h)), format!("{w} × {h}"))
                            }),
                    ),
                ),
            );
        }
        let mut standard = design::segments(p);
        if global {
            standard = standard.child(resolution(0, None, "Recommended".into()));
        }
        for (i, size) in STANDARD_RESOLUTIONS.into_iter().enumerate() {
            if global || peer.resolutions(choice.kind).any(|r| r == size) {
                standard = standard.child(resolution(
                    i + 1,
                    Some(size),
                    ["720p", "1080p", "1440p", "4K"][i].into(),
                ));
            }
        }
        rows.push(
            design::settings_row(if global { "Resolution" } else { "Widescreen" }, None, p)
                .child(standard),
        );
        if choice.kind == SessionKind::Extend && cfg!(windows) {
            rows.push(
                design::settings_row("Scaling", None, p)
                    .child(detail("Managed in Windows display settings", p)),
            );
            if global && let Some(hint) = self.modes.extension_setup {
                rows.push(detail(hint, p).text_color(p.warning).p_2());
            }
        } else if choice.kind == SessionKind::Extend {
            let resolution = choice
                .resolution
                .or_else(|| (!global).then(|| peer.recommended(choice.kind)));
            if let Some(scale) = resolution.and_then(Scaling::required) {
                let only = if scale == Scaling::Sharp {
                    "HiDPI · 2×"
                } else {
                    "Standard · 1×"
                };
                rows.push(design::settings_row("Scaling", None, p).child(detail(only, p)));
            } else {
                let selected = if global {
                    choice.scaling
                } else if peer.resolve(choice).workspace.is_some_and(|w| w.scale == 2) {
                    Scaling::Sharp
                } else {
                    Scaling::Workspace
                };
                let mut items = design::segments(p);
                for (i, (scale, name)) in [
                    (Scaling::Automatic, "Auto"),
                    (Scaling::Sharp, "HiDPI · 2×"),
                    (Scaling::Workspace, "More space · 1×"),
                ]
                .into_iter()
                .enumerate()
                {
                    if global || scale != Scaling::Automatic {
                        items = items.child(on_activate(
                            design::segment(("scale", i), p, selected == scale).child(name),
                            cx,
                            move |view, _, cx| view.edit_choice(global, |c| c.scaling = scale, cx),
                        ));
                    }
                }
                rows.push(design::settings_row("Scaling", None, p).child(items));
            }
        } else if !global {
            rows.push(
                design::settings_row("Scaling", None, p)
                    .child(detail("Follows the main display", p)),
            );
        }
        rows.push(design::settings_row("Refresh rate", None, p).child(
            design::segments(p).children(REFRESH_RATES.into_iter().enumerate().map(|(i, rate)| {
                on_activate(
                    design::segment(("refresh", i), p, choice.refresh_millihertz == rate)
                        .child(format!("{} Hz", rate / 1000)),
                    cx,
                    move |view, _, cx| {
                        view.edit_choice(global, |c| c.refresh_millihertz = rate, cx)
                    },
                )
            })),
        ));
        rows
    }
}
