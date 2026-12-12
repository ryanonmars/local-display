use super::super::motion::{self, Phase};
use super::*;
use crate::desktop::choose;
use display_discovery::NearbyDevice;

#[derive(Clone, Copy)]
enum Candidate<'a> {
    Live(Pin, &'a NearbyDevice),
    Preview,
}

impl Candidate<'_> {
    fn pin(self) -> Pin {
        match self {
            Self::Live(pin, _) => pin,
            Self::Preview => design_preview::STUDIO,
        }
    }
}

fn pairing_summary(
    label: impl Into<gpui::SharedString>,
    copy: impl Into<gpui::SharedString>,
    p: Palette,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(heading(label).text_ellipsis())
        .child(detail(copy, p))
}

fn code_display(first: &str, second: &str, p: Palette) -> Div {
    div()
        .h(px(56.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .gap_4()
        .rounded(px(design::RADIUS))
        .bg(p.tint)
        .text_color(p.accent)
        .text_size(px(32.))
        .line_height(px(40.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(first.to_owned())
        .child(second.to_owned())
}

impl Desktop {
    pub(super) fn pair_dialog(&self, p: Palette, cx: &Context<Self>, motion_enabled: bool) -> Div {
        let preview = self.preview.as_ref().map(|preview| preview.pair);
        let state = self
            .live
            .as_ref()
            .and_then(|live| live.pair_status.as_ref());
        let failure = match state {
            Some(pairing::Status::Failed(error)) => Some((error, false)),
            Some(pairing::Status::Unavailable(error)) => Some((error, true)),
            _ => None,
        };

        let close = |label, style| {
            button("close-pairing", label, p, style, cx, |view, window, cx| {
                if let Some(preview) = &view.preview
                    && matches!(preview.pair, design_preview::Pair::Paired)
                {
                    view.page = Page::Displays;
                }
                view.close_dialog(window, cx);
            })
        };
        let prompt = match state {
            Some(pairing::Status::Prompt { name, code, answer }) => {
                Some((name.as_str(), code.as_deref(), Some(answer.clone())))
            }
            _ if matches!(
                preview,
                Some(design_preview::Pair::Incoming | design_preview::Pair::Code)
            ) =>
            {
                Some((
                    "Studio PC",
                    matches!(preview, Some(design_preview::Pair::Code)).then_some("49307162"),
                    None,
                ))
            }
            _ => None,
        };
        let candidate = self.pair_candidate.and_then(|pin| {
            self.live
                .as_ref()?
                .nearby
                .iter()
                .find(|peer| peer.fingerprint == Some(pin))
        });
        let remote_name = prompt
            .as_ref()
            .map(|(name, _, _)| *name)
            .or_else(|| match state {
                Some(pairing::Status::Paired(name)) => Some(name.as_str()),
                _ => candidate.map(|peer| peer.name.as_str()),
            })
            .or_else(|| {
                matches!(
                    preview,
                    Some(
                        design_preview::Pair::Nearby
                            | design_preview::Pair::Confirming
                            | design_preview::Pair::Paired
                            | design_preview::Pair::Failed
                    )
                )
                .then_some("Studio PC")
            });
        let remote_art = if preview.is_some() && remote_name.is_some()
            || candidate.is_some_and(|peer| peer.os == OperatingSystem::Windows)
        {
            motion::Computer::Monitor
        } else {
            motion::Computer::Display
        };

        let actions = div().flex().justify_end().items_center().gap_2();
        let (phase, content, actions) = if let Some((name, code, answer)) = prompt {
            let comparison = code.is_some();
            let response = |approved| {
                let answer = answer.clone();
                move |view: &mut Desktop, _: &mut Window, cx: &mut Context<Self>| {
                    if let Some(answer) = &answer {
                        if answer.send_if_modified(|value| choose(value, approved))
                            && let Some(live) = &mut view.live
                        {
                            live.pair_status = Some(if approved && comparison {
                                pairing::Status::Confirming
                            } else {
                                pairing::Status::Waiting
                            });
                        }
                    } else if let Some(preview) = &mut view.preview {
                        preview.pair = match (approved, comparison) {
                            (true, true) => design_preview::Pair::Confirming,
                            (true, false) => design_preview::Pair::Code,
                            (false, _) => design_preview::Pair::Failed,
                        };
                        if approved && comparison {
                            preview.playback = preview.playback.wrapping_add(1);
                            let playback = preview.playback;
                            cx.spawn(async move |view, cx| {
                                cx.background_executor()
                                    .timer(std::time::Duration::from_millis(1100))
                                    .await;
                                let _ = view.update(cx, |view, cx| {
                                    if view.dialog == Some(Dialog::Add)
                                        && let Some(preview) = &mut view.preview
                                        && preview.playback == playback
                                        && matches!(preview.pair, design_preview::Pair::Confirming)
                                    {
                                        preview.pair = design_preview::Pair::Paired;
                                        cx.notify();
                                    }
                                });
                            })
                            .detach();
                        }
                    }
                    cx.notify();
                }
            };
            let buttons = |actions: Div| {
                actions
                    .child(button(
                        "decline-pairing",
                        if comparison {
                            "Codes differ"
                        } else {
                            "Decline"
                        },
                        p,
                        Button::Secondary,
                        cx,
                        response(false),
                    ))
                    .child(button(
                        "accept-pairing",
                        if comparison {
                            "Codes match"
                        } else {
                            "Continue"
                        },
                        p,
                        Button::Primary,
                        cx,
                        response(true),
                    ))
            };
            match code {
                Some(code) if code.len() == 8 && code.bytes().all(|byte| byte.is_ascii_digit()) => {
                    let (first, second) = code.split_at(4);
                    (
                        Phase::Pairing,
                        pairing_summary(
                            "Compare pairing codes",
                            format!("Check that {name} shows the same eight digits."),
                            p,
                        )
                        .gap_2()
                        .child(code_display(first, second, p)),
                        buttons(actions),
                    )
                }
                Some(_) => (
                    Phase::Failed,
                    pairing_summary(
                        "Pairing code unavailable",
                        "Close pairing and try again.",
                        p,
                    ),
                    actions.child(close("Close", Button::Secondary)),
                ),
                None => (
                    Phase::Pairing,
                    pairing_summary(
                        "Incoming pairing request",
                        format!("{name} wants to pair. Continue to compare codes."),
                        p,
                    ),
                    buttons(actions),
                ),
            }
        } else if matches!(
            state,
            Some(pairing::Status::Waiting | pairing::Status::Confirming)
        ) || matches!(preview, Some(design_preview::Pair::Confirming))
        {
            let (label, copy) = if matches!(state, Some(pairing::Status::Confirming))
                || matches!(preview, Some(design_preview::Pair::Confirming))
            {
                (
                    "Waiting for confirmation",
                    "Confirm the matching code on the other computer.",
                )
            } else {
                (
                    "Preparing pairing",
                    "Keep Add Device open on both computers.",
                )
            };
            (
                Phase::Pairing,
                pairing_summary(label, copy, p),
                actions.child(close("Cancel", Button::Secondary)),
            )
        } else if matches!(state, Some(pairing::Status::Paired(_)))
            || matches!(preview, Some(design_preview::Pair::Paired))
        {
            let name = match state {
                Some(pairing::Status::Paired(name)) => name.as_str(),
                _ => "Studio PC",
            };
            (
                Phase::Paired,
                pairing_summary(
                    format!("{name} is trusted"),
                    "It will appear in Displays whenever it is available.",
                    p,
                ),
                actions.child(close("Done", Button::Primary)),
            )
        } else if self.network_blocked() {
            let actions = actions.child(close("Cancel", Button::Secondary));
            #[cfg(target_os = "macos")]
            let actions = actions.child(button(
                "pair-network-settings",
                "Privacy & security",
                p,
                Button::Primary,
                cx,
                Self::network_settings,
            ));
            (
                Phase::Failed,
                pairing_summary(
                    "Local network access blocked",
                    "Allow Local Display in System Settings → Privacy & Security → Local Network, then reopen Add Device.",
                    p,
                ),
                actions,
            )
        } else if matches!(preview, Some(design_preview::Pair::Expired))
            || failure.is_some_and(|(_, unavailable)| {
                unavailable
                    || self
                        .live
                        .as_ref()
                        .is_some_and(|live| live.pairing.is_none())
            })
        {
            let label = match failure {
                Some((_, true)) => "Pairing unavailable",
                Some((error, false)) if !error.starts_with("Pairing mode expired") => {
                    "Pairing mode ended"
                }
                _ => "Pairing mode expired",
            };
            (
                Phase::Failed,
                pairing_summary(
                    label,
                    "Open pairing mode again on both computers to retry.",
                    p,
                ),
                actions
                    .child(close("Close", Button::Secondary))
                    .child(button(
                        "pair-again",
                        "Open pairing mode",
                        p,
                        Button::Primary,
                        cx,
                        |view, _, cx| view.add_device(cx),
                    )),
            )
        } else {
            let failed = failure.is_some() || matches!(preview, Some(design_preview::Pair::Failed));
            let content = if failed {
                pairing_summary(
                    "Pairing didn’t complete",
                    if self.preview.is_some() {
                        "The codes differed. Choose a device to try again."
                    } else {
                        "The request was declined, expired, or could not be verified."
                    },
                    p,
                )
                .gap_2()
            } else {
                div().flex().flex_col()
            };
            let (candidates, selected) = self.pair_candidates(p, cx);
            let actions = actions.child(close("Cancel", Button::Secondary));
            let actions = match selected {
                Some(candidate) => {
                    let peer = match candidate {
                        Candidate::Live(_, peer) => Some(peer.clone()),
                        Candidate::Preview => None,
                    };
                    actions.child(button(
                        "pair-selected",
                        "Pair",
                        p,
                        Button::Primary,
                        cx,
                        move |view, _, cx| {
                            if let Some(peer) = &peer {
                                view.pair_candidate = peer.fingerprint;
                                view.begin_pairing(peer.clone(), cx);
                            } else if let Some(preview) = &mut view.preview {
                                preview.pair = design_preview::Pair::Code;
                                cx.notify();
                            }
                        },
                    ))
                }
                None => actions,
            };
            (
                if failed { Phase::Failed } else { Phase::Idle },
                content.child(candidates),
                actions,
            )
        };

        let caption = |name: &str| {
            detail(name.to_owned(), p)
                .w(px(110.))
                .text_center()
                .truncate()
        };
        div()
            .flex()
            .flex_col()
            .gap(px(9.))
            .child(title("Add Device"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(motion::illustrated_link(
                        p,
                        phase,
                        motion_enabled,
                        "pairing-link",
                        remote_art,
                        false,
                    ))
                    .child(
                        div()
                            .w(px(282.))
                            .flex()
                            .justify_between()
                            .child(caption("This computer"))
                            .child(caption(remote_name.unwrap_or("Other computer"))),
                    ),
            )
            .child(
                div()
                    .id("pairing-body")
                    .h(px(112.))
                    .overflow_y_scroll()
                    .child(content),
            )
            .child(actions.pt_2().border_t_1().border_color(gpui::Rgba {
                a: 0.60,
                ..p.border
            }))
    }

    fn pair_candidates(&self, p: Palette, cx: &Context<Self>) -> (Div, Option<Candidate<'_>>) {
        let mut candidates = Vec::new();
        if let Some(live) = &self.live
            && let Some((service, _)) = &live.pairing
        {
            candidates.extend(
                live.nearby
                    .iter()
                    .filter_map(|peer| peer.fingerprint.map(|pin| (peer, pin)))
                    .filter(|(peer, pin)| {
                        *pin != service.local_fingerprint
                            && !self.trusted.contains_key(pin)
                            && pairing::pairing_routes(peer).next().is_some()
                    })
                    .map(|(peer, pin)| Candidate::Live(pin, peer)),
            );
        }
        if self.preview.as_ref().is_some_and(|preview| {
            matches!(
                preview.pair,
                design_preview::Pair::Nearby | design_preview::Pair::Failed
            )
        }) {
            candidates.push(Candidate::Preview);
        }

        if candidates.is_empty() {
            return (
                pairing_summary(
                    "No devices ready to pair",
                    "Open Add Device on the other computer. Nearby devices appear here automatically.",
                    p,
                ),
                None,
            );
        }

        let selected = self
            .pair_candidate
            .or_else(|| (candidates.len() == 1).then(|| candidates[0].pin()));
        let selection = candidates
            .iter()
            .copied()
            .find(|candidate| Some(candidate.pin()) == selected);
        let rows = candidates.into_iter().map(|candidate| {
            let pin = candidate.pin();
            let is_selected = selected == Some(pin);
            let (name, os) = match candidate {
                Candidate::Live(_, peer) => (peer.name.as_str(), peer.os),
                Candidate::Preview => ("Studio PC", OperatingSystem::Windows),
            };
            let id = gpui::SharedString::from(format!("pair-with-{pin:02x?}"));
            let row = self
                .device_row(name, Some(os), "Ready to pair", p)
                .id(id)
                .tab_index(0)
                .focusable()
                .rounded(px(design::RADIUS))
                .cursor_pointer()
                .border_1()
                .border_color(p.surface)
                .hover(move |style| style.bg(p.hover))
                .focus(move |style| style.border_color(p.accent))
                .when(is_selected, |row| row.child(status("Selected", p.accent)));
            div().child(on_activate(row, cx, move |view, _, cx| {
                view.pair_candidate = Some(pin);
                cx.notify();
            }))
        });
        (
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(heading("Nearby devices"))
                .child(design::grouped_surface(rows, p)),
            selection,
        )
    }
}
