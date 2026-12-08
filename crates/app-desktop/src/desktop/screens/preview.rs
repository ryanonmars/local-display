use super::*;
use display_core::config::Appearance;
use gpui::{Stateful, deferred};

fn toolbar_control(control: Stateful<Div>) -> Stateful<Div> {
    control
        .h(px(26.))
        .min_h(px(26.))
        .rounded(px(6.))
        .px_2()
        .py_0()
        .text_size(px(12.))
}

impl Desktop {
    pub(super) fn preview_controls(
        &self,
        p: Palette,
        preview: &design_preview::Preview,
        cx: &Context<Self>,
    ) -> Div {
        let total = design_preview::SCENARIOS.len();
        let theme = match self.config.appearance {
            Appearance::System => "System",
            Appearance::Light => "Light",
            Appearance::Dark => "Dark",
        };
        div()
            .h(px(design::PREVIEW_BAR_HEIGHT))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .gap_2()
            .border_t_1()
            .border_color(p.border)
            .bg(p.sidebar)
            .child(
                div()
                    .pr_1()
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.accent)
                    .child("Design preview"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(design::tooltip(
                        on_activate(
                            toolbar_control(control("preview-previous", p, Button::Quiet))
                                .w(px(26.))
                                .px_0()
                                .child(icon("back", p.secondary, 14.)),
                            cx,
                            move |view, _, cx| {
                                if let Some(preview) = &view.preview {
                                    design_preview::select(
                                        view,
                                        (preview.index + total - 1) % total,
                                    );
                                }
                                cx.notify();
                            },
                        ),
                        "Previous scenario",
                        p,
                    ))
                    .child(
                        div()
                            .relative()
                            .child(on_activate(
                                toolbar_control(control("preview-picker", p, Button::Secondary))
                                    .w(px(186.))
                                    .justify_between()
                                    .child(design_preview::SCENARIOS[preview.index])
                                    .child(icon("down", p.muted, 13.)),
                                cx,
                                |view, _, cx| {
                                    if let Some(preview) = &mut view.preview {
                                        preview.menu = !preview.menu;
                                    }
                                    cx.notify();
                                },
                            ))
                            .when(preview.menu, |picker| {
                                picker.child(deferred(self.preview_scenarios(p, preview.index, cx)))
                            }),
                    )
                    .child(design::tooltip(
                        on_activate(
                            toolbar_control(control("preview-next", p, Button::Quiet))
                                .w(px(26.))
                                .px_0()
                                .child(icon("chevron", p.secondary, 14.)),
                            cx,
                            move |view, _, cx| {
                                if let Some(preview) = &view.preview {
                                    design_preview::select(view, (preview.index + 1) % total);
                                }
                                cx.notify();
                            },
                        ),
                        "Next scenario",
                        p,
                    )),
            )
            .child(
                div()
                    .w(px(46.))
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .text_size(px(11.))
                    .text_color(p.muted)
                    .text_center()
                    .child(format!("{} / {total}", preview.index + 1)),
            )
            .child(design::tooltip(
                toolbar_control(button(
                    "preview-theme",
                    theme,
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
                ))
                .w(px(56.)),
                "Preview appearance",
                p,
            ))
            .child(design::tooltip(
                toolbar_control(button(
                    "preview-replay",
                    "Replay",
                    p,
                    Button::Quiet,
                    cx,
                    |view, _, cx| view.replay_preview(cx),
                )),
                "Replay the selected transition",
                p,
            ))
            .child(design::tooltip(
                toolbar_control(button(
                    "preview-motion",
                    if preview.reduce_motion == Some(true) {
                        "Reduced"
                    } else {
                        "Motion"
                    },
                    p,
                    if preview.reduce_motion == Some(true) {
                        Button::Selected
                    } else {
                        Button::Quiet
                    },
                    cx,
                    |view, _, cx| {
                        if let Some(preview) = &mut view.preview {
                            preview.reduce_motion = Some(preview.reduce_motion != Some(true));
                            cx.notify();
                        }
                    },
                ))
                .w(px(67.)),
                "Toggle Reduce Motion for preview",
                p,
            ))
    }

    fn preview_scenarios(&self, p: Palette, selected: usize, cx: &Context<Self>) -> Div {
        div()
            .absolute()
            .bottom(px(32.))
            .left(px(-115.))
            .w(px(474.))
            .grid()
            .grid_cols(3)
            .gap_x_1()
            .p_1()
            .rounded(px(design::RADIUS))
            .border_1()
            .border_color(p.border)
            .bg(p.surface)
            .shadow_lg()
            .children(
                design_preview::SCENARIOS
                    .iter()
                    .enumerate()
                    .map(|(i, label)| {
                        toolbar_control(button(
                            ("preview-state", i),
                            *label,
                            p,
                            if i == selected {
                                Button::Selected
                            } else {
                                Button::Quiet
                            },
                            cx,
                            move |view, window, cx| {
                                window.focus(&view.focus);
                                design_preview::select(view, i);
                                cx.notify();
                            },
                        ))
                        .justify_start()
                        .text_left()
                    }),
            )
    }

    pub(super) fn preview_permission(
        &self,
        session: design_preview::Session,
        p: Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        use design_preview::Session::*;
        let (title, copy, color) = match session {
            Permission => (
                "Allow Screen Recording",
                "macOS needs your permission to share a display. You can receive without granting access.",
                p.warning,
            ),
            Granted => (
                "Screen Recording granted",
                "This Mac is ready to share a display.",
                p.success,
            ),
            Denied => (
                "Approval needed",
                "Turn on Local Display in Screen & System Audio Recording, then relaunch.",
                p.warning,
            ),
            _ => return div().into_any_element(),
        };
        panel(p)
            .child(status(title, color))
            .child(detail(copy, p))
            .child(
                button(
                    "preview-session-dismiss",
                    "Dismiss",
                    p,
                    Button::Secondary,
                    cx,
                    |view, _, cx| {
                        if let Some(preview) = &mut view.preview {
                            preview.session = None;
                        }
                        cx.notify();
                    },
                )
                .mr_auto(),
            )
            .into_any_element()
    }
}
