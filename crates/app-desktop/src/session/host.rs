use super::{HostProgress, SessionResult, wait_for_stop};
use display_platform_macos::{
    stream::{Capture, CaptureConfig, main_display_id},
    virtual_display::{VirtualDisplay, VirtualDisplayError},
};
use display_protocol::{
    Codec, Control, DisplayMode, RejectReason, SessionKind, read_control, write_control,
};
use display_transport::{
    PairedEndpoint, PeerConnection, SendStream, TransportError,
    video::{VideoFrame, write_frame},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::timeout,
};

const CAPTURE_POLL: Duration = Duration::from_millis(100);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(3);
const START_TIMEOUT: Duration = Duration::from_secs(20);
const VIDEO_TIMEOUT: Duration = Duration::from_secs(2);

pub async fn serve(
    endpoint: PairedEndpoint,
    stop: watch::Receiver<bool>,
    allowed: SessionKind,
    local: bool,
) -> SessionResult {
    serve_with_progress(endpoint, stop, allowed, local, None).await
}

pub async fn serve_with_progress(
    endpoint: PairedEndpoint,
    mut stop: watch::Receiver<bool>,
    allowed: SessionKind,
    local: bool,
    progress: Option<&watch::Sender<HostProgress>>,
) -> SessionResult {
    tracing::info!(address = %endpoint.local_addr()?, "host is ready for its paired receiver");
    loop {
        let connection = tokio::select! {
            biased;
            _ = wait_for_stop(&mut stop) => return Ok(()),
            incoming = endpoint.accept() => match incoming {
                Ok(connection) => connection,
                Err(TransportError::Timeout(_)) => continue,
                Err(TransportError::Closed) => return Err("host endpoint closed".into()),
                Err(error) => {
                    tracing::debug!(%error, "connection was not admitted");
                    continue;
                }
            },
        };
        let result = serve_session(&connection, &mut stop, allowed, local, progress).await;
        connection.close();
        if let Some(progress) = progress
            && !*stop.borrow()
            && matches!(
                *progress.borrow(),
                HostProgress::Active { .. } | HostProgress::Starting
            )
        {
            progress.send_replace(HostProgress::Interrupted);
        }
        if let Err(error) = result {
            if error.downcast_ref::<VirtualDisplayError>()
                == Some(&VirtualDisplayError::CleanupTimeout)
            {
                return Err(error);
            }
            tracing::warn!(%error, "host session ended");
        }
    }
}

async fn serve_session(
    connection: &PeerConnection,
    stop: &mut watch::Receiver<bool>,
    allowed: SessionKind,
    local: bool,
    progress: Option<&watch::Sender<HostProgress>>,
) -> SessionResult {
    let (mut control_out, mut control_in) = tokio::select! {
        _ = wait_for_stop(stop) => return Ok(()),
        result = connection.accept_control() => result?,
    };
    let request = tokio::select! {
        _ = wait_for_stop(stop) => return Ok(()),
        result = timeout(CONTROL_TIMEOUT, read_control(&mut control_in)) => result??,
    };
    let Control::Start {
        kind,
        mode,
        codec: Codec::H264,
    } = request
    else {
        return finish_control(
            &mut control_out,
            &Control::Rejected {
                reason: RejectReason::Unsupported,
            },
        )
        .await;
    };
    if let Err(reason) = check_start(kind, mode, allowed, local) {
        return finish_control(&mut control_out, &Control::Rejected { reason }).await;
    }
    if let Some(progress) = progress {
        progress.send_replace(HostProgress::Starting);
    }
    let (mut capture, ready) = CaptureWorker::new(kind, mode, local)?;
    // Keep the media stream open through native cleanup, so a graceful stop is
    // visible on the control stream before the receiver sees the media end.
    let mut media = None;
    let media_result = async {
        let result = tokio::select! {
            _ = wait_for_stop(stop) => return Ok(false),
            _ = connection.closed() => return Ok(false),
            result = timeout(START_TIMEOUT, ready) => result??,
        };
        let display_id = match result {
            Ok(display_id) => display_id,
            Err(error) => {
                tracing::warn!(%error, "could not start native capture");
                finish_control(
                    &mut control_out,
                    &Control::Rejected {
                        reason: RejectReason::PlatformFailure,
                    },
                )
                .await?;
                return Ok(false);
            }
        };
        tracing::info!(display_id, ?kind, ?mode, "capturing desktop display");
        timeout(
            CONTROL_TIMEOUT,
            write_control(&mut control_out, &Control::Started { mode }),
        )
        .await??;
        let video = media.insert(connection.open_video().await?);
        if let Some(progress) = progress {
            progress.send_replace(HostProgress::Active { kind, mode, display_id });
        }
        let keyframe = capture.keyframe.clone();
        let controls = async {
            loop {
                match read_control(&mut control_in).await? {
                    Control::Stop {} => {
                        return Ok::<(), Box<dyn std::error::Error + Send + Sync>>(());
                    }
                    Control::RequestKeyframe {} => keyframe.store(true, Ordering::Release),
                    _ => return Err("unexpected control message in running session".into()),
                }
            }
        };
        let transmission = async {
            while let Some(frame) = capture.frames.recv().await {
                timeout(VIDEO_TIMEOUT, write_frame(video, &frame)).await??;
            }
            Err::<(), Box<dyn std::error::Error + Send + Sync>>("capture stopped".into())
        };
        let graceful = tokio::select! {
            biased;
            _ = wait_for_stop(stop) => true,
            result = controls => { result?; true },
            _ = connection.closed() => false,
            result = transmission => { result?; false },
            _ = report_network(connection) => unreachable!("network reporting runs until cancellation"),
        };
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(graceful)
    }
    .await;
    capture.shutdown().await?;
    if media_result? {
        finish_control(&mut control_out, &Control::Stopped {}).await?;
    }
    Ok(())
}

async fn report_network(connection: &PeerConnection) {
    let mut reports = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(5),
        Duration::from_secs(5),
    );
    reports.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut previous = connection.path_metrics();
    loop {
        reports.tick().await;
        let path = connection.path_metrics();
        tracing::info!(
            rtt_ms = path.rtt.as_secs_f64() * 1e3,
            interval_rtt_delta_ms = path.rtt.abs_diff(previous.rtt).as_secs_f64() * 1e3,
            path_sent_packets = path.sent_packets.saturating_sub(previous.sent_packets),
            path_lost_packets = path.lost_packets.saturating_sub(previous.lost_packets),
            congestion_window_bytes = path.congestion_window,
            "host network"
        );
        previous = path;
    }
}

async fn finish_control(stream: &mut SendStream, final_message: &Control) -> SessionResult {
    timeout(CONTROL_TIMEOUT, write_control(stream, final_message)).await??;
    stream.finish()?;
    let _ = timeout(CONTROL_TIMEOUT, stream.stopped()).await;
    Ok(())
}

fn check_start(
    kind: SessionKind,
    mode: DisplayMode,
    allowed: SessionKind,
    local: bool,
) -> Result<(), RejectReason> {
    use display_platform_macos::stream::capture_access_available;
    if kind != allowed || !matches!(mode.refresh_millihertz, 30_000 | 60_000) {
        return Err(RejectReason::Unsupported);
    }
    if !capture_access_available() {
        return Err(RejectReason::CaptureUnavailable);
    }
    // Same-process mirror must exclude the local receiver surface to avoid feedback.
    if kind == SessionKind::Mirror && local {
        tracing::debug!("excluding Local Display windows from loopback mirror capture");
    }
    Ok(())
}

struct CaptureWorker {
    frames: mpsc::Receiver<VideoFrame>,
    stop: Arc<AtomicBool>,
    keyframe: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<(), VirtualDisplayError>>>,
}

type Startup = oneshot::Receiver<Result<u32, String>>;

impl CaptureWorker {
    fn new(kind: SessionKind, mode: DisplayMode, local: bool) -> SessionResult<(Self, Startup)> {
        let (frames_tx, frames) = mpsc::channel(1);
        let (ready_tx, ready) = oneshot::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let keyframe = Arc::new(AtomicBool::new(false));
        let task_stop = stop.clone();
        let task_keyframe = keyframe.clone();
        let thread = thread::Builder::new()
            .name("local-display-capture".into())
            .spawn(move || {
                let width = u32::from(mode.width);
                let height = u32::from(mode.height);
                let fps = mode.refresh_millihertz / 1000;
                let display = match kind {
                    SessionKind::Extend => match VirtualDisplay::create(width, height, fps) {
                        Ok(display) => Some(display),
                        Err(error) => {
                            let _ = ready_tx.send(Err(error.to_string()));
                            return if error == VirtualDisplayError::CleanupTimeout {
                                Err(error)
                            } else {
                                Ok(())
                            };
                        }
                    },
                    SessionKind::Mirror => None,
                };
                let display_id = display
                    .as_ref()
                    .map_or_else(main_display_id, VirtualDisplay::id);
                let config = CaptureConfig {
                    display_id,
                    width,
                    height,
                    fps,
                    bitrate: (u64::from(width) * u64::from(height) * u64::from(fps) / 10)
                        .clamp(2_000_000, 48_000_000) as u32,
                    exclude_own_application: local && kind == SessionKind::Mirror,
                };
                let capture = match Capture::start(config) {
                    Ok(capture) => capture,
                    Err(error) => {
                        let _ = ready_tx.send(Err(error.to_string()));
                        return close_display(display);
                    }
                };
                if ready_tx.send(Ok(display_id)).is_ok() {
                    send_frames(&capture, &frames_tx, &task_stop, &task_keyframe);
                }
                drop(capture);
                close_display(display)?;
                tracing::info!(display_id, "capture and display lease released");
                Ok(())
            })?;
        Ok((
            Self {
                frames,
                stop,
                keyframe,
                thread: Some(thread),
            },
            ready,
        ))
    }

    async fn shutdown(&mut self) -> SessionResult {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.thread.take() {
            tokio::task::spawn_blocking(move || worker.join())
                .await?
                .map_err(|_| "capture worker panicked")??;
        }
        Ok(())
    }
}

impl Drop for CaptureWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.thread.take() {
            match worker.join() {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::error!(%error, "could not remove virtual display"),
                Err(_) => tracing::error!("capture worker panicked"),
            }
        }
    }
}

fn close_display(display: Option<VirtualDisplay>) -> Result<(), VirtualDisplayError> {
    if let Some(display) = display {
        display.close()?;
    }
    Ok(())
}

fn send_frames(
    capture: &Capture,
    output: &mpsc::Sender<VideoFrame>,
    stop: &AtomicBool,
    keyframe: &AtomicBool,
) {
    let mut wait_for_idr = true;
    let mut send_drops = 0_u64;
    let mut last_report = Instant::now();
    let mut previous = capture.metrics();
    while !stop.load(Ordering::Acquire) {
        if keyframe.swap(false, Ordering::AcqRel) {
            capture.request_keyframe();
        }
        match capture.next_frame(CAPTURE_POLL) {
            Ok(Some(frame)) if !wait_for_idr || frame.keyframe => {
                let frame = VideoFrame {
                    keyframe: frame.keyframe,
                    captured_ns: frame.captured_ns,
                    capture_delay_ns: frame.capture_delay_ns,
                    encode_ns: frame.encode_ns,
                    bytes: frame.bytes,
                };
                match output.try_send(frame) {
                    Ok(()) => wait_for_idr = false,
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        send_drops += 1;
                        wait_for_idr = true;
                        capture.request_keyframe();
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => break,
                }
            }
            Ok(Some(_)) => send_drops += 1,
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, "native capture failed");
                break;
            }
        }
        let elapsed = last_report.elapsed().as_secs_f64();
        if elapsed >= 5.0 {
            let metrics = capture.metrics();
            tracing::info!(
                capture_fps = (metrics.captured - previous.captured) as f64 / elapsed,
                encode_fps = (metrics.encoded - previous.encoded) as f64 / elapsed,
                capture_dropped = metrics.capture_dropped,
                encoder_dropped = metrics.encoder_dropped,
                native_queue_dropped = metrics.queue_dropped,
                native_queue_depth = metrics.queue_depth,
                send_queue_depth = output.max_capacity() - output.capacity(),
                send_drops,
                "host performance"
            );
            previous = metrics;
            last_report = Instant::now();
        }
    }
}
