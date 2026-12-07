use super::{
    Request, SessionResult,
    receive::{PaintMetrics, ViewSender, ViewState, note_paint},
};
use display_platform_macos::receiver_view;
use gpui::{
    App, Application, Bounds, Context, ObjectFit, TitlebarOptions, Window, WindowBounds,
    WindowOptions, black, canvas, div, prelude::*, px, size, white,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{cell::RefCell, ffi::c_void, ptr::NonNull, rc::Rc, sync::Arc, thread};
use tokio::sync::{oneshot, watch};

struct ReceiverView {
    source: watch::Receiver<ViewState>,
    paint: Arc<PaintMetrics>,
    same_clock: bool,
    stop: watch::Sender<bool>,
}

impl Drop for ReceiverView {
    fn drop(&mut self) {
        self.stop.send_replace(true);
    }
}

impl Render for ReceiverView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let base = div().size_full().bg(black());
        match &*self.source.borrow() {
            ViewState::Message(text) => base
                .flex()
                .justify_center()
                .items_center()
                .text_color(white())
                .child(text.clone())
                .into_any_element(),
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
                base.child(video.size_full())
                    .id("receiver")
                    .on_click(|event, window, _| {
                        if event.click_count() == 2 {
                            window.toggle_fullscreen();
                        }
                    })
                    .into_any_element()
            }
        }
    }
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
    let view_stop = stop_tx.clone();
    let worker_paint = paint.clone();
    let window = cx.open_window(options, |_, cx| {
        cx.new(|_| ReceiverView {
            source: state_rx,
            paint,
            same_clock,
            stop: view_stop,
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
            while updates.changed().await.is_ok() {
                if view.update(cx, |_, cx| cx.notify()).is_err() {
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
