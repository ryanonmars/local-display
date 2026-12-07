use super::{
    Request, SessionResult,
    receive::{PaintMetrics, ViewSender, ViewState, note_paint},
};
use gpui::{
    App, Application, Bounds, Context, ObjectFit, TitlebarOptions, Window, WindowBounds,
    WindowOptions, black, canvas, div, prelude::*, px, size, white,
};
use std::{sync::Arc, thread};
use tokio::sync::watch;

struct ReceiverView {
    source: watch::Receiver<ViewState>,
    paint: Arc<PaintMetrics>,
    same_clock: bool,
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

pub fn run(
    request: Request,
    same_clock: bool,
    worker: impl FnOnce(watch::Receiver<bool>, ViewSender, Arc<PaintMetrics>) -> SessionResult
    + Send
    + 'static,
) -> SessionResult {
    let (stop_tx, stop_rx) = watch::channel(false);
    let (state_tx, state_rx) = watch::channel(ViewState::Message("Connecting…".into()));
    let paint = Arc::new(PaintMetrics::default());
    let worker_paint = paint.clone();
    let worker = thread::Builder::new()
        .name("local-display-session".into())
        .spawn(move || {
            let result = worker(stop_rx, state_tx.clone(), worker_paint);
            if let Err(error) = &result {
                state_tx.send_replace(ViewState::Message(error.to_string()));
            }
            result
        })?;

    let stop_on_close = stop_tx.clone();
    let view_opened = std::rc::Rc::new(std::cell::Cell::new(false));
    let window_opened = view_opened.clone();
    Application::new().run(move |cx: &mut App| {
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
        let window = cx.open_window(options, |_, cx| {
            cx.new(|_| ReceiverView {
                source: state_rx,
                paint,
                same_clock,
            })
        });
        let Ok(window) = window else {
            tracing::error!("could not open receiver window");
            cx.quit();
            return;
        };
        window_opened.set(true);
        let _ = window.update(cx, |_, _, cx| {
            cx.spawn(async move |view, cx| {
                while updates.changed().await.is_ok() {
                    if view.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            })
            .detach();
        });
        cx.on_window_closed(move |cx| {
            stop_on_close.send_replace(true);
            cx.quit();
        })
        .detach();
        cx.activate(true);
    });
    stop_tx.send_replace(true);
    let result = worker.join().map_err(|_| "session worker panicked")?;
    if !view_opened.get() {
        return Err("no receiver window opened".into());
    }
    result
}
