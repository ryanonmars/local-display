mod overlay_preview;
pub(crate) use overlay_preview::receiver_overlay_preview;

use super::{
    Request, SessionResult,
    receive::{PaintMetrics, ReceiverStats, ViewSender, ViewState, note_paint},
};
use display_platform_macos::receiver_view;
use display_protocol::SessionKind;
use gpui::{
    Animation, AnimationExt, AnyElement, App, Application, Bounds, Context, FocusHandle,
    FontWeight, ObjectFit, TitlebarOptions, Window, WindowBounds, WindowOptions, black, canvas,
    div, prelude::*, px, rgb, rgba, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{cell::RefCell, ffi::c_void, ptr::NonNull, rc::Rc, sync::Arc, thread, time::Duration};
use tokio::sync::{oneshot, watch};

struct ReceiverView {
    source: watch::Receiver<ViewState>,
    paint: Arc<PaintMetrics>,
    same_clock: bool,
    stop: watch::Sender<bool>,
    request: Request,
    controls: Controls,
    focus: FocusHandle,
    first_control: FocusHandle,
    last_control: FocusHandle,
}

#[derive(Default)]
struct Controls {
    pointer: bool,
    keyboard: bool,
    stats: bool,
}

impl Controls {
    fn visible(&self) -> bool {
        self.pointer || self.keyboard || self.stats
    }

    fn move_pointer(&mut self, near_bottom: bool) -> bool {
        let previous = self.visible();
        self.pointer = near_bottom;
        previous != self.visible()
    }

    fn toggle_statistics(&mut self) {
        self.stats = !self.stats;
    }

    fn dismiss(&mut self) {
        *self = Self::default();
    }
}

impl Drop for ReceiverView {
    fn drop(&mut self) {
        self.stop.send_replace(true);
    }
}

impl Render for ReceiverView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let base = div()
            .id("receiver")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .bg(black())
            .text_color(rgb(0xf3f5ff))
            .on_mouse_move(
                cx.listener(|view, event: &gpui::MouseMoveEvent, window, cx| {
                    let near_bottom = event.position.y >= window.viewport_size().height - px(76.);
                    if view.controls.move_pointer(near_bottom) {
                        if !view.controls.visible() {
                            view.focus.focus(window);
                        }
                        cx.notify();
                    }
                }),
            )
            .on_hover(cx.listener(|view, hovered: &bool, window, cx| {
                if !hovered && view.controls.move_pointer(false) {
                    view.focus.focus(window);
                    cx.notify();
                }
            }))
            .on_click(cx.listener(|view, event: &gpui::ClickEvent, window, cx| {
                if event.click_count() == 2 {
                    window.toggle_fullscreen();
                } else if view.controls.keyboard {
                    view.controls.keyboard = false;
                    view.focus.focus(window);
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, window, cx| {
                let modifiers = event.keystroke.modifiers;
                if event.is_held
                    || modifiers.control
                    || modifiers.alt
                    || modifiers.platform
                    || modifiers.function
                {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "escape" if window.is_fullscreen() => window.toggle_fullscreen(),
                    "escape" => {
                        view.controls.dismiss();
                        view.focus.focus(window);
                    }
                    "f" => window.toggle_fullscreen(),
                    "i" => view.controls.toggle_statistics(),
                    "tab" => {
                        let visible = view.controls.visible();
                        view.controls.keyboard = true;
                        let backwards = modifiers.shift;
                        match (visible, backwards) {
                            (true, true) => window.focus_prev(),
                            (true, false) => window.focus_next(),
                            (false, true) => view.last_control.focus(window),
                            (false, false) => view.first_control.focus(window),
                        }
                    }
                    _ => return,
                }
                cx.stop_propagation();
                cx.notify();
            }));

        let (video, has_frame) = match &*self.source.borrow() {
            ViewState::Message(text) => (
                div()
                    .size_full()
                    .flex()
                    .justify_center()
                    .items_center()
                    .px_5()
                    .text_center()
                    .text_sm()
                    .child(text.clone())
                    .into_any_element(),
                false,
            ),
            ViewState::Frame(picture) => {
                let picture = picture.clone();
                let paint = self.paint.clone();
                let same_clock = self.same_clock;
                let video = canvas(
                    |_, _, _| (),
                    move |bounds, (), window, _| {
                        let frame = &picture.buffer;
                        let dimensions = size(frame.get_width().into(), frame.get_height().into());
                        window.paint_surface(
                            ObjectFit::Contain.get_bounds(bounds, dimensions),
                            frame.clone(),
                        );
                        note_paint(&paint, &picture, same_clock);
                    },
                );
                (video.size_full().into_any_element(), true)
            }
        };
        base.child(video)
            .when(self.controls.visible() || !has_frame, |base| {
                let buttons = div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        overlay_button(
                            "receiver-stats",
                            if self.controls.stats {
                                "Hide stats"
                            } else {
                                "Stats"
                            },
                        )
                        .track_focus(&self.first_control)
                        .on_click(cx.listener(|view, _, _, cx| {
                            cx.stop_propagation();
                            view.controls.toggle_statistics();
                            cx.notify();
                        })),
                    )
                    .child(
                        overlay_button(
                            "receiver-fullscreen",
                            if window.is_fullscreen() {
                                "Windowed"
                            } else {
                                "Fullscreen"
                            },
                        )
                        .on_click(|_, window, cx| {
                            cx.stop_propagation();
                            window.toggle_fullscreen();
                        }),
                    )
                    .child(
                        overlay_button("receiver-disconnect", "Disconnect")
                            .track_focus(&self.last_control)
                            .on_click(cx.listener(|view, _, window, cx| {
                                cx.stop_propagation();
                                view.stop.send_replace(true);
                                window.defer(cx, |window, _| {
                                    if let Ok(view) = native_receiver_view(window) {
                                        // SAFETY: GPUI supplies the live view on AppKit's main thread.
                                        unsafe { receiver_view::request_close(view) };
                                    }
                                });
                            })),
                    );
                base.child(
                    overlay(
                        if self.request.kind == SessionKind::Extend {
                            "Extended display"
                        } else {
                            "Mirrored display"
                        },
                        format!(
                            "{} × {} · {} Hz",
                            self.request.mode.width,
                            self.request.mode.height,
                            self.request.mode.refresh_millihertz / 1000
                        ),
                        self.controls.stats,
                        *self.paint.stats.borrow(),
                        buttons.into_any_element(),
                    )
                    .with_animation(
                        "receiver-controls-reveal",
                        Animation::new(Duration::from_millis(130)),
                        |element, value| element.opacity(value),
                    ),
                )
            })
    }
}

fn overlay_button(id: &'static str, label: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .tab_index(0)
        .cursor_pointer()
        .rounded(px(6.))
        .px_2()
        .py_1()
        .border_1()
        .border_color(rgba(0x00000000))
        .bg(rgb(0x2b2d32))
        .text_size(px(12.))
        .hover(|style| style.bg(rgb(0x373940)))
        .active(|style| style.bg(rgb(0x43454c)))
        .focus(|style| style.border_color(rgb(0xf2ae89)))
        .child(label)
}

fn overlay(
    mode: &'static str,
    resolution: String,
    show_stats: bool,
    stats: Option<ReceiverStats>,
    buttons: AnyElement,
) -> gpui::Div {
    let details = match stats.filter(|_| show_stats) {
        Some(stats) => [
            ("Scene rate", format!("{:.1} fps", stats.scene_fps)),
            ("Video bitrate", format!("{:.1} Mbps", stats.bitrate_mbps)),
            ("QUIC RTT", format!("{:.1} ms", stats.rtt_ms)),
            (
                "Decode",
                stats
                    .decode_ms
                    .map_or_else(|| "—".into(), |ms| format!("{ms:.1} ms")),
            ),
            (
                "Decode to scene",
                stats
                    .scene_ms
                    .map_or_else(|| "—".into(), |ms| format!("{ms:.1} ms")),
            ),
            ("Skipped frames", format!("{}", stats.dropped)),
        ]
        .into_iter()
        .map(|(label, value)| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(div().text_color(rgb(0xb9bfd1)).child(label))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(value))
        })
        .collect::<Vec<_>>(),
        None => Vec::new(),
    };
    div()
        .absolute()
        .left_3()
        .right_3()
        .bottom_3()
        .flex()
        .justify_center()
        .text_color(rgb(0xf3f5ff))
        .child(
            div()
                .min_w_0()
                .max_w_full()
                .flex()
                .flex_col()
                .rounded(px(12.))
                .border_1()
                .border_color(rgb(0x3c3d42))
                .bg(rgb(0x1a1c20))
                .when(show_stats, |content| {
                    content.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_x_3()
                            .gap_y_1()
                            .px_3()
                            .py_2()
                            .border_b_1()
                            .border_color(rgb(0x3c3d42))
                            .text_size(px(11.))
                            .when(stats.is_none(), |row| {
                                row.child("Waiting for a performance sample…")
                            })
                            .children(details)
                            .when(stats.is_some(), |row| {
                                row.child(
                                    div()
                                        .text_color(rgb(0xb9bfd1))
                                        .child("VideoToolbox hardware decode"),
                                )
                            }),
                    )
                })
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .mr_3()
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(mode),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(rgb(0xb9bfd1))
                                        .child(resolution),
                                ),
                        )
                        .child(buttons),
                ),
        )
}

pub type Completion = oneshot::Receiver<SessionResult>;

pub(super) fn native_receiver_view(window: &Window) -> SessionResult<NonNull<c_void>> {
    let handle = HasWindowHandle::window_handle(window)
        .map_err(|error| format!("could not get the receiver's native window handle: {error}"))?;
    match handle.as_raw() {
        RawWindowHandle::AppKit(handle) => Ok(handle.ns_view),
        _ => Err("receiver window has no native AppKit view".into()),
    }
}

pub fn open(
    cx: &mut App,
    request: Request,
    same_clock: bool,
    worker: impl FnOnce(watch::Receiver<bool>, ViewSender, Arc<PaintMetrics>) -> SessionResult
    + Send
    + 'static,
) -> SessionResult<(Completion, watch::Sender<bool>)> {
    let (stop_tx, stop_rx) = watch::channel(false);
    let (state_tx, state_rx) = watch::channel(ViewState::Message("Connecting…".into()));
    let paint = Arc::new(PaintMetrics::default());
    let display_id = cx.primary_display().map(|display| display.id());
    let bounds = Bounds::centered(display_id, size(px(960.), px(540.)), cx);
    let title = format!(
        "Local Display · {} × {}",
        request.mode.width, request.mode.height
    );
    let options = WindowOptions {
        display_id,
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some(title.into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut updates = state_rx.clone();
    let mut stats_updates = paint.stats.subscribe();
    let view_stop = stop_tx.clone();
    let worker_paint = paint.clone();
    let window = cx.open_window(options, |window, cx| {
        cx.new(|cx| {
            let focus = cx.focus_handle();
            focus.focus(window);
            ReceiverView {
                source: state_rx,
                paint,
                same_clock,
                stop: view_stop,
                request,
                controls: Controls::default(),
                focus,
                first_control: cx.focus_handle().tab_index(0).tab_stop(true),
                last_control: cx.focus_handle().tab_index(0).tab_stop(true),
            }
        })
    })?;
    let detach_on_close = window.update(cx, |_, window, _| -> SessionResult {
        let view = native_receiver_view(window)?;
        // SAFETY: GPUI supplies its live AppKit view on the main thread.
        if unsafe { receiver_view::detach_on_close(view) } {
            Ok(())
        } else {
            Err("receiver view has no AppKit window".into())
        }
    })?;
    if let Err(error) = detach_on_close {
        let _ = window.update(cx, |_, window, _| window.remove_window());
        return Err(error);
    }

    let (finished, completion) = oneshot::channel();
    let launched = thread::Builder::new()
        .name("local-display-session".into())
        .spawn(move || {
            let result = worker(stop_rx, state_tx.clone(), worker_paint);
            match &result {
                Ok(()) => {
                    state_tx.send_replace(ViewState::Message("Display session ended.".into()))
                }
                Err(error) => state_tx.send_replace(ViewState::Message(error.to_string())),
            };
            let _ = finished.send(result);
        });
    if let Err(error) = launched {
        let _ = window.update(cx, |_, window, _| window.remove_window());
        return Err(error.into());
    }

    window.update(cx, |_, _, cx| {
        cx.spawn(async move |view, cx| {
            loop {
                let stats_only = tokio::select! {
                    result = updates.changed() => { if result.is_err() { break; } false }
                    result = stats_updates.changed() => { if result.is_err() { break; } true }
                };
                if view
                    .update(cx, |view, cx| {
                        if !stats_only || view.controls.stats {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    })?;
    Ok((completion, stop_tx))
}

pub fn run(
    request: Request,
    same_clock: bool,
    worker: impl FnOnce(watch::Receiver<bool>, ViewSender, Arc<PaintMetrics>) -> SessionResult
    + Send
    + 'static,
) -> SessionResult {
    let session = Rc::new(RefCell::new(None));
    let outcome = session.clone();
    Application::new().run(
        move |cx: &mut App| match open(cx, request, same_clock, worker) {
            Ok((done, stop)) => {
                let closed_outcome = outcome.clone();
                cx.on_window_closed(move |cx| {
                    stop.send_replace(true);
                    if closed_outcome.borrow().is_some() {
                        cx.quit();
                    }
                })
                .detach();
                cx.spawn(async move |cx| {
                    let result = done
                        .await
                        .unwrap_or_else(|_| Err("session worker panicked".into()));
                    if let Err(error) = &result {
                        tracing::error!(%error, "receiver session ended with an error");
                    }
                    outcome.replace(Some(result));
                    let _ = cx.update(|cx| {
                        if cx.windows().is_empty() {
                            cx.quit();
                        }
                    });
                })
                .detach();
                cx.activate(true);
            }
            Err(error) => {
                tracing::error!(%error, "could not open receiver window");
                outcome.replace(Some(Err(error)));
                cx.quit();
            }
        },
    );
    session
        .take()
        .ok_or("Receiver stopped before its session ended")?
}

#[cfg(test)]
mod tests {
    use super::Controls;

    #[test]
    fn receiver_controls_open_at_the_edge_and_hide_when_the_pointer_leaves() {
        let mut controls = Controls::default();
        assert!(!controls.visible());
        assert!(controls.move_pointer(true));
        assert!(controls.visible());
        assert!(!controls.move_pointer(true));
        assert!(controls.move_pointer(false));
        assert!(!controls.visible());
    }

    #[test]
    fn receiver_statistics_remain_visible_until_dismissed() {
        let mut controls = Controls::default();
        controls.move_pointer(true);
        controls.toggle_statistics();
        controls.move_pointer(false);
        assert!(controls.visible());
        controls.dismiss();
        assert!(!controls.visible());
        assert!(!controls.stats);
    }
}
