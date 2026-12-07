use super::*;

impl Desktop {
    pub(super) fn preview_controls(
        &self,
        p: Palette,
        preview: &design_preview::Preview,
        cx: &Context<Self>,
    ) -> Div {
        let total = design_preview::SCENARIOS.len();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .border_t_1()
            .border_color(p.border)
            .pt_3()
            .child(
                div()
                    .px_2()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.accent)
                    .child("Design preview"),
            )
            .when(preview.menu, |panel| {
                panel.child(
                    div()
                        .id("preview-scenarios")
                        .max_h(px(230.))
                        .overflow_y_scroll()
                        .rounded(px(design::RADIUS))
                        .border_1()
                        .border_color(p.border)
                        .bg(p.surface)
                        .p_1()
                        .children(design_preview::SCENARIOS.iter().enumerate().map(
                            |(i, label)| {
                                button(
                                    ("preview-state", i),
                                    *label,
                                    p,
                                    if i == preview.index {
                                        Button::Selected
                                    } else {
                                        Button::Quiet
                                    },
                                    cx,
                                    move |view, _, cx| {
                                        design_preview::select(view, i);
                                        cx.notify();
                                    },
                                )
                                .w_full()
                                .justify_start()
                                .text_left()
                                .px_2()
                            },
                        )),
                )
            })
            .child(on_activate(
                control("preview-picker", p, Button::Secondary)
                    .w_full()
                    .justify_between()
                    .child(
                        div()
                            .min_w_0()
                            .text_ellipsis()
                            .child(design_preview::SCENARIOS[preview.index]),
                    )
                    .child(icon("down", p.muted, 13.)),
                cx,
                |view, _, cx| {
                    if let Some(preview) = &mut view.preview {
                        preview.menu = !preview.menu;
                    }
                    cx.notify();
                },
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_1()
                    .child(on_activate(
                        control("preview-previous", p, Button::Quiet)
                            .px_2()
                            .child(icon("back", p.secondary, 14.)),
                        cx,
                        move |view, _, cx| {
                            if let Some(preview) = &view.preview {
                                design_preview::select(view, (preview.index + total - 1) % total);
                            }
                            cx.notify();
                        },
                    ))
                    .child(detail(format!("{} / {total}", preview.index + 1), p))
                    .child(on_activate(
                        control("preview-next", p, Button::Quiet).px_2().child(icon(
                            "chevron",
                            p.secondary,
                            14.,
                        )),
                        cx,
                        move |view, _, cx| {
                            if let Some(preview) = &view.preview {
                                design_preview::select(view, (preview.index + 1) % total);
                            }
                            cx.notify();
                        },
                    )),
            )
            .child(self.appearance_control(p, cx, true))
    }

    pub(super) fn preview_session(
        &self,
        session: design_preview::Session,
        p: Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        use design_preview::Session::*;
        let (title, copy, color) = match session {
            Connecting => (
                "Connecting to Studio PC",
                "Preparing the extended display.",
                p.accent,
            ),
            Extend => (
                "Studio PC",
                "Extended display · 1920 × 1080 · 60 Hz · Local network",
                p.success,
            ),
            Mirror => (
                "Studio PC",
                "Mirrored display · 1280 × 720 · 60 Hz · Local network",
                p.success,
            ),
            Interrupted => (
                "Connection interrupted",
                "Waiting for the receiver to return.",
                p.warning,
            ),
            Failed => (
                "Couldn’t connect",
                "The receiver is unavailable. Try again when it’s online.",
                p.error,
            ),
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
        };
        panel(p)
            .child(status(title, color))
            .child(detail(copy, p))
            .child(
                button(
                    "preview-session-dismiss",
                    if matches!(session, Extend | Mirror | Connecting | Interrupted) {
                        "Disconnect"
                    } else {
                        "Dismiss"
                    },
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
