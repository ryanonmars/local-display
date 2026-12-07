//! Deterministic receiver composition for the standalone design preview.

use super::{ReceiverStats, overlay, overlay_button};
use gpui::{AnyElement, div, prelude::*, px, rgb};

pub(crate) fn receiver_overlay_preview(show_stats: bool) -> AnyElement {
    let buttons = div()
        .flex()
        .items_center()
        .gap_1()
        .child(overlay_button(
            "preview-receiver-stats",
            if show_stats { "Hide stats" } else { "Stats" },
        ))
        .child(overlay_button("preview-receiver-fullscreen", "Fullscreen"))
        .child(overlay_button("preview-receiver-disconnect", "Disconnect"));
    div()
        .relative()
        .h(px(302.))
        .overflow_hidden()
        .rounded(px(12.))
        .bg(rgb(0x302a29))
        .child(
            div()
                .absolute()
                .left_5()
                .top_5()
                .rounded(px(6.))
                .px_2()
                .py_1()
                .bg(rgb(0x483b36))
                .text_size(px(11.))
                .text_color(rgb(0xf4e7dd))
                .child("Simulated receiver"),
        )
        .child(overlay(
            "Extended display",
            "1920 × 1080 · 60 Hz".into(),
            show_stats,
            Some(ReceiverStats {
                scene_fps: 59.4,
                bitrate_mbps: 8.1,
                rtt_ms: 3.2,
                decode_ms: Some(2.8),
                scene_ms: Some(5.4),
                dropped: 0,
            }),
            buttons.into_any_element(),
        ))
        .into_any_element()
}
