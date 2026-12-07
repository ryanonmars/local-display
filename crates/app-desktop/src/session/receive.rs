use super::{Request, SessionResult, wait_for_stop};
use core_video::pixel_buffer::CVPixelBuffer;
use display_platform_macos::stream::{Decoder, monotonic_ns};
use display_protocol::{Codec, Control, RejectReason, read_control, write_control};
use display_transport::{PairedEndpoint, PeerConnection, video::read_frame};
use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::watch,
    time::{sleep, timeout},
};

pub enum ViewState {
    Message(String),
    Frame(Arc<Picture>),
}

pub struct Picture {
    pub buffer: CVPixelBuffer,
    pub received: Instant,
    pub captured_ns: u64,
    pub sequence: u64,
}

// Published pixel buffers own a retained CoreVideo ref and are read-only after
// decode. The worker and native renderer retain their own references; neither
// locks or mutates pixel memory during sharing.
unsafe impl Send for Picture {}
unsafe impl Sync for Picture {}

pub type ViewSender = watch::Sender<ViewState>;

#[derive(Default)]
pub struct PaintMetrics {
    pub painted: AtomicU64,
    pub decode_to_scene_ns: AtomicU64,
    pub capture_to_scene_ns: AtomicU64,
    pub last_sequence: AtomicU64,
    pub paint_dropped: AtomicU64,
}

enum End {
    Stopped,
    Rejected(RejectReason),
}

pub async fn run(
    endpoint: PairedEndpoint,
    remote: SocketAddr,
    request: Request,
    mut stop: watch::Receiver<bool>,
    state: ViewSender,
    paint: Arc<PaintMetrics>,
    same_clock: bool,
) -> SessionResult {
    let mut retries = 0_u32;
    loop {
        state.send_replace(ViewState::Message(if retries == 0 {
            "Connecting…".into()
        } else {
            format!("Reconnecting (attempt {retries})…")
        }));
        let connection = tokio::select! {
            biased;
            _ = wait_for_stop(&mut stop) => return Ok(()),
            result = endpoint.connect(remote) => result,
        };
        let attempt = match connection {
            Ok(connection) => {
                let connected_at = Instant::now();
                let result =
                    receive_session(&connection, request, &mut stop, &state, &paint, same_clock)
                        .await;
                connection.close();
                if connected_at.elapsed() > Duration::from_secs(10) {
                    retries = 0;
                }
                result
            }
            Err(error) => Err(error.into()),
        };
        if *stop.borrow() {
            return Ok(());
        }
        match attempt {
            Ok(End::Stopped) => return Ok(()),
            Ok(End::Rejected(reason)) => {
                return Err(format!("host declined the session ({reason:?})").into());
            }
            Err(error) => {
                tracing::warn!(%error, "receiver connection ended");
                retries += 1;
                if retries > 5 {
                    return Err(error);
                }
                let retry = sleep(Duration::from_millis(300 * (1_u64 << (retries - 1))));
                tokio::select! {
                    _ = wait_for_stop(&mut stop) => return Ok(()),
                    _ = retry => {}
                }
            }
        }
    }
}

async fn receive_session(
    connection: &PeerConnection,
    request: Request,
    stop: &mut watch::Receiver<bool>,
    state: &ViewSender,
    paint: &PaintMetrics,
    same_clock: bool,
) -> SessionResult<End> {
    let (mut control_out, mut control_in, mut video) = tokio::select! {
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
        } => {
            let (out, input, reply) = result?;
            match reply {
                Control::Started { mode } if mode == request.mode => {},
                Control::Rejected { reason } => return Ok(End::Rejected(reason)),
                _ => return Err("host returned an unexpected start response".into()),
            }
            let video = connection.accept_video().await?;
            (out, input, video)
        },
    };

    state.send_replace(ViewState::Message("Waiting for the first frame…".into()));
    let mut decoder = Decoder::new()?;
    let mut started = false;
    let mut metrics = ReceiveMetrics::new(paint);
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    tick.tick().await;

    'media: loop {
        let reading = read_frame(&mut video);
        tokio::pin!(reading);
        let frame = loop {
            tokio::select! {
                biased;
                _ = wait_for_stop(stop) => break 'media,
                _ = tick.tick() => metrics.report(paint, connection, same_clock),
                result = &mut reading => break result?,
            }
        };
        metrics.bytes += frame.bytes.len() as u64;
        if !started && !frame.keyframe {
            continue;
        }
        started = true;
        if let Some(decoded) = decoder.decode(&frame.bytes)? {
            metrics.decoded += 1;
            metrics.capture_delay_ns += frame.capture_delay_ns.min(10_000_000_000);
            metrics.encode_ns += frame.encode_ns.min(10_000_000_000);
            metrics.decode_ns += decoded.decode_ns;
            let sequence = metrics.total_decoded + metrics.decoded;
            state.send_replace(ViewState::Frame(Arc::new(Picture {
                buffer: decoded.pixel_buffer,
                received: Instant::now(),
                captured_ns: frame.captured_ns,
                sequence: metrics.base_sequence.saturating_add(sequence),
            })));
        }
    }
    drop(video);
    let acknowledged = timeout(Duration::from_secs(8), async {
        write_control(&mut control_out, &Control::Stop {}).await?;
        if read_control(&mut control_in).await? != (Control::Stopped {}) {
            return Err("host did not acknowledge stop".into());
        }
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    })
    .await;
    if !matches!(acknowledged, Ok(Ok(()))) {
        tracing::debug!("stop was not acknowledged before disconnect");
    }
    Ok(End::Stopped)
}

struct ReceiveMetrics {
    previous: Instant,
    base_sequence: u64,
    total_decoded: u64,
    decoded: u64,
    bytes: u64,
    capture_delay_ns: u64,
    encode_ns: u64,
    decode_ns: u64,
    last_painted: u64,
    last_dropped: u64,
}

impl ReceiveMetrics {
    fn new(paint: &PaintMetrics) -> Self {
        Self {
            previous: Instant::now(),
            base_sequence: paint.last_sequence.load(Ordering::Relaxed),
            total_decoded: 0,
            decoded: 0,
            bytes: 0,
            capture_delay_ns: 0,
            encode_ns: 0,
            decode_ns: 0,
            last_painted: paint.painted.load(Ordering::Relaxed),
            last_dropped: paint.paint_dropped.load(Ordering::Relaxed),
        }
    }

    fn report(&mut self, paint: &PaintMetrics, connection: &PeerConnection, same_clock: bool) {
        let painted = paint.painted.load(Ordering::Relaxed);
        let dropped = paint.paint_dropped.load(Ordering::Relaxed);
        let elapsed = self.previous.elapsed().as_secs_f64();
        let divisor = self.decoded.max(1) as f64 * 1e6;
        tracing::info!(
            decode_fps = self.decoded as f64 / elapsed,
            paint_fps = (painted - self.last_painted) as f64 / elapsed,
            bitrate_mbps = self.bytes as f64 * 8.0 / elapsed / 1e6,
            sc_delivery_ms = self.capture_delay_ns as f64 / divisor,
            encode_ms = self.encode_ns as f64 / divisor,
            decode_ms = self.decode_ns as f64 / divisor,
            last_decode_to_scene_ms = paint.decode_to_scene_ns.load(Ordering::Relaxed) as f64 / 1e6,
            last_loopback_capture_to_scene_ms =
                same_clock.then(|| paint.capture_to_scene_ns.load(Ordering::Relaxed) as f64 / 1e6),
            rtt_ms = connection.rtt().as_secs_f64() * 1e3,
            paint_dropped = dropped - self.last_dropped,
            "receiver performance"
        );
        self.previous = Instant::now();
        self.total_decoded += self.decoded;
        self.decoded = 0;
        self.bytes = 0;
        self.capture_delay_ns = 0;
        self.encode_ns = 0;
        self.decode_ns = 0;
        self.last_painted = painted;
        self.last_dropped = dropped;
    }
}

pub fn note_paint(paint: &PaintMetrics, picture: &Picture, same_clock: bool) {
    let last = paint
        .last_sequence
        .swap(picture.sequence, Ordering::Relaxed);
    if last == picture.sequence {
        return;
    }
    paint.painted.fetch_add(1, Ordering::Relaxed);
    paint
        .paint_dropped
        .fetch_add(picture.sequence.saturating_sub(last + 1), Ordering::Relaxed);
    paint.decode_to_scene_ns.store(
        picture.received.elapsed().as_nanos() as u64,
        Ordering::Relaxed,
    );
    if same_clock {
        paint.capture_to_scene_ns.store(
            monotonic_ns().saturating_sub(picture.captured_ns),
            Ordering::Relaxed,
        );
    }
}
