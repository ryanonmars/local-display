//! Platform-independent authenticated display receiver.

pub mod statistics;

use display_protocol::{
    Codec, Control, DisplayMode, HostStatistics, PathStatistics, Presentation, ReceiverStatistics,
    RejectReason, SessionKind, SessionStatistics, read_control, write_control,
};
use display_transport::{
    PairedEndpoint, PeerConnection,
    feedback::{Outcome, ReferenceChain, Sequence},
    video::{VideoFrame, read_frame},
};
use statistics::{
    CONTROL_TIMEOUT, ControlOutput, FrameArrivalSample, FrameArrivals, REPORT_INTERVAL, average_us,
    milli_rate, path_sample,
};
use std::{
    cell::Cell,
    error::Error,
    fmt,
    future::pending,
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    sync::watch,
    time::{MissedTickBehavior, sleep, timeout},
};

pub type SessionResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

// Presence v1 has no list of modes. New tablet extension capabilities
// do not expand the list of standard mobile mirror modes.
pub use display_protocol::{REFRESH_RATES as MOBILE_REFRESH_RATES, TABLET_EXTENSIONS};

pub fn supports_standard_mobile_mode(mode: DisplayMode) -> bool {
    mode.matches_presets(
        &display_protocol::STANDARD_RESOLUTIONS[..3],
        &MOBILE_REFRESH_RATES,
    )
}

#[derive(Clone, Copy)]
pub struct Request {
    pub kind: SessionKind,
    pub mode: DisplayMode,
}

#[derive(Clone, Debug)]
pub enum ReceiverProgress {
    Connecting,
    Reconnecting(u32),
    WaitingForFrame,
    Connected(DisplayMode),
    Disconnecting,
    Statistics {
        mode: DisplayMode,
        statistics: Arc<SessionStatistics>,
        arrival: Option<FrameArrivalSample>,
    },
}

impl fmt::Display for ReceiverProgress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connecting => f.write_str("Connecting…"),
            Self::Reconnecting(attempt) => write!(f, "Reconnecting (attempt {attempt})…"),
            Self::WaitingForFrame => f.write_str("Waiting for the first frame…"),
            Self::Disconnecting => f.write_str("Disconnecting…"),
            Self::Connected(mode) => write!(
                f,
                "Connected · {} × {} · {} Hz",
                mode.width,
                mode.height,
                mode.refresh_millihertz / 1000
            ),
            Self::Statistics { statistics, .. } => f.write_str(
                &statistics
                    .summary()
                    .unwrap_or_else(|| "Statistics not yet available".into()),
            ),
        }
    }
}

pub async fn wait_for_stop(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|requested| *requested).await;
}

/// Decoder output produced during one input submission or poll.
#[derive(Default)]
pub struct Activity {
    pub decoded: u32,
    pub decode_ns: u64,
    pub decode_samples: u32,
}

/// Native output measurements sampled over one report interval.
pub struct SinkReport {
    pub frames: u64,
    pub observed_dxgi_updates: Option<u64>,
    pub dropped: u64,
    pub decode_to_scene_ms: Option<f64>,
    pub render_ms: Option<f64>,
    pub loopback_capture_to_scene_ms: Option<f64>,
    pub decoder_input: Option<u64>,
    pub decoder_queue_high_water: Option<u32>,
    pub presentation: Presentation,
    pub hardware_decoder: Option<bool>,
    pub cpu_one_core_millipercent: Option<u32>,
    pub resident_bytes: Option<u64>,
}

/// The native decoder and renderer for one negotiated display session.
pub trait Sink: Sized {
    const EVENT_INTERVAL: Option<Duration> = None;

    /// Set only when decode() completes exactly one frame or signals a drop.
    /// Asynchronous decoders must not infer loss from delayed output.
    const SYNCHRONOUS_OUTPUT: bool = false;

    fn input_source(&self) -> Option<display_transport::input::Source> {
        None
    }
    fn input_changed(&mut self, _grant: display_protocol::input::Grant) {}

    fn cursor_listener(&self) -> Option<Box<dyn FnMut(display_transport::cursor::Event)>> {
        None
    }

    /// `read_elapsed` is the receiver-local time since session start at complete media read.
    fn decode(&mut self, frame: VideoFrame, read_elapsed: Duration) -> SessionResult<Activity>;

    /// Poll native work when an event interval is set. Return `None` to disconnect.
    fn poll(&mut self) -> SessionResult<Option<Activity>> {
        Ok(Some(Activity::default()))
    }
    fn report(&mut self, metrics: &Report) -> SinkReport;
}

enum End {
    Stopped,
    Rejected(RejectReason),
    SetupFailed(Box<dyn std::error::Error + Send + Sync>),
}

/// Connect with mutual authentication and run a native sink for each accepted display session.
pub async fn run_with<S: Sink>(
    endpoint: PairedEndpoint,
    routes: &[SocketAddr],
    request: Request,
    mut stop: watch::Receiver<bool>,
    mut status: impl FnMut(ReceiverProgress),
    mut start: impl FnMut(DisplayMode) -> SessionResult<S>,
) -> SessionResult {
    let mut retries = 0_u32;
    let mut preferred = 0;
    status(ReceiverProgress::Connecting);
    loop {
        let connection = tokio::select! {
            biased;
            _ = wait_for_stop(&mut stop) => return Ok(()),
            result = connect_routes(&endpoint, routes, preferred) => result,
        };
        let attempt = match connection {
            Ok((connection, route)) => {
                preferred = route;
                let mut first_picture = None;
                let result = receive_session(
                    &connection,
                    request,
                    &mut stop,
                    &mut status,
                    &mut start,
                    &mut first_picture,
                )
                .await;
                connection.close();
                // Handshake and first-picture timeouts must exhaust the retry budget.
                if first_picture.is_some_and(|t| t.elapsed() > Duration::from_secs(10)) {
                    retries = 0;
                }
                result
            }
            Err(error) => Err(error),
        };
        if *stop.borrow() {
            return Ok(());
        }
        match attempt {
            Ok(End::Stopped) => return Ok(()),
            Ok(End::Rejected(reason)) => {
                return Err(format!("host declined the session ({reason:?})").into());
            }
            Ok(End::SetupFailed(error)) => return Err(error),
            Err(error) => {
                tracing::warn!(%error, "receiver connection ended");
                retries += 1;
                if retries > 5 {
                    return Err(error);
                }
                status(ReceiverProgress::Reconnecting(retries));
                let retry = sleep(Duration::from_millis(300 * (1_u64 << (retries - 1))));
                tokio::select! {
                    _ = wait_for_stop(&mut stop) => return Ok(()),
                    _ = retry => {}
                }
            }
        }
    }
}

async fn connect_routes(
    endpoint: &PairedEndpoint,
    routes: &[SocketAddr],
    preferred: usize,
) -> SessionResult<(PeerConnection, usize)> {
    let mut result = Err("No receiver route is available.".into());
    for (index, route) in routes
        .iter()
        .enumerate()
        .cycle()
        .skip(preferred)
        .take(routes.len())
    {
        match endpoint.connect(*route).await {
            Ok(connection) => return Ok((connection, index)),
            Err(error) => result = Err(error.into()),
        }
    }
    result
}

async fn receive_session<S: Sink>(
    connection: &PeerConnection,
    request: Request,
    stop: &mut watch::Receiver<bool>,
    status: &mut impl FnMut(ReceiverProgress),
    start: &mut impl FnMut(DisplayMode) -> SessionResult<S>,
    first_picture: &mut Option<Instant>,
) -> SessionResult<End> {
    let (mut control_out, mut control_in, reply) = tokio::select! {
        biased;
        _ = wait_for_stop(stop) => return Ok(End::Stopped),
        result = async {
            let (mut out, mut input) = connection.open_control().await?;
            let request_msg = Control::Start {
                kind: request.kind,
                mode: request.mode,
                codec: Codec::H264,
            };
            timeout(Duration::from_secs(3), write_control(&mut out, &request_msg)).await??;
            let reply = timeout(Duration::from_secs(25), read_control(&mut input)).await??;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>((out, input, reply))
        } => result?,
    };
    let separate_cursor = matches!(reply, Control::StartedWithCursor { .. });
    let mode = match reply {
        Control::Started { mode } if mode == request.mode => mode,
        Control::StartedWithCursor { mode }
            if mode == request.mode && connection.supports_cursor() =>
        {
            mode
        }
        Control::Rejected { reason } => return Ok(End::Rejected(reason)),
        _ => return Err("host returned an unexpected start response".into()),
    };
    let negotiated = connection.supports_session_statistics();
    let mut receipts = if connection.supports_receipts() {
        if !S::SYNCHRONOUS_OUTPUT {
            return Err("decoder does not support synchronous feedback".into());
        }
        Some(connection.open_video().await?)
    } else {
        None
    };
    let mut sequence = Sequence::default();
    let mut chain = ReferenceChain::default();

    // Accepting the media stream can wait for its first frame on the wire.
    let mut video = tokio::select! {
        biased;
        _ = wait_for_stop(stop) => {
            status(ReceiverProgress::Disconnecting);
            return stop_session(&mut control_out, read_running_control(&mut control_in, negotiated, &Cell::new(None))).await;
        }
        result = connection.accept_video() => result?,
    };
    status(ReceiverProgress::WaitingForFrame);
    let mut sink = match start(mode) {
        Ok(sink) => sink,
        Err(error) => {
            drop(video);
            let _ = stop_session(
                &mut control_out,
                read_running_control(&mut control_in, negotiated, &Cell::new(None)),
            )
            .await;
            return Ok(End::SetupFailed(error));
        }
    };
    status(ReceiverProgress::Connected(mode));
    let mut pointer = sink
        .input_source()
        .and_then(|source| display_transport::input::Worker::receiver(connection, source));
    let listener = sink.cursor_listener();
    if separate_cursor && listener.is_none() {
        return Err("cursor sink unavailable".into());
    }
    let cursor = async {
        if separate_cursor && let Some(listener) = listener {
            return display_transport::cursor::receive(connection, listener).await;
        }
        std::future::pending().await
    };
    tokio::pin!(cursor);
    let mut started = false;
    let mut metrics = ReceiveMetrics::new(connection);
    let mut arrivals = FrameArrivals::new();
    let mut tick = tokio::time::interval(REPORT_INTERVAL);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    tick.tick().await;
    let mut events = S::EVENT_INTERVAL.map(|duration| {
        let mut interval = tokio::time::interval(duration);
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        interval
    });

    let started_at = Instant::now();
    let latest_host = Cell::new(None);
    let control = read_running_control(&mut control_in, negotiated, &latest_host);
    tokio::pin!(control);
    let mut control_output = ControlOutput::default();
    let stopped_by_peer = {
        let (sample, mut outgoing) = watch::channel(None);
        // One serialized writer keeps a legacy repair request from ever
        // interrupting a partially written statistics message.
        let legacy_repair = tokio::sync::Notify::new();
        let mut repair_by = None;
        let reports = async {
            loop {
                let message = tokio::select! {
                    biased;
                    _ = legacy_repair.notified() => Control::RequestKeyframe {},
                    result = outgoing.changed(), if negotiated => {
                        result?;
                        let Some(statistics) = *outgoing.borrow_and_update() else { continue };
                        Control::ReceiverStatistics { statistics }
                    }
                };
                if let Err(error) = control_output.send(&mut control_out, &message).await {
                    break Err(error);
                }
            }
        };
        tokio::pin!(reports);
        'media: loop {
            let reading = read_frame(&mut video);
            tokio::pin!(reading);
            let frame = loop {
                tokio::select! {
                    biased;
                    _ = wait_for_stop(stop) => break 'media false,
                    result = &mut control => {
                        result.inspect_err(|_| {
                            tracing::debug!(
                                stream_grants_sent = connection.stream_credit_updates_sent(),
                                path = ?connection.path_metrics(), "receiver control read failed"
                            );
                        })?;
                        break 'media true;
                    }
                    grant = async {
                        let (_,changes)=pointer.as_mut()?;
                        changes.changed().await.ok()?;
                        Some(*changes.borrow_and_update())
                    }, if pointer.is_some() => {
                        if grant.is_none(){ pointer.take(); }
                        sink.input_changed(grant.unwrap_or(display_protocol::input::Grant::OFF));
                    }
                    result = &mut cursor => { result?; break 'media false; }
                    result = &mut reports, if negotiated || S::SYNCHRONOUS_OUTPUT => { result?; break 'media false; }
                    _ = async { tokio::time::sleep_until(repair_by.unwrap()).await }, if repair_by.is_some() => {
                        return Err("decoder synchronization timed out".into());
                    }
                    _ = tick.tick() => {
                        let report = metrics.report(connection);
                        let present = sink.report(&report);
                        let arrival = arrivals.take_sample();
                        report.log(&present, arrival);
                        tracing::debug!(stream_grants_sent = connection.stream_credit_updates_sent(), "receiver stream credit");
                        if started {
                            let receiver = report.statistics(&present, started_at.elapsed());
                            status(ReceiverProgress::Statistics {
                                mode,
                                statistics: Arc::new(SessionStatistics { host: latest_host.get(), receiver: Some(receiver) }),
                                arrival,
                            });
                            if negotiated {
                                sample.send_replace(Some(receiver));
                            }
                        }
                    }
                    _ = async {
                        if let Some(interval) = &mut events {
                            interval.tick().await;
                        } else {
                            pending::<()>().await;
                        }
                    } => {
                        let Some(activity) = sink.poll()? else {
                            break 'media false;
                        };
                        if activity.decoded > 0 {
                            first_picture.get_or_insert_with(Instant::now);
                        }
                        metrics.note_activity(activity);
                    }
                    result = &mut reading => break result.inspect_err(|error| {
                        tracing::debug!(
                            kind = ?error.kind(), stream_grants_sent = connection.stream_credit_updates_sent(),
                            path = ?connection.path_metrics(), "receiver media read ended"
                        );
                    })?,
                }
            };
            let arrived = Instant::now();
            let frame_id = frame.captured_ns;
            arrivals.record(arrived);
            metrics.frames += 1;
            metrics.bytes += frame.bytes.len() as u64;
            if let Some(out) = &mut receipts {
                if !chain.admit(frame.keyframe) {
                    write_decoder_receipt(&mut sequence, out, frame_id, chain.finish(None)?)
                        .await?;
                    continue;
                }
            } else if !frame.keyframe
                && (!started || (S::SYNCHRONOUS_OUTPUT && !chain.admit(false)))
            {
                continue;
            }
            started = true;
            metrics.note_host_frame(&frame);
            let handling = tracing::enabled!(tracing::Level::TRACE).then(Instant::now);
            let activity = sink.decode(frame, arrived.duration_since(started_at))?;
            if let Some(handling) = handling {
                let handled = Instant::now();
                tracing::trace!(
                    frame_id,
                    media_read_elapsed_us = arrived.duration_since(started_at).as_micros() as u64,
                    media_handled_elapsed_us =
                        handled.duration_since(started_at).as_micros() as u64,
                    decode_handling_us = handled.duration_since(handling).as_micros() as u64,
                    decoded_outputs = activity.decoded,
                    "receiver handled media frame"
                );
            }
            if activity.decoded > 0 {
                first_picture.get_or_insert_with(Instant::now);
            }
            if S::SYNCHRONOUS_OUTPUT {
                let outcome = chain.finish(Some(activity.decoded != 0))?;
                if let Some(out) = &mut receipts {
                    write_decoder_receipt(&mut sequence, out, frame_id, outcome).await?;
                } else if outcome == Outcome::RequestSync {
                    // The final update on a stationary desktop may have failed.
                    // Do not rely on new motion producing a periodic keyframe.
                    repair_by
                        .get_or_insert_with(|| tokio::time::Instant::now() + CONTROL_TIMEOUT * 2);
                    legacy_repair.notify_one();
                } else {
                    repair_by = None;
                }
            }
            metrics.note_activity(activity);
        }
    };
    drop(pointer);
    drop(sink);
    if stopped_by_peer {
        Ok(End::Stopped)
    } else {
        status(ReceiverProgress::Disconnecting);
        if control_output.flush(&mut control_out).await.is_err() {
            tracing::debug!("statistics frame could not finish before disconnect");
            return Ok(End::Stopped);
        }
        stop_session(&mut control_out, control).await
    }
}

async fn write_decoder_receipt(
    sequence: &mut Sequence,
    stream: &mut display_transport::SendStream,
    frame_id: u64,
    outcome: display_transport::feedback::Outcome,
) -> SessionResult {
    let started = tracing::enabled!(tracing::Level::TRACE).then(Instant::now);
    tracing::trace!(
        frame_id,
        ordinal = sequence.ordinal().saturating_add(1),
        ?outcome,
        "receiver writing decoder receipt"
    );
    timeout(CONTROL_TIMEOUT, sequence.write(stream, outcome)).await??;
    if let Some(started) = started {
        tracing::trace!(
            frame_id,
            ordinal = sequence.ordinal(),
            ?outcome,
            elapsed_us = started.elapsed().as_micros() as u64,
            "receiver queued decoder receipt"
        );
    }
    Ok(())
}

async fn read_running_control(
    control: &mut display_transport::RecvStream,
    negotiated: bool,
    latest_host: &Cell<Option<HostStatistics>>,
) -> SessionResult {
    loop {
        match read_control(control).await? {
            Control::Stopped {} => return Ok(()),
            Control::HostStatistics { statistics } if negotiated => {
                latest_host.set(Some(statistics))
            }
            _ => return Err("unexpected control message in running session".into()),
        }
        tokio::task::yield_now().await;
    }
}

async fn stop_session(
    control_out: &mut display_transport::SendStream,
    acknowledgement: impl Future<Output = SessionResult>,
) -> SessionResult<End> {
    let acknowledged = timeout(Duration::from_secs(8), async {
        write_control(control_out, &Control::Stop {}).await?;
        acknowledgement.await
    })
    .await;
    if !matches!(acknowledged, Ok(Ok(()))) {
        tracing::debug!("stop was not acknowledged before disconnect");
    }
    Ok(End::Stopped)
}

struct ReceiveMetrics {
    previous: Instant,
    path: display_transport::PathMetrics,
    decoded: u64,
    frames: u64,
    bytes: u64,
    capture_delay_ns: u64,
    capture_delivery_samples: u64,
    encode_ns: u64,
    encode_samples: u64,
    decode_ns: u64,
    decode_samples: u64,
}

/// Network and decoder measurements from the latest reporting interval.
pub struct Report {
    elapsed: f64,
    frames: u64,
    decoded: u64,
    decode_fps: f64,
    pub bitrate_mbps: f64,
    sc_delivery_ms: Option<f64>,
    encode_ms: Option<f64>,
    pub decode_ms: Option<f64>,
    pub path: display_transport::PathMetrics,
    path_sample: PathStatistics,
}

impl ReceiveMetrics {
    fn new(connection: &PeerConnection) -> Self {
        Self {
            previous: Instant::now(),
            path: connection.path_metrics(),
            decoded: 0,
            frames: 0,
            bytes: 0,
            capture_delay_ns: 0,
            capture_delivery_samples: 0,
            encode_ns: 0,
            encode_samples: 0,
            decode_ns: 0,
            decode_samples: 0,
        }
    }

    fn note_activity(&mut self, activity: Activity) {
        self.decoded += u64::from(activity.decoded);
        self.decode_ns += activity.decode_ns;
        self.decode_samples += u64::from(activity.decode_samples);
    }

    fn note_host_frame(&mut self, frame: &VideoFrame) {
        if frame.capture_delay_ns != 0 {
            self.capture_delay_ns += frame.capture_delay_ns.min(10_000_000_000);
            self.capture_delivery_samples += 1;
        }
        if frame.encode_ns != 0 {
            self.encode_ns += frame.encode_ns.min(10_000_000_000);
            self.encode_samples += 1;
        }
    }

    fn report(&mut self, connection: &PeerConnection) -> Report {
        let elapsed = self.previous.elapsed().as_secs_f64();
        let path = connection.path_metrics();
        let report = Report {
            elapsed,
            frames: self.frames,
            decoded: self.decoded,
            decode_fps: self.decoded as f64 / elapsed,
            bitrate_mbps: self.bytes as f64 * 8.0 / elapsed / 1e6,
            sc_delivery_ms: average_us(self.capture_delay_ns, self.capture_delivery_samples)
                .map(us_to_ms),
            encode_ms: average_us(self.encode_ns, self.encode_samples).map(us_to_ms),
            decode_ms: average_us(self.decode_ns, self.decode_samples).map(us_to_ms),
            path,
            path_sample: path_sample(path, self.path),
        };
        *self = Self::new(connection);
        report
    }
}

impl Report {
    pub fn elapsed_seconds(&self) -> f64 {
        self.elapsed
    }

    fn statistics(&self, present: &SinkReport, session: Duration) -> ReceiverStatistics {
        ReceiverStatistics {
            elapsed_secs: session.as_secs(),
            presentation: present.presentation,
            presented_millifps: milli_rate(present.frames, self.elapsed),
            observed_dxgi_millifps: present
                .observed_dxgi_updates
                .map(|count| milli_rate(count, self.elapsed)),
            received_millifps: milli_rate(self.frames, self.elapsed),
            decoder_input_millifps: present
                .decoder_input
                .map(|count| milli_rate(count, self.elapsed)),
            decoded_millifps: milli_rate(self.decoded, self.elapsed),
            decode_us: self.decode_ms.map(ms_to_us),
            render_submit_us: present.render_ms.map(ms_to_us),
            decode_to_scene_us: present.decode_to_scene_ms.map(ms_to_us),
            decoder_queue_high_water: present.decoder_queue_high_water,
            dropped: present.dropped,
            video_bps: (self.bitrate_mbps * 1e6) as u64,
            rtt_us: self.path_sample.rtt_us,
            hardware_decoder: present.hardware_decoder,
            cpu_one_core_millipercent: present.cpu_one_core_millipercent,
            resident_bytes: present.resident_bytes,
            path: self.path_sample,
        }
    }

    fn log(&self, present: &SinkReport, arrival: Option<FrameArrivalSample>) {
        tracing::info!(
            decode_fps = self.decode_fps,
            frame_read_intervals = ?arrival,
            received_fps = self.frames as f64 / self.elapsed,
            decoder_input_fps = present
                .decoder_input
                .map(|count| count as f64 / self.elapsed),
            paint_fps = present.frames as f64 / self.elapsed,
            bitrate_mbps = self.bitrate_mbps,
            sc_delivery_ms = self.sc_delivery_ms,
            encode_ms = self.encode_ms,
            decode_ms = self.decode_ms,
            last_decode_to_scene_ms = present.decode_to_scene_ms,
            render_submit_ms = present.render_ms,
            last_loopback_capture_to_scene_ms = present.loopback_capture_to_scene_ms,
            rtt_ms = self.path.rtt.as_secs_f64() * 1e3,
            interval_rtt_delta_ms = us_to_ms(self.path_sample.rtt_sample_delta_us),
            path_sent_packets = self.path_sample.sent_packets,
            path_lost_packets = self.path_sample.lost_packets,
            congestion_window_bytes = self.path.congestion_window,
            paint_dropped = present.dropped,
            cpu_one_core_millipercent = present.cpu_one_core_millipercent,
            resident_bytes = present.resident_bytes,
            "receiver performance"
        );
    }
}

fn us_to_ms(us: u32) -> f64 {
    f64::from(us) / 1e3
}

fn ms_to_us(ms: f64) -> u32 {
    (ms * 1e3).round() as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use display_transport::{Identity, TrustedPeer, fingerprint, video::write_frame};

    fn endpoints() -> (PairedEndpoint, PairedEndpoint) {
        media_endpoints(false)
    }

    fn media_endpoints(receipts: bool) -> (PairedEndpoint, PairedEndpoint) {
        let host = Identity::generate().unwrap();
        let receiver = Identity::generate().unwrap();
        let pin = |identity: &Identity| {
            let certificate = identity.certificate_der();
            TrustedPeer::verify(certificate, fingerprint(certificate)).unwrap()
        };
        let bind = SocketAddr::from(([127, 0, 0, 1], 0));
        let endpoint = |local, peer| {
            if receipts {
                PairedEndpoint::bind_with_receipts(bind, local, &pin(peer), false)
            } else {
                PairedEndpoint::bind(bind, local, &pin(peer))
            }
            .unwrap()
        };
        (endpoint(&host, &receiver), endpoint(&receiver, &host))
    }

    struct CountingSink<'a>(&'a Cell<u8>);

    impl Sink for CountingSink<'_> {
        const SYNCHRONOUS_OUTPUT: bool = true;
        fn decode(&mut self, frame: VideoFrame, _: Duration) -> SessionResult<Activity> {
            assert!(frame.keyframe, "dependent frame arrived before a keyframe");
            self.0.set(self.0.get() + 1);
            Ok(Activity {
                decoded: u32::from(frame.bytes != [0]),
                ..Activity::default()
            })
        }

        fn report(&mut self, _: &Report) -> SinkReport {
            SinkReport {
                frames: u64::from(self.0.get()),
                observed_dxgi_updates: None,
                dropped: 0,
                decode_to_scene_ms: None,
                render_ms: None,
                loopback_capture_to_scene_ms: None,
                decoder_input: None,
                decoder_queue_high_water: None,
                presentation: Presentation::SceneSubmitted,
                hardware_decoder: None,
                cpu_one_core_millipercent: None,
                resident_bytes: None,
            }
        }
    }

    #[tokio::test]
    async fn sync_request_skips_dependents_and_resumes_over_the_same_pinned_connection() {
        exercise_repair(true).await;
    }

    #[tokio::test]
    async fn legacy_sync_sink_requests_one_repair_without_a_new_source_frame() {
        exercise_repair(false).await;
    }

    async fn exercise_repair(receipts: bool) {
        let (host, receiver) = media_endpoints(receipts);
        let addr = host.local_addr().unwrap();
        let routes = [addr];
        let mode = DisplayMode {
            width: 1280,
            height: 720,
            refresh_millihertz: 60_000,
        };
        let (_stop_tx, stop) = watch::channel(false);
        let decoded = Cell::new(0);
        let receiving = run_with(
            receiver,
            &routes,
            Request {
                mode,
                kind: SessionKind::Extend,
            },
            stop,
            |_| {},
            |_| Ok(CountingSink(&decoded)),
        );
        let sending = async {
            let session = host.accept().await.unwrap();
            let (mut out, mut input) = session.accept_control().await.unwrap();
            assert!(matches!(
                read_control(&mut input).await.unwrap(),
                Control::Start { .. }
            ));
            write_control(&mut out, &Control::Started { mode })
                .await
                .unwrap();
            let mut media = session.open_video().await.unwrap();
            for (keyframe, content) in [(true, 0), (false, 1), (false, 2), (true, 3)] {
                if !receipts && content == 1 {
                    // No new update until the receiver asks for the stationary image.
                    assert_eq!(
                        read_control(&mut input).await.unwrap(),
                        Control::RequestKeyframe {}
                    );
                }
                write_frame(
                    &mut media,
                    &VideoFrame {
                        keyframe,
                        captured_ns: 7,
                        capture_delay_ns: 0,
                        encode_ns: 0,
                        bytes: vec![content],
                    },
                )
                .await
                .unwrap();
            }
            if receipts {
                let mut input = session.accept_video().await.unwrap();
                let mut seq = Sequence::default();
                for expected in [
                    Outcome::RequestSync,
                    Outcome::WaitingForSync,
                    Outcome::WaitingForSync,
                    Outcome::Decoded,
                ] {
                    assert_eq!(seq.read(&mut input).await.unwrap(), expected);
                }
            } else {
                while decoded.get() < 2 {
                    tokio::task::yield_now().await;
                }
                assert!(
                    timeout(Duration::from_millis(25), read_control(&mut input))
                        .await
                        .is_err()
                );
            }
            write_control(&mut out, &Control::Stopped {}).await.unwrap();
            out.finish().unwrap();
            let _ = out.stopped().await;
        };
        let (result, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(receiving, sending)
        })
        .await
        .unwrap();
        result.unwrap();
        assert_eq!(decoded.get(), 2);
    }

    #[tokio::test]
    async fn receiver_waits_for_a_keyframe_and_acknowledges_a_local_disconnect() {
        let (host_endpoint, receiver_endpoint) = endpoints();
        let remote = host_endpoint.local_addr().unwrap();
        let mode = DisplayMode {
            width: 1280,
            height: 720,
            refresh_millihertz: 60_000,
        };
        let request = Request {
            mode,
            kind: SessionKind::Extend,
        };
        let (stop_tx, stop) = watch::channel(false);
        let decoded = Cell::new(0);
        let native_sink_started = Cell::new(false);
        let mut progress = Vec::new();
        let host_task = async {
            let connection = host_endpoint.accept().await.unwrap();
            let (mut out, mut input) = connection.accept_control().await.unwrap();
            assert_eq!(
                read_control(&mut input).await.unwrap(),
                Control::Start {
                    mode,
                    kind: SessionKind::Extend,
                    codec: Codec::H264
                }
            );
            write_control(&mut out, &Control::Started { mode })
                .await
                .unwrap();
            let mut video = connection.open_video().await.unwrap();
            for keyframe in [false, true] {
                write_frame(
                    &mut video,
                    &VideoFrame {
                        keyframe,
                        captured_ns: 0,
                        capture_delay_ns: 0,
                        encode_ns: 0,
                        bytes: vec![1],
                    },
                )
                .await
                .unwrap();
            }
            assert_eq!(read_control(&mut input).await.unwrap(), Control::Stop {});
            write_control(&mut out, &Control::Stopped {}).await.unwrap();
            out.finish().unwrap();
            let _ = out.stopped().await;
        };
        let routes = ["192.0.2.1:45820".parse().unwrap(), remote];
        let receiving = run_with(
            receiver_endpoint,
            &routes,
            request,
            stop,
            |event| {
                if matches!(event, ReceiverProgress::Connected(_)) {
                    assert!(native_sink_started.get());
                }
                progress.push(event);
            },
            |accepted| {
                assert_eq!(accepted, mode);
                native_sink_started.set(true);
                Ok(CountingSink(&decoded))
            },
        );
        let stopping = async {
            while decoded.get() == 0 {
                tokio::task::yield_now().await;
            }
            stop_tx.send_replace(true);
        };
        let (result, (), ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(receiving, host_task, stopping)
        })
        .await
        .unwrap();
        result.unwrap();
        assert_eq!(decoded.get(), 1);
        assert!(matches!(
            progress.as_slice(),
            [
                ReceiverProgress::Connecting,
                ReceiverProgress::WaitingForFrame,
                ReceiverProgress::Connected(accepted),
                ReceiverProgress::Disconnecting,
            ] if *accepted == mode
        ));
    }

    #[tokio::test]
    async fn stopping_during_negotiation_does_not_allocate_a_sink() {
        let (host_endpoint, receiver_endpoint) = endpoints();
        let routes = [host_endpoint.local_addr().unwrap()];
        let mode = DisplayMode {
            width: 1280,
            height: 720,
            refresh_millihertz: 60_000,
        };
        let (stop_tx, stop) = watch::channel(false);
        let host_task = async {
            let connection = host_endpoint.accept().await.unwrap();
            let (_out, mut input) = connection.accept_control().await.unwrap();
            assert_eq!(
                read_control(&mut input).await.unwrap(),
                Control::Start {
                    mode,
                    kind: SessionKind::Mirror,
                    codec: Codec::H264
                }
            );
            // Disappearance of the app during negotiation must close the
            // connection without waiting for the unanswered start request.
            stop_tx.send_replace(true);
            connection.closed().await;
        };
        let receiving = run_with(
            receiver_endpoint,
            &routes,
            Request {
                kind: SessionKind::Mirror,
                mode,
            },
            stop,
            |status| assert!(!matches!(status, ReceiverProgress::Connected(_))),
            |_| -> SessionResult<CountingSink<'_>> {
                panic!("native resources must not initialize without a media stream")
            },
        );
        let (result, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(receiving, host_task)
        })
        .await
        .unwrap();
        result.unwrap();
    }

    #[tokio::test]
    async fn exchanges_session_statistics_and_stops_with_an_in_flight_host_sample() {
        let (host_endpoint, receiver_endpoint) = endpoints();
        let remote = host_endpoint.local_addr().unwrap();
        let mode = DisplayMode {
            width: 1280,
            height: 720,
            refresh_millihertz: 60_000,
        };
        let request = Request {
            mode,
            kind: SessionKind::Extend,
        };
        let (stop_tx, stop) = watch::channel(false);
        let decoded = Cell::new(0);
        let host_statistics = HostStatistics {
            transmitted_millifps: 57_900,
            ..HostStatistics::default()
        };
        let saw_host_statistics = Cell::new(false);
        let host_task = async {
            let connection = host_endpoint.accept().await.unwrap();
            let (mut out, mut input) = connection.accept_control().await.unwrap();
            assert!(matches!(
                read_control(&mut input).await.unwrap(),
                Control::Start { .. }
            ));
            write_control(&mut out, &Control::Started { mode })
                .await
                .unwrap();
            let mut media = connection.open_video().await.unwrap();
            write_frame(
                &mut media,
                &VideoFrame {
                    keyframe: true,
                    captured_ns: 42,
                    capture_delay_ns: 0,
                    encode_ns: 0,
                    bytes: vec![1],
                },
            )
            .await
            .unwrap();
            let stats = Control::HostStatistics {
                statistics: host_statistics,
            };
            write_control(&mut out, &stats).await.unwrap();
            let Control::ReceiverStatistics { statistics } =
                read_control(&mut input).await.unwrap()
            else {
                panic!("expected a negotiated receiver sample");
            };
            assert_eq!(statistics.presentation, Presentation::SceneSubmitted);
            assert!(statistics.presented_millifps > 0);
            assert_eq!(statistics.decode_us, None);
            write_control(&mut out, &stats).await.unwrap();
            stop_tx.send_replace(true);
            assert_eq!(read_control(&mut input).await.unwrap(), Control::Stop {});
            write_control(&mut out, &Control::Stopped {}).await.unwrap();
            out.finish().unwrap();
            let _ = out.stopped().await;
        };
        let routes = [remote];
        let receiving = run_with(
            receiver_endpoint,
            &routes,
            request,
            stop,
            |event| {
                if let ReceiverProgress::Statistics { statistics, .. } = event {
                    assert_eq!(statistics.host, Some(host_statistics));
                    assert!(statistics.receiver.is_some());
                    saw_host_statistics.set(true);
                }
            },
            |_| Ok(CountingSink(&decoded)),
        );
        let (result, ()) = timeout(Duration::from_secs(12), async {
            tokio::join!(receiving, host_task)
        })
        .await
        .unwrap();
        result.unwrap();
        assert!(saw_host_statistics.get());
    }
}
