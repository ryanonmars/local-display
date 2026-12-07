use super::*;
use crate::desktop::choose;

impl Desktop {
    pub(super) fn pair_dialog(&self, p: Palette, cx: &Context<Self>) -> Div {
        let preview = self.preview.as_ref().map(|preview| preview.pair);
        let state = self
            .live
            .as_ref()
            .and_then(|live| live.pair_status.as_ref());
        let mut body = div().flex().flex_col().gap_4().child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(title("Add Device"))
                .child(detail(
                    "Open Add Device on the other computer to pair over your local network.",
                    p,
                )),
        );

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
        if let Some((name, code, answer)) = prompt {
            let yes = answer.clone();
            let has_code = code.is_some();
            let section = panel(p)
                .gap_4()
                .child(heading(if has_code {
                    "Compare pairing codes".into()
                } else {
                    format!("Pair with {name}?")
                }))
                .child(detail(
                    if has_code {
                        format!("Check that {name} shows the same eight digits.")
                    } else {
                        "Accept the request to see the pairing code.".into()
                    },
                    p,
                ))
                .when_some(code, |section, code| {
                    let (a, b) = code.split_at(4);
                    section.child(
                        div()
                            .bg(p.elevated)
                            .rounded(px(design::RADIUS))
                            .px_5()
                            .py_3()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_4()
                            .text_size(px(34.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(a.to_owned())
                            .child(b.to_owned()),
                    )
                })
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(button(
                            "decline-pairing",
                            if has_code { "Codes differ" } else { "Decline" },
                            p,
                            Button::Quiet,
                            cx,
                            move |view, _, cx| {
                                if let Some(answer) = &answer {
                                    if answer.send_if_modified(|value| choose(value, false))
                                        && let Some(live) = &mut view.live
                                    {
                                        live.pair_status = Some(pairing::Status::Waiting);
                                    }
                                } else if let Some(preview) = &mut view.preview {
                                    preview.pair = design_preview::Pair::Failed;
                                }
                                cx.notify();
                            },
                        ))
                        .child(button(
                            "accept-pairing",
                            if has_code { "Codes match" } else { "Continue" },
                            p,
                            Button::Primary,
                            cx,
                            move |view, _, cx| {
                                if let Some(answer) = &yes {
                                    if answer.send_if_modified(|value| choose(value, true))
                                        && let Some(live) = &mut view.live
                                    {
                                        live.pair_status = Some(pairing::Status::Confirming);
                                    }
                                } else if let Some(preview) = &mut view.preview {
                                    preview.pair = if has_code {
                                        design_preview::Pair::Paired
                                    } else {
                                        design_preview::Pair::Code
                                    };
                                }
                                cx.notify();
                            },
                        )),
                );
            return body.child(section);
        }
        if matches!(
            state,
            Some(pairing::Status::Waiting | pairing::Status::Confirming)
        ) {
            return body.child(
                panel(p)
                    .child(heading("Waiting for the other device"))
                    .child(detail("Keep Add Device open on both computers.", p))
                    .child(
                        button(
                            "cancel-pair",
                            "Cancel",
                            p,
                            Button::Secondary,
                            cx,
                            |view, window, cx| view.close_dialog(window, cx),
                        )
                        .mr_auto(),
                    ),
            );
        }
        if matches!(state, Some(pairing::Status::Paired(_)))
            || matches!(preview, Some(design_preview::Pair::Paired))
        {
            let name = match state {
                Some(pairing::Status::Paired(name)) => name.as_str(),
                _ => "Studio PC",
            };
            return body.child(
                panel(p)
                    .child(status("Device added", p.success))
                    .child(heading(format!("{name} is trusted")))
                    .child(detail(
                        "It will appear in Displays whenever it is available.",
                        p,
                    ))
                    .child(
                        button(
                            "pair-done",
                            "Done",
                            p,
                            Button::Primary,
                            cx,
                            |view, window, cx| view.close_dialog(window, cx),
                        )
                        .mr_auto(),
                    ),
            );
        }
        if let Some(pairing::Status::Failed(error) | pairing::Status::Unavailable(error)) = state {
            tracing::debug!(reason = %error, "pairing did not complete");
            let can_retry = self
                .live
                .as_ref()
                .is_some_and(|live| live.pairing.is_none());
            let message = if can_retry {
                "Pairing mode ended. Open it again on both computers."
            } else {
                "The request was declined, expired, or the device’s identity could not be verified. Select the device to try again."
            };
            body = body.child(design::notification(message, p.error, p));
            if can_retry {
                return body.child(
                    button(
                        "pair-again",
                        "Open pairing mode",
                        p,
                        Button::Secondary,
                        cx,
                        |view, _, cx| view.add_device(cx),
                    )
                    .mr_auto(),
                );
            }
        }
        if matches!(preview, Some(design_preview::Pair::Failed)) {
            body = body.child(design::notification(
                "The pairing codes differed. No trust was added.",
                p.error,
                p,
            ));
        }
        let live_candidates = self
            .live
            .as_ref()
            .and_then(|live| {
                live.pairing.as_ref().map(|(service, _)| {
                    live.nearby
                        .iter()
                        .filter(|peer| {
                            peer.fingerprint.is_some_and(|pin| {
                                pin != service.local_fingerprint && !self.trusted.contains_key(&pin)
                            }) && pairing::pairing_routes(peer).next().is_some()
                        })
                        .cloned()
                        .collect::<Vec<_>>()
                })
            })
            .unwrap_or_default();
        let demo = matches!(
            preview,
            Some(design_preview::Pair::Nearby | design_preview::Pair::Failed)
        );
        if live_candidates.is_empty() && !demo {
            body.child(panel(p).p_0().child(design::empty(
                "devices",
                "No devices ready to pair",
                "Keep this screen open on both computers.",
                p,
            )))
        } else {
            let mut list = panel(p).p_0().gap_0();
            for (index, peer) in live_candidates.into_iter().enumerate() {
                let row = self.device_row(&peer.name, Some(peer.os), "Ready to pair", p);
                list = list.child(row.child(button(
                    ("pair-with", index),
                    "Pair",
                    p,
                    Button::Secondary,
                    cx,
                    move |view, _, cx| view.begin_pairing(peer.clone(), cx),
                )));
            }
            if demo {
                list = list.child(
                    self.device_row(
                        "Studio PC",
                        Some(OperatingSystem::Windows),
                        "Ready to pair",
                        p,
                    )
                    .child(button(
                        "demo-pair",
                        "Pair",
                        p,
                        Button::Secondary,
                        cx,
                        |view, _, cx| {
                            if let Some(preview) = &mut view.preview {
                                preview.pair = design_preview::Pair::Code;
                            }
                            cx.notify();
                        },
                    )),
                );
            }
            body.child(list)
        }
    }
}
