use super::statistics::ProcessUsage;
use super::{HostProgress, SessionResult, wait_for_stop};
use display_platform_macos::{
    stream::{Capture, CaptureConfig, main_display_id, monotonic_ns},
    virtual_display::{DisplayObservation, VirtualDisplay, VirtualDisplayError},
};
use display_protocol::{
    Codec, Control, DisplayMode, HostStatistics, ReceiverStatistics, RejectReason, SessionKind,
    SessionStatistics, read_control, write_control,
};
use display_receiver::statistics::{
    CONTROL_TIMEOUT, ControlOutput, REPORT_INTERVAL, average_us, milli_rate, path_sample,
};
use display_transport::{
    PairedEndpoint, PeerConnection, SendStream, TransportError,
    feedback::{Outcome, ReceiptGuard, Sequence},
    media_listener::MediaReceiver,
    video::{FrameWriteProgress, VideoFrame, write_frame, write_frame_with_progress},
};
use std::{
    cell::Cell,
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
const START_TIMEOUT: Duration = Duration::from_secs(20);
const VIDEO_TIMEOUT: Duration = Duration::from_secs(2);
// A paused receiver can outlast a QUIC keepalive period. On the receipt
// path the three native reservations stay occupied, so the sender retains
// only the newest unencoded update while waiting. Never extend this budget
// after writing, while waiting for previous tickets, or for legacy peers.
const FEEDBACK_TIMEOUT: Duration = Duration::from_secs(5);
const INVITATION_TIMEOUT: Duration = Duration::from_secs(15);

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
    stop: watch::Receiver<bool>,
    allowed: SessionKind,
    local: bool,
    progress: Option<&watch::Sender<HostProgress>>,
) -> SessionResult {
    serve_allowed(
        Incoming::Endpoint(endpoint),
        stop,
        allowed,
        local,
        progress,
        None,
    )
    .await
}

// Only encoded pixels and frame rate are negotiated on the wire. Desktop
// points are a property of the host workspace, not a receiver video mode.
#[derive(Clone, Copy)]
struct OfferedMode<'a> {
    input: &'a super::input::Authorization,
    video: DisplayMode,
    scale: Option<u32>,
}

pub async fn serve_with_mode(
    receiver: &mut MediaReceiver,
    stop: watch::Receiver<bool>,
    allowed: SessionKind,
    mode: DisplayMode,
    scale: Option<u32>,
    progress: &watch::Sender<HostProgress>,
    input: &super::input::Authorization,
) -> SessionResult {
    serve_allowed(
        Incoming::Registered(receiver),
        stop,
        allowed,
        false,
        Some(progress),
        Some(OfferedMode {
            video: mode,
            scale,
            input,
        }),
    )
    .await
}

enum Incoming<'a> {
    Endpoint(PairedEndpoint),
    Registered(&'a mut MediaReceiver),
}

impl Incoming<'_> {
    fn local_addr(&self) -> std::io::Result<std::net::SocketAddr> {
        match self {
            Self::Endpoint(endpoint) => endpoint.local_addr(),
            Self::Registered(receiver) => Ok(receiver.local_addr()),
        }
    }

    async fn accept(&mut self) -> Result<PeerConnection, TransportError> {
        match self {
            Self::Endpoint(endpoint) => endpoint.accept().await,
            Self::Registered(receiver) => receiver.accept().await,
        }
    }
}

async fn serve_allowed(
    mut incoming: Incoming<'_>,
    mut stop: watch::Receiver<bool>,
    allowed: SessionKind,
    local: bool,
    progress: Option<&watch::Sender<HostProgress>>,
    expected_mode: Option<OfferedMode<'_>>,
) -> SessionResult {
    tracing::info!(address = %incoming.local_addr()?, "host is ready for its paired receiver");
    let mut deadline = tokio::time::Instant::now() + INVITATION_TIMEOUT;
    loop {
        let connection = tokio::select! {
            biased;
            _ = wait_for_stop(&mut stop) => return Ok(()),
            _ = tokio::time::sleep_until(deadline), if expected_mode.is_some() => {
                return Err("The receiver did not open a display connection in time.".into());
            }
            connection = incoming.accept() => match connection {
                Ok(connection) => connection,
                Err(TransportError::Timeout(_)) => continue,
                Err(TransportError::Closed) => return Err("host endpoint closed".into()),
                Err(error) => {
                    tracing::debug!(%error, "connection was not admitted");
                    continue;
                }
            },
        };
        let result = serve_session(
            &connection,
            &mut stop,
            allowed,
            local,
            progress,
            expected_mode,
        )
        .await;
        connection.close();
        if let Ok(true) = result
            && expected_mode.is_some()
        {
            return Ok(());
        }
        // Retrying a fixed offer cannot repair an external mode switch.
        // The capture worker has already stopped and released its lease.
        if let Err(error) = &result
            && expected_mode.is_some()
            && let Some(cause) = error.downcast_ref::<VirtualDisplayError>()
        {
            if *cause == VirtualDisplayError::InvalidTopology {
                return Err("The display no longer matches the selected settings. Reconnect with your preferred resolution and scaling.".into());
            }
            return Err((*cause).into());
        }
        if let Some(progress) = progress
            && !*stop.borrow()
            && matches!(
                *progress.borrow(),
                HostProgress::Active { .. } | HostProgress::Starting
            )
        {
            progress.send_replace(HostProgress::Interrupted);
            deadline = tokio::time::Instant::now() + INVITATION_TIMEOUT;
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
    expected_mode: Option<OfferedMode<'_>>,
) -> SessionResult<bool> {
    let (mut control_out, mut control_in) = tokio::select! {
        _ = wait_for_stop(stop) => return Ok(false),
        result = connection.accept_control() => result?,
    };
    let request = tokio::select! {
        _ = wait_for_stop(stop) => return Ok(false),
        result = timeout(CONTROL_TIMEOUT, read_control(&mut control_in)) => result??,
    };
    let Control::Start {
        kind,
        mode,
        codec: Codec::H264,
    } = request
    else {
        finish_control(
            &mut control_out,
            &Control::Rejected {
                reason: RejectReason::Unsupported,
            },
        )
        .await?;
        return Ok(false);
    };
    if let Err(reason) = check_start(kind, mode, allowed, local, expected_mode.map(|m| m.video)) {
        finish_control(&mut control_out, &Control::Rejected { reason }).await?;
        return Ok(false);
    }
    if let Some(progress) = progress {
        progress.send_replace(HostProgress::Starting);
    }
    let feedback = connection.supports_receipts();
    // A cursor-only peer may have matched a lower ALPN on an automatic
    // offer. Preserve its embedded cursor unless explicitly testing it.
    let cursor_override = std::env::var_os("LOCAL_DISPLAY_INDEPENDENT_CURSOR");
    // Mirror feedback must survive a stalled video frame. Only the new
    // input-capable Mirror protocol has agreed to the independent cursor.
    let separate_cursor = connection.supports_cursor()
        && match kind {
            SessionKind::Extend => feedback || cursor_override.as_deref() == Some("1".as_ref()),
            SessionKind::Mirror => connection.supports_input(),
        }
        && super::cursor::available().await;
    // Diagnostic overrides can hold feedback constant in regular-GOP trials.
    // The native backend independently falls back if readback fails.
    let demand_refresh = feedback
        && kind == SessionKind::Extend
        && (cursor_override.is_none()
            || (cfg!(debug_assertions)
                && std::env::var("LOCAL_DISPLAY_TRIAL_DEMAND").as_deref() == Ok("1")));
    let scale = expected_mode.and_then(|m| m.scale);
    let (mut capture, ready) =
        CaptureWorker::new(kind, mode, scale, local, separate_cursor, demand_refresh)?;
    let link = if local {
        "This Mac"
    } else {
        connection
            .local_ip()
            .map_or("Local network", display_platform_macos::connection_type)
    };
    // Keep the media stream open through native cleanup, so a graceful stop is
    // visible on the control stream before the receiver sees the media end.
    let mut media = None;
    let mut cursor_stream = None;
    let mut control_output = ControlOutput::default();
    let mut mode_changed = false;
    let media_result = async {
        let result = tokio::select! {
            _ = wait_for_stop(stop) => return Ok(false),
            _ = connection.closed() => return Ok(false),
            result = timeout(START_TIMEOUT, ready) => result??,
        };
        let (display_id, native_capture) = match result {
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
        tracing::info!(display_id, ?kind, ?mode, separate_cursor, decoder_feedback = feedback, "capturing desktop display");
        let started = if separate_cursor {
            Control::StartedWithCursor { mode }
        } else {
            Control::Started { mode }
        };
        timeout(
            CONTROL_TIMEOUT,
            write_control(&mut control_out, &started),
        )
        .await??;
        let video = media.insert(connection.open_video().await?);
        if separate_cursor {
            cursor_stream = Some(connection.open_video().await?);
        }
        if let Some(progress) = progress {
            progress.send_replace(HostProgress::Active {
                kind,
                mode,
                display_id,
                link,
                statistics: Arc::new(SessionStatistics::default()),
            });
        }
        // The input guard lives strictly inside this accepted display lease.
        // Joining it precedes capture and virtual display teardown.
        let _input=expected_mode.and_then(|offer|offer.input.start(connection,display_id,mode));
        let negotiated = connection.supports_session_statistics();
        let keyframe = capture.keyframe.clone();
        let latest_receiver = Cell::new(None::<ReceiverStatistics>);
        let remote_keyframe_requests = Cell::new(0_u64);
        let controls = async {
            loop {
                match read_control(&mut control_in).await? {
                    Control::Stop {} => {
                        return Ok::<(), Box<dyn std::error::Error + Send + Sync>>(());
                    }
                    Control::RequestKeyframe {} if !feedback => {
                        remote_keyframe_requests.set(remote_keyframe_requests.get() + 1);
                        keyframe.store(true, Ordering::Release);
                    }
                    Control::ReceiverStatistics { statistics } if negotiated => {
                        latest_receiver.set(Some(statistics))
                    }
                    _ => return Err("unexpected control message in running session".into()),
                }
                tokio::task::yield_now().await;
            }
        };
        let sent = Cell::new(CompletedWrites::default());
        let reports = &capture.reports;
        // When negotiated, keep the capture reservation until the receiver
        // has consumed that access unit. Only ordinal metadata crosses this
        // channel. Backpressure reaches the latest raw surface, never a delta.
        let (tickets, mut pending) = mpsc::channel::<(u64, bool, tokio::time::Instant)>(8);
        let acknowledgements = async {
            let mut input = None;
            let mut sequence = Sequence::default();
            let mut guard = ReceiptGuard::default();
            // A stationary desktop can be silent indefinitely after synchronization.
            // While waiting for a repair, even a missing ticket must time out.
            let mut repair_by = Some(tokio::time::Instant::now() + START_TIMEOUT);
            loop {
                let ticket = match repair_by {
                    Some(limit) => tokio::time::timeout_at(limit, pending.recv()).await?,
                    None => pending.recv().await,
                };
                let Some((frame_id, sync, mut deadline)) = ticket else { break };
                if let Some(limit) = repair_by {
                    deadline = deadline.min(limit);
                }
                // Waiting behind earlier tickets consumes this picture's budget.
                let budget = deadline.saturating_duration_since(tokio::time::Instant::now());
                let ordinal = sequence.ordinal().saturating_add(1);
                if budget.is_zero() {
                    tracing::warn!(frame_id, ordinal, sync, queued_receipts = pending.len(), "decoder feedback ticket overdue before read");
                    return Err("decoder feedback overdue".into());
                }
                let outcome = tokio::time::timeout_at(deadline, async {
                    let stream = match input.as_mut() {
                        Some(stream) => stream,
                        None => input.insert(connection.accept_video().await?),
                    };
                    Ok::<_, Box<dyn std::error::Error + Send + Sync>>(sequence.read(stream).await?)
                }).await.map_err(|_| {
                    tracing::warn!(
                        frame_id, ordinal, sync, feedback_stream_open = input.is_some(),
                        read_budget_us = budget.as_micros() as u64,
                        queued_receipts = pending.len(), path = ?connection.path_metrics(),
                        "decoder feedback deadline expired"
                    );
                    "decoder feedback deadline expired"
                })??;
                tracing::trace!(frame_id, sync, ?outcome, ordinal, read_budget_us = budget.as_micros() as u64, receipt_ns = monotonic_ns(), "host decoder receipt");
                guard.observe(sync, outcome)?;
                if !guard.awaiting_sync() {
                    repair_by = None;
                } else if outcome == Outcome::RequestSync {
                    let limit = tokio::time::Instant::now() + VIDEO_TIMEOUT * 2;
                    repair_by = Some(repair_by.map_or(limit, |prior| prior.min(limit)));
                    remote_keyframe_requests.set(remote_keyframe_requests.get() + 1);
                }
                if let Some(capture) = native_capture.upgrade() {
                    capture.write_completed(sync, outcome == Outcome::RequestSync);
                }
            }
            Err::<(), Box<dyn std::error::Error + Send + Sync>>("media sender closed".into())
        };
        #[cfg(debug_assertions)]
        let mut trial = super::burst_trial::BurstTrial::from_environment();
        let trace_writes = cfg!(debug_assertions) && tracing::enabled!(tracing::Level::TRACE);
        let transmission = async {
            while let Some(frame) = capture.frames.recv().await {
                #[cfg(debug_assertions)]
                let frame = trial.apply(frame)?;
                let credit = (frame.keyframe && tracing::enabled!(tracing::Level::TRACE))
                    .then(|| connection.flow_control_counts());
                let ticks = monotonic_ns();
                let capture_age_ns = (frame.captured_ns != 0)
                    .then(|| ticks.checked_sub(frame.captured_ns))
                    .flatten();
                let start = Instant::now();
                let budget = if feedback { FEEDBACK_TIMEOUT } else { VIDEO_TIMEOUT };
                let deadline = tokio::time::Instant::from_std(start + budget);
                let mut written = FrameWriteProgress::default();
                let writing = async {
                    if trace_writes {
                        write_frame_with_progress(video, &frame, &mut written).await
                    } else {
                        write_frame(video, &frame).await
                    }
                };
                tokio::time::timeout_at(deadline, writing).await.map_err(|_| {
                    let (stream_blocked, connection_blocked, stream_grants) = connection.flow_control_counts();
                    tracing::warn!(
                        frame_id = frame.captured_ns, sync = frame.keyframe, feedback,
                        frame_bytes = frame.bytes.len(),
                        header_accepted = trace_writes.then_some(written.header_bytes),
                        payload_accepted = trace_writes.then_some(written.payload_bytes),
                        stream_blocked, connection_blocked, stream_grants, path = ?connection.path_metrics(),
                        "media write deadline expired"
                    );
                    "media write deadline expired"
                })??;
                let elapsed = start.elapsed();
                if let Some((stream, connection_blocked, grants)) = credit {
                    let after = connection.flow_control_counts();
                    tracing::trace!(
                        frame_id = frame.captured_ns,
                        stream_blocked = after.0.saturating_sub(stream),
                        connection_blocked = after.1.saturating_sub(connection_blocked),
                        stream_grants = after.2.saturating_sub(grants),
                        "keyframe write credit"
                    );
                }
                if feedback {
                    tickets.try_send((frame.captured_ns, frame.keyframe, deadline))?;
                } else if let Some(capture) = native_capture.upgrade() {
                    capture.write_completed(frame.keyframe, false);
                }
                sent.set(
                    sent.get()
                        .record(frame.bytes.len(), frame.keyframe, elapsed, capture_age_ns),
                );
                tracing::trace!(
                    frame_id = frame.captured_ns,
                    media_bytes = frame.bytes.len(),
                    quic_write_us = elapsed.as_micros() as u64,
                    capture_to_write_start_us = capture_age_ns.map(|age| age / 1000),
                    "host wrote media frame"
                );
            }
            Err::<(), Box<dyn std::error::Error + Send + Sync>>("capture stopped".into())
        };
        let statistics = async {
            let started = Instant::now();
            let mut last_sample = started;
            let mut previous_path = connection.path_metrics();
            let mut process = ProcessUsage::begin();
            let mut last_receiver_elapsed = None;
            // The diagnostic low-latency encoder requires hardware at
            // creation but can lack the activation readback. A report
            // window can straddle both policies in the same session.
            let trial = cfg!(debug_assertions)
                && std::env::var("LOCAL_DISPLAY_GOP_SESSION_RATE").as_deref() == Ok("lowlat");
            let mut tick = tokio::time::interval_at(
                tokio::time::Instant::now() + REPORT_INTERVAL,
                REPORT_INTERVAL,
            );
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                let now = Instant::now();
                let elapsed = now.duration_since(last_sample).as_secs_f64();
                last_sample = now;
                let current_path = connection.path_metrics();
                let path = path_sample(current_path, previous_path);
                previous_path = current_path;
                let sent = sent.take();
                let mut host = *reports.borrow();
                host.elapsed_secs = now.duration_since(started).as_secs();
                host.transmitted_millifps = milli_rate(sent.frames, elapsed);
                host.send_write_us = average_us(sent.write_ns, sent.frames);
                host.video_bps = (sent.bytes as f64 * 8.0 / elapsed) as u64;
                host.path = path;
                host.hardware_encoder = (!trial).then_some(true);
                (host.cpu_one_core_millipercent, host.resident_bytes) = process.sample(elapsed);
                tracing::info!(
                    transmitted_fps = f64::from(host.transmitted_millifps) / 1e3,
                    quic_write_us = host.send_write_us,
                    sync_writes = sent.sync_writes,
                    max_sync_bytes = (sent.sync_writes > 0).then_some(sent.max_sync_bytes),
                    max_sync_write_us = (sent.sync_writes > 0).then_some(sent.max_sync_write_ns / 1000),
                    capture_to_write_start_us =
                        average_us(sent.capture_age_at_start_ns, sent.capture_age_samples),
                    capture_to_write_finish_us =
                        average_us(sent.capture_age_at_finish_ns, sent.capture_age_samples),
                    capture_to_write_finish_max_us =
                        (sent.capture_age_samples != 0).then_some(sent.capture_age_max_ns / 1000),
                    capture_to_write_finish_over_50_ms = sent.capture_age_over_50_ms,
                    video_mbps = host.video_bps as f64 / 1e6,
                    cpu_one_core_millipercent = host.cpu_one_core_millipercent,
                    resident_bytes = host.resident_bytes,
                    rtt_ms = f64::from(path.rtt_us) / 1e3,
                    interval_rtt_delta_ms = f64::from(path.rtt_sample_delta_us) / 1e3,
                    remote_keyframe_requests_total = remote_keyframe_requests.get(),
                    path_sent_packets = path.sent_packets,
                    path_lost_packets = path.lost_packets,
                    congestion_window_bytes = path.congestion_window_bytes,
                    "host network"
                );
                if let Some(remote) = latest_receiver.get()
                    && Some(remote.elapsed_secs) != last_receiver_elapsed
                {
                    last_receiver_elapsed = Some(remote.elapsed_secs);
                    tracing::info!(?remote, "remote receiver statistics");
                }
                if let Some(progress) = progress {
                    let statistics = SessionStatistics {
                        host: Some(host),
                        receiver: latest_receiver.get(),
                    };
                    progress.send_replace(HostProgress::Active {
                        kind,
                        mode,
                        display_id,
                        link,
                        statistics: Arc::new(statistics),
                    });
                }
                if negotiated
                    && let Err(error) = control_output
                        .send(
                            &mut control_out,
                            &Control::HostStatistics { statistics: host },
                        )
                        .await
                {
                    break Err(error);
                }
            }
        };
        let graceful = tokio::select! {
            biased;
            _ = wait_for_stop(stop) => true,
            result = controls => { result?; true },
            _ = watch_mode(display_id, mode, scale), if scale.is_some() => {
                mode_changed = true;
                true
            },
            _ = connection.closed() => false,
            result = acknowledgements, if feedback => { result?; false },
            result = transmission => { result?; false },
            result = statistics => { result?; false },
            result = super::cursor::send(connection, display_id, cursor_stream.as_mut(), (kind == SessionKind::Mirror).then_some(mode)) => { result?; false },
        };
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(graceful)
    }
    .await;
    capture.shutdown().await?;
    let graceful = media_result?;
    if graceful {
        let stopped = async {
            control_output.flush(&mut control_out).await?;
            finish_control(&mut control_out, &Control::Stopped {}).await
        }
        .await;
        if mode_changed {
            return Err(VirtualDisplayError::InvalidTopology.into());
        }
        stopped?;
    }
    Ok(graceful)
}

#[derive(Clone, Copy, Default)]
struct CompletedWrites {
    sync_writes: u64,
    max_sync_bytes: usize,
    max_sync_write_ns: u64,
    frames: u64,
    bytes: u64,
    write_ns: u64,
    capture_age_samples: u64,
    capture_age_at_start_ns: u64,
    capture_age_at_finish_ns: u64,
    capture_age_max_ns: u64,
    capture_age_over_50_ms: u64,
}

impl CompletedWrites {
    fn record(
        mut self,
        bytes: usize,
        sync: bool,
        elapsed: Duration,
        capture_age_ns: Option<u64>,
    ) -> Self {
        self.frames += 1;
        self.bytes += bytes as u64;
        let elapsed_ns = elapsed.as_nanos() as u64;
        self.write_ns += elapsed_ns;
        if sync {
            self.sync_writes += 1;
            self.max_sync_bytes = self.max_sync_bytes.max(bytes);
            self.max_sync_write_ns = self.max_sync_write_ns.max(elapsed_ns);
        }
        if let Some(age) = capture_age_ns {
            let finish_age = age + elapsed_ns;
            self.capture_age_samples += 1;
            self.capture_age_at_start_ns += age;
            self.capture_age_at_finish_ns += finish_age;
            self.capture_age_max_ns = self.capture_age_max_ns.max(finish_age);
            self.capture_age_over_50_ms += u64::from(finish_age > 50_000_000);
        }
        self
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
    expected_mode: Option<DisplayMode>,
) -> Result<(), RejectReason> {
    use display_platform_macos::stream::capture_access_available;
    if kind != allowed
        || expected_mode.is_some_and(|expected| expected != mode)
        || !matches!(mode.refresh_millihertz, 30_000 | 60_000)
    {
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

fn mode_matches(mode: DisplayMode, scale: u32, observed: &DisplayObservation) -> bool {
    matches_geometry(
        mode,
        scale,
        (observed.logical_width, observed.logical_height),
        (observed.width, observed.height),
        observed.refresh_hz(),
    )
}

// The desktop origin may change independently of the capture format. Accept
// nominal NTSC refresh rates, but never infer a missing field from the request.
fn matches_geometry(
    mode: DisplayMode,
    scale: u32,
    logical: (u32, u32),
    backing: (u32, u32),
    refresh_hz: Option<f64>,
) -> bool {
    backing == (u32::from(mode.width), u32::from(mode.height))
        && logical.0.checked_mul(scale) == Some(backing.0)
        && logical.1.checked_mul(scale) == Some(backing.1)
        && refresh_hz
            .is_some_and(|hz| (hz * 1000.0 - f64::from(mode.refresh_millihertz)).abs() < 100.0)
}

// The Quartz change hint is atomic. Read the live bounds off the media and
// UI threads after a change or as a fallback when notifications are missing.
// Ignore origin changes and give transient WindowServer states a second read.
async fn watch_mode(id: u32, mode: DisplayMode, scale: Option<u32>) {
    use display_platform_macos::display_topology::generation;
    let Some(scale) = scale else { return };
    let mut last = None;
    let mut checked = Instant::now();
    let mut suspect = false;
    loop {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let hint = generation();
        if !suspect && hint == last && checked.elapsed() < Duration::from_secs(2) {
            continue;
        }
        last = hint;
        checked = Instant::now();
        let observed = tokio::task::spawn_blocking(move || DisplayObservation::read(id)).await;
        if matches!(&observed, Ok(Ok(live)) if mode_matches(mode, scale, live)) {
            suspect = false;
        } else if suspect {
            tracing::warn!(
                display_id = id,
                ?mode,
                scale,
                ?observed,
                "extended display mode changed"
            );
            return;
        } else {
            suspect = true;
        }
    }
}

struct CaptureWorker {
    frames: mpsc::Receiver<VideoFrame>,
    reports: watch::Receiver<HostStatistics>,
    stop: Arc<AtomicBool>,
    keyframe: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<(), VirtualDisplayError>>>,
}

type Startup = oneshot::Receiver<Result<(u32, std::sync::Weak<Capture>), String>>;

// A strict 1/60 gate misses real updates on a 60 Hz virtual display when
// adjacent delivery times straddle the interval. Give SCK 10% timing slack
// only on measured modes. The display and encoder still run at the requested
// cadence and SCK still suppresses idle samples. Never uncap a ProMotion mirror.
fn shorter_capture_interval(kind: SessionKind, mode: DisplayMode, trial: Option<&str>) -> bool {
    kind == SessionKind::Extend
        && match trial {
            Some("90") => true,
            Some("100") => false,
            _ => {
                mode.refresh_millihertz == 60_000
                    && matches!(
                        (mode.width, mode.height),
                        (1280, 720) | (1920, 1080) | (2560, 1440) | (2732, 2048)
                    )
            }
        }
}

fn send_queue_capacity(kind: SessionKind, mode: DisplayMode, override_size: Option<&str>) -> usize {
    match override_size {
        Some("1") => 1,
        Some("2") => 2,
        // Preserve the tested handoff capacity. Encoder, handoff and writer
        // share one native admission budget regardless of this capacity.
        _ if kind == SessionKind::Extend
            && (mode.width, mode.height, mode.refresh_millihertz) == (2560, 1440, 60_000) =>
        {
            2
        }
        _ => 1,
    }
}

impl CaptureWorker {
    fn new(
        kind: SessionKind,
        mode: DisplayMode,
        scale: Option<u32>,
        local: bool,
        separate_cursor: bool,
        demand_refresh: bool,
    ) -> SessionResult<(Self, Startup)> {
        let override_size = std::env::var("LOCAL_DISPLAY_SEND_QUEUE").ok();
        let queue_capacity = send_queue_capacity(kind, mode, override_size.as_deref());
        let (frames_tx, frames) = mpsc::channel(queue_capacity);
        let (reports_tx, reports) = watch::channel(HostStatistics::default());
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
                    SessionKind::Extend => {
                        let created = match scale {
                            Some(scale) => VirtualDisplay::create_scaled(width, height, fps, scale),
                            None => VirtualDisplay::create(width, height, fps),
                        };
                        match created {
                            Ok(display) => Some(display),
                            Err(error) => {
                                let _ = ready_tx.send(Err(error.to_string()));
                                return Err(error);
                            }
                        }
                    }
                    SessionKind::Mirror => None,
                };
                let display_id = display
                    .as_ref()
                    .map_or_else(main_display_id, VirtualDisplay::id);
                if let Some(scale) = scale {
                    let live = DisplayObservation::read(display_id);
                    if let Ok(live) = &live {
                        tracing::info!(
                            display_id,
                            scale,
                            logical_width = live.logical_width,
                            logical_height = live.logical_height,
                            backing_width = live.width,
                            backing_height = live.height,
                            refresh_hz = live.refresh_hz(),
                            "macOS display mode"
                        );
                    }
                    if !live.is_ok_and(|live| mode_matches(mode, scale, &live)) {
                        let failure = VirtualDisplayError::InvalidTopology;
                        let _ = ready_tx.send(Err(failure.to_string()));
                        close_display(display)?;
                        return Err(failure);
                    }
                }
                let shorter_capture_interval = shorter_capture_interval(
                    kind,
                    mode,
                    std::env::var("LOCAL_DISPLAY_CAPTURE_INTERVAL")
                        .ok()
                        .as_deref(),
                );
                let config = CaptureConfig {
                    display_id,
                    width,
                    height,
                    fps,
                    bitrate: (u64::from(width) * u64::from(height) * u64::from(fps) / 10)
                        .clamp(2_000_000, 48_000_000) as u32,
                    exclude_own_application: local && kind == SessionKind::Mirror,
                    shorter_capture_interval,
                    separate_cursor,
                    extended_display: kind == SessionKind::Extend,
                    demand_refresh,
                };
                let capture = match Capture::start(config) {
                    Ok(capture) => Arc::new(capture),
                    Err(error) => {
                        let _ = ready_tx.send(Err(error.to_string()));
                        return close_display(display);
                    }
                };
                let mut result = Ok(());
                if ready_tx
                    .send(Ok((display_id, Arc::downgrade(&capture))))
                    .is_ok()
                {
                    tracing::info!(
                        interval_percent = if shorter_capture_interval { 90 } else { 100 },
                        send_queue_capacity = queue_capacity,
                        requested_bps = config.bitrate,
                        initial_encoder = ?capture.initial_settings(),
                        "macOS sender settings"
                    );
                    result = send_frames(
                        &capture,
                        mode,
                        &frames_tx,
                        &reports_tx,
                        &task_stop,
                        &task_keyframe,
                    );
                }
                // A mode change can terminate ScreenCaptureKit before the
                // topology notification arrives. Do not retry the old offer.
                if !task_stop.load(Ordering::Acquire)
                    && let Some(scale) = scale
                    && !DisplayObservation::read(display_id)
                        .is_ok_and(|live| mode_matches(mode, scale, &live))
                {
                    result = Err(VirtualDisplayError::InvalidTopology);
                }
                drop(capture);
                close_display(display)?;
                tracing::info!(display_id, "capture and display lease released");
                result
            })?;
        Ok((
            Self {
                frames,
                reports,
                stop,
                keyframe,
                thread: Some(thread),
            },
            ready,
        ))
    }

    async fn shutdown(&mut self) -> SessionResult {
        self.stop.store(true, Ordering::Release);
        self.frames.close();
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
        self.frames.close();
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
    mode: DisplayMode,
    output: &mpsc::Sender<VideoFrame>,
    reports: &watch::Sender<HostStatistics>,
    stop: &AtomicBool,
    keyframe: &AtomicBool,
) -> Result<(), VirtualDisplayError> {
    let mut send_queue_waits = 0_u64;
    let mut last_report = Instant::now();
    let mut previous = capture.metrics();
    let mut delivery_ns = 0u64;
    let mut delivery_samples = 0u64;
    let mut encode_ns = 0u64;
    let mut encode_samples = 0u64;
    while !stop.load(Ordering::Acquire) {
        if keyframe.swap(false, Ordering::AcqRel) {
            capture.request_keyframe();
        }
        match capture.next_frame(CAPTURE_POLL) {
            Ok(Some(frame)) => {
                if frame.keyframe {
                    let sample = capture.metrics();
                    let encoded_width = sample.encoded_width;
                    let encoded_height = sample.encoded_height;
                    if (encoded_width, encoded_height) != (mode.width.into(), mode.height.into()) {
                        tracing::warn!(
                            encoded_width,
                            encoded_height,
                            ?mode,
                            "unexpected H.264 output"
                        );
                        return Err(VirtualDisplayError::InvalidTopology);
                    }
                    tracing::info!(encoded_width, encoded_height, "verified H.264 output");
                }
                if frame.capture_delay_ns != 0 {
                    delivery_ns += frame.capture_delay_ns;
                    delivery_samples += 1;
                }
                if frame.encode_ns != 0 {
                    encode_ns += frame.encode_ns;
                    encode_samples += 1;
                }
                #[cfg(debug_assertions)]
                let trace_start = Instant::now();
                tracing::trace!(
                    frame_id = frame.captured_ns,
                    pulled_ns = monotonic_ns(),
                    source_pts_ns = frame.source_pts_ns,
                    sc_delivery_us = frame.capture_delay_ns / 1000,
                    encode_us = frame.encode_ns / 1000,
                    keyframe = frame.keyframe,
                    "host pulled encoded frame"
                );
                #[cfg(debug_assertions)]
                let (id, handoff) = (frame.captured_ns, Instant::now());
                let frame = VideoFrame {
                    keyframe: frame.keyframe,
                    captured_ns: frame.captured_ns,
                    capture_delay_ns: frame.capture_delay_ns,
                    encode_ns: frame.encode_ns,
                    bytes: frame.bytes,
                };
                if output.capacity() == 0 {
                    send_queue_waits += 1;
                }
                if output.blocking_send(frame).is_err() {
                    break;
                }
                // Only log exceptional durations. A delayed producer trace
                // and a blocked queue are distinct from a slow QUIC write.
                #[cfg(debug_assertions)]
                if trace_start.elapsed() >= Duration::from_millis(5) {
                    tracing::trace!(
                        frame_id = id,
                        pull_trace_us = (handoff - trace_start).as_micros() as u64,
                        send_wait_us = handoff.elapsed().as_micros() as u64,
                        "host slow handoff"
                    );
                }
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, "native capture failed");
                break;
            }
        }
        let elapsed = last_report.elapsed().as_secs_f64();
        if elapsed >= REPORT_INTERVAL.as_secs_f64() {
            let metrics = capture.metrics();
            let capture_fps =
                milli_rate(metrics.captured.saturating_sub(previous.captured), elapsed);
            let encoder_input_fps = milli_rate(
                metrics.submitted.saturating_sub(previous.submitted),
                elapsed,
            );
            let encoder_output_fps =
                milli_rate(metrics.encoded.saturating_sub(previous.encoded), elapsed);
            let capture_delivery_us = average_us(delivery_ns, delivery_samples);
            let encode_us = average_us(encode_ns, encode_samples);
            let complete_gap_us = average_us(
                metrics
                    .complete_gap_ns
                    .saturating_sub(previous.complete_gap_ns),
                metrics
                    .complete_gap_count
                    .saturating_sub(previous.complete_gap_count),
            );
            let send_queue_depth = (output.max_capacity() - output.capacity()) as u32;
            reports.send_replace(HostStatistics {
                capture_millifps: Some(capture_fps),
                encoder_input_millifps: Some(encoder_input_fps),
                encoder_output_millifps: Some(encoder_output_fps),
                capture_delivery_us,
                encode_us,
                encoder_queue_depth: Some(metrics.encoder_pending as u32),
                transport_queue_depth: Some(send_queue_depth),
                capture_dropped: Some(metrics.capture_dropped),
                encoder_dropped: Some(metrics.encoder_dropped),
                encoded_queue_dropped: Some(metrics.queue_dropped),
                transport_dropped: Some(0),
                ..HostStatistics::default()
            });
            tracing::info!(
                capture_fps = f64::from(capture_fps) / 1e3,
                encoder_input_fps = f64::from(encoder_input_fps) / 1e3,
                encode_fps = f64::from(encoder_output_fps) / 1e3,
                pulled_positive_display_to_callback_mean_us = capture_delivery_us,
                pulled_positive_display_to_callback_samples = delivery_samples,
                sc_complete_display_time_ahead = metrics
                    .display_time_ahead
                    .saturating_sub(previous.display_time_ahead),
                sc_complete_display_time_missing = metrics
                    .display_time_missing
                    .saturating_sub(previous.display_time_missing),
                sc_complete_display_time_at_or_before_callback = metrics
                    .display_time_at_or_before_callback
                    .saturating_sub(previous.display_time_at_or_before_callback),
                encode_us,
                sc_idle_fps = f64::from(milli_rate(
                    metrics.idle_samples.saturating_sub(previous.idle_samples),
                    elapsed
                )) / 1e3,
                sc_other_fps = f64::from(milli_rate(
                    metrics.other_samples.saturating_sub(previous.other_samples),
                    elapsed
                )) / 1e3,
                sc_complete_pts_gap_us = complete_gap_us,
                sc_complete_pts_gaps_over_24_ms = metrics
                    .complete_gaps_over_24_ms
                    .saturating_sub(previous.complete_gaps_over_24_ms),
                capture_dropped = metrics.capture_dropped,
                encoder_dropped = metrics.encoder_dropped,
                encoder_queue_depth = metrics.encoder_pending,
                native_force_keyframe_submissions_total = metrics.force_keyframe_submissions,
                native_output_queue_full_events_total = metrics.output_queue_full_events,
                native_output_dependency_skips_total = metrics.output_dependency_skips,
                native_queue_dropped = metrics.queue_dropped,
                native_queue_depth = metrics.queue_depth,
                send_queue_depth,
                sender_queue_full_waits_total = send_queue_waits,
                preencode_replaced_total = metrics.raw_replaced,
                recovery_replays_total = metrics.recovery_replays,
                "host performance"
            );
            previous = metrics;
            last_report = Instant::now();
            delivery_ns = 0;
            delivery_samples = 0;
            encode_ns = 0;
            encode_samples = 0;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actual_workspace_backing_and_refresh_must_match_the_offer() {
        let mode = DisplayMode {
            width: 2560,
            height: 1440,
            refresh_millihertz: 60_000,
        };
        let points = (1280, 720);
        let pixels = (2560, 1440);
        assert!(matches_geometry(mode, 2, points, pixels, Some(59.94)));
        assert!(matches_geometry(mode, 1, pixels, pixels, Some(60.0)));
        assert!(!matches_geometry(mode, 2, pixels, pixels, Some(60.0)));
        assert!(!matches_geometry(mode, 2, points, points, Some(60.0)));
        assert!(!matches_geometry(mode, 2, points, (0, 0), Some(60.0)));
        assert!(!matches_geometry(mode, 2, points, pixels, Some(30.0)));
        assert!(!matches_geometry(mode, 2, points, pixels, None));
    }

    #[test]
    fn capture_slack_is_scoped_to_measured_extended_modes() {
        for (width, height, enabled) in [
            (1280, 720, true),
            (1920, 1080, true),
            (2560, 1440, true),
            (2048, 1536, false),
            (2732, 2048, true),
            (3840, 2160, false),
        ] {
            let mode = DisplayMode {
                width,
                height,
                refresh_millihertz: 60_000,
            };
            assert_eq!(
                shorter_capture_interval(SessionKind::Extend, mode, None),
                enabled
            );
            assert!(!shorter_capture_interval(SessionKind::Mirror, mode, None));
            assert!(!shorter_capture_interval(
                SessionKind::Mirror,
                mode,
                Some("90")
            ));
            assert!(!shorter_capture_interval(
                SessionKind::Extend,
                mode,
                Some("100")
            ));
            assert!(!shorter_capture_interval(
                SessionKind::Extend,
                DisplayMode {
                    refresh_millihertz: 30_000,
                    ..mode
                },
                None
            ));
        }
    }

    #[test]
    fn adds_a_send_slot_only_for_the_tested_default_mode() {
        let mode = DisplayMode {
            width: 2560,
            height: 1440,
            refresh_millihertz: 60_000,
        };
        assert_eq!(send_queue_capacity(SessionKind::Extend, mode, None), 2);
        assert_eq!(send_queue_capacity(SessionKind::Extend, mode, Some("1")), 1);
        assert_eq!(send_queue_capacity(SessionKind::Mirror, mode, None), 1);
        let lower_mode = DisplayMode {
            width: 1920,
            height: 1080,
            ..mode
        };
        assert_eq!(
            send_queue_capacity(SessionKind::Extend, lower_mode, None),
            1
        );
        let lower_refresh = DisplayMode {
            refresh_millihertz: 30_000,
            ..mode
        };
        assert_eq!(
            send_queue_capacity(SessionKind::Extend, lower_refresh, None),
            1
        );
    }

    #[test]
    fn write_age_uses_only_available_capture_times_and_includes_write_wait() {
        let writes = CompletedWrites::default()
            .record(8, true, Duration::from_millis(2), Some(20_000_000))
            .record(16, false, Duration::from_millis(90), None)
            .record(32, true, Duration::from_millis(25), Some(30_000_000));
        assert_eq!((writes.frames, writes.bytes), (3, 56));
        assert_eq!(writes.sync_writes, 2);
        assert_eq!(writes.max_sync_bytes, 32);
        assert_eq!(writes.max_sync_write_ns, 25_000_000);
        assert_eq!(writes.capture_age_samples, 2);
        assert_eq!(writes.capture_age_at_start_ns, 50_000_000);
        assert_eq!(writes.capture_age_at_finish_ns, 77_000_000);
        assert_eq!(writes.capture_age_max_ns, 55_000_000);
        assert_eq!(writes.capture_age_over_50_ms, 1);
    }
}
