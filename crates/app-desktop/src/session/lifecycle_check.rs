//! Opt-in native regression. Use the signed development bundle with capture consent.

#[cfg(not(debug_assertions))]
use super::loopback_worker;
use super::{Request, SessionResult, window};
use display_platform_macos::{display_topology, receiver_view};
use display_protocol::SessionKind;
use gpui::{
    App, Application, AsyncApp, Bounds, Context, Window, WindowBounds, WindowOptions, div,
    prelude::*, px, size,
};
use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use tokio::sync::oneshot::{self, error::TryRecvError};

const TIMEOUT: Duration = Duration::from_secs(20);

struct Idle;
impl Render for Idle {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().p_4().child("Receiver lifecycle check")
    }
}

pub(super) fn run(cycles: u32, request: Request) -> SessionResult {
    if !(1..=100).contains(&cycles) || request.kind != SessionKind::Extend {
        return Err("the lifecycle check requires 1–100 extended-display cycles".into());
    }
    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(540.), px(390.)), cx);
        let idle = match cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| cx.new(|_| Idle),
        ) {
            Ok(window) => window.into(),
            Err(error) => failed(error.into()),
        };
        cx.activate(true);
        cx.spawn(async move |cx| {
            tracing::info!(pid = std::process::id(), "lifecycle baseline ready");
            cx.background_executor().timer(Duration::from_secs(4)).await;
            for cycle in 1..=cycles {
                if let Err(error) = verify_cycle(cx, idle, request, cycle).await {
                    failed(error);
                }
            }
            tracing::info!(cycles, "lifecycle cycles complete");
            cx.background_executor().timer(Duration::from_secs(8)).await;
            let _ = cx.update(|cx| cx.quit());
        })
        .detach();
    });
    Ok(())
}

async fn verify_cycle(
    cx: &mut AsyncApp,
    idle: gpui::AnyWindowHandle,
    request: Request,
    cycle: u32,
) -> SessionResult {
    let baseline = read_topology(cx).await?;
    let (paint_tx, paint_rx) = oneshot::channel();
    #[cfg(not(debug_assertions))]
    let worker = loopback_worker(request);
    #[cfg(debug_assertions)]
    let (worker, status) = {
        let (progress, status) = tokio::sync::watch::channel(super::HostProgress::Waiting);
        (
            super::loopback_worker_with_progress(request, Some(progress)),
            status,
        )
    };
    let (mut completion, stop) = cx.update(|cx| {
        window::open(cx, request, true, move |stop, state, paint| {
            let _ = paint_tx.send(paint.clone());
            worker(stop, state, paint)
        })
    })??;
    let result: SessionResult = async {
        let paint = paint_rx.await?;
        let until = Instant::now() + TIMEOUT;
        while paint.painted.load(Ordering::Relaxed) == 0 {
            if let Err(TryRecvError::Empty) = completion.try_recv() {
                check_deadline(until, "no desktop frames were painted")?;
                cx.background_executor()
                    .timer(Duration::from_millis(25))
                    .await;
            } else {
                return Err("the receiver stopped before its first desktop frame".into());
            }
        }
        let streaming = read_topology(cx).await?;
        let mut added = streaming
            .iter()
            .filter(|display| !baseline.iter().any(|existing| existing.id == display.id));
        let extended = added
            .next()
            .filter(|display| !display.main && display.mirrors.is_none() && added.next().is_none())
            .ok_or("Quartz did not report one independent extended display")?;
        tracing::info!(
            cycle,
            display_id = extended.id,
            x = extended.x,
            y = extended.y,
            width = extended.width,
            height = extended.height,
            "lifecycle Quartz arrangement"
        );
        tracing::info!(cycle, "lifecycle streaming");
        #[cfg(debug_assertions)]
        if let Some(directory) = std::env::var_os("LOCAL_DISPLAY_TRIAL_LAYOUT") {
            // Exercise real capture, pinned local media, desktop decode and
            // release without requiring a LAN receiver or touching trust.
            cx.background_executor()
                .spawn(async move { crate::desktop::probe_placement(status, [0; 32], directory) })
                .await?;
            let before = paint.painted.load(Ordering::Relaxed);
            let deadline = Instant::now() + Duration::from_secs(5);
            while paint.painted.load(Ordering::Relaxed) == before {
                check_deadline(
                    deadline,
                    "no new rendered scene after movement (requires a moving workload)",
                )?;
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
            }
            tracing::info!(cycle, "verified new scene after placement");
        }
        let dwell = if cycle == 1 {
            Duration::from_secs(4)
        } else {
            Duration::from_millis(350)
        };
        cx.background_executor().timer(dwell).await;
        let receiver = cx
            .update(|cx| {
                cx.windows()
                    .into_iter()
                    .find(|window| window.window_id() != idle.window_id())
            })?
            .ok_or("the streaming window closed early")?;
        let view = receiver.update(cx, |_, window, _| window::native_receiver_view(window))??;
        // SAFETY: The GPUI app just returned the receiver's view on the main thread.
        // The window is still open and there is no yield between getting it and closing.
        if !unsafe { receiver_view::request_close(view) } {
            return Err("the receiver has no native window to close".into());
        }
        let until = Instant::now() + TIMEOUT;
        loop {
            match completion.try_recv() {
                Ok(result) => break result?,
                Err(TryRecvError::Closed) => return Err("the receiver worker exited early".into()),
                Err(TryRecvError::Empty) => {
                    check_deadline(until, "the receiver worker did not stop after window close")?;
                    cx.background_executor()
                        .timer(Duration::from_millis(25))
                        .await;
                }
            }
        }
        if cx.update(|cx| cx.windows().len())? != 1 {
            return Err("the receiver window stayed open after disconnect".into());
        }
        if read_topology(cx)
            .await?
            .iter()
            .any(|entry| entry.id == extended.id)
        {
            return Err("Quartz still reports the released extended display".into());
        }
        tracing::info!(cycle, "lifecycle disconnected");
        cx.background_executor()
            .timer(Duration::from_millis(150))
            .await;
        Ok(())
    }
    .await;
    if result.is_err() {
        stop.send_replace(true);
    }
    result
}

async fn read_topology(cx: &AsyncApp) -> SessionResult<Vec<display_topology::Display>> {
    cx.background_executor()
        .spawn(async { display_topology::snapshot() })
        .await
        .ok_or_else(|| "could not read the Quartz display arrangement".into())
}

fn check_deadline(until: Instant, message: &'static str) -> SessionResult {
    if Instant::now() >= until {
        return Err(message.into());
    }
    Ok(())
}

fn failed(error: Box<dyn std::error::Error + Send + Sync>) -> ! {
    tracing::error!(%error, "lifecycle check failed");
    // AppKit's ordinary quit exits with status zero.
    std::process::exit(1);
}
