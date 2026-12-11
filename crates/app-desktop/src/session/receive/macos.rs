use crate::session::statistics::ProcessUsage;
use core_video::pixel_buffer::CVPixelBuffer;
use display_platform_macos::stream::{Decoder, monotonic_ns};
use display_protocol::Presentation;
use display_receiver::{
    Activity, ReceiverProgress, Report, Request, SessionResult, Sink, SinkReport, run_with,
};
use display_transport::{PairedEndpoint, video::VideoFrame};
use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};
use tokio::sync::watch;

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

#[derive(Clone, Copy)]
pub struct ReceiverStats {
    pub scene_fps: f64,
    pub bitrate_mbps: f64,
    pub rtt_ms: f64,
    pub decode_ms: Option<f64>,
    pub scene_ms: Option<f64>,
    pub dropped: u64,
}

#[derive(Default)]
pub struct PaintMetrics {
    pub painted: AtomicU64,
    pub decode_to_scene_ns: AtomicU64,
    pub capture_to_scene_ns: AtomicU64,
    pub last_sequence: AtomicU64,
    pub paint_dropped: AtomicU64,
    pub stats: watch::Sender<Option<ReceiverStats>>,
}

pub async fn run(
    endpoint: PairedEndpoint,
    remote: SocketAddr,
    request: Request,
    stop: watch::Receiver<bool>,
    state: ViewSender,
    paint: Arc<PaintMetrics>,
    same_clock: bool,
) -> SessionResult {
    run_with_status(
        endpoint,
        &[remote],
        request,
        stop,
        (state, paint),
        same_clock,
        |_| {},
    )
    .await
}

pub async fn run_with_status(
    endpoint: PairedEndpoint,
    routes: &[SocketAddr],
    request: Request,
    stop: watch::Receiver<bool>,
    video: (ViewSender, Arc<PaintMetrics>),
    same_clock: bool,
    mut status: impl FnMut(ReceiverProgress),
) -> SessionResult {
    let (state, paint) = video;
    run_with(
        endpoint,
        routes,
        request,
        stop,
        |progress| match progress {
            ReceiverProgress::Connecting
            | ReceiverProgress::Reconnecting(_)
            | ReceiverProgress::WaitingForFrame => {
                paint.stats.send_replace(None);
                let message = progress.to_string();
                status(progress);
                state.send_replace(ViewState::Message(message));
            }
            ReceiverProgress::Connected(_)
            | ReceiverProgress::Disconnecting
            | ReceiverProgress::Statistics { .. } => {
                status(progress);
            }
        },
        |_| MacSink::new(state.clone(), paint.clone(), same_clock),
    )
    .await
}

struct MacSink {
    decoder: Decoder,
    state: ViewSender,
    paint: Arc<PaintMetrics>,
    same_clock: bool,
    started_at: u64,
    sequence: u64,
    last_painted: u64,
    last_dropped: u64,
    process: ProcessUsage,
}

impl MacSink {
    fn new(state: ViewSender, paint: Arc<PaintMetrics>, same_clock: bool) -> SessionResult<Self> {
        let started_at = paint.last_sequence.load(Ordering::Relaxed);
        Ok(Self {
            decoder: Decoder::new()?,
            state,
            started_at,
            sequence: started_at,
            last_painted: paint.painted.load(Ordering::Relaxed),
            last_dropped: paint.paint_dropped.load(Ordering::Relaxed),
            paint,
            same_clock,
            process: ProcessUsage::begin(),
        })
    }
}

impl Sink for MacSink {
    fn decode(&mut self, frame: VideoFrame, _: std::time::Duration) -> SessionResult<Activity> {
        let Some(decoded) = self.decoder.decode(&frame.bytes)? else {
            return Ok(Activity::default());
        };
        self.sequence = self.sequence.saturating_add(1);
        self.state.send_replace(ViewState::Frame(Arc::new(Picture {
            buffer: decoded.pixel_buffer,
            received: Instant::now(),
            captured_ns: frame.captured_ns,
            sequence: self.sequence,
        })));
        Ok(Activity {
            decoded: 1,
            decode_ns: decoded.decode_ns,
            decode_samples: 1,
        })
    }

    fn report(&mut self, metrics: &Report) -> SinkReport {
        let painted = self.paint.painted.load(Ordering::Relaxed);
        let dropped = self.paint.paint_dropped.load(Ordering::Relaxed);
        let frames = painted.saturating_sub(self.last_painted);
        let elapsed = metrics.elapsed_seconds();
        let (cpu_one_core_millipercent, resident_bytes) = self.process.sample(elapsed);
        let report = SinkReport {
            frames,
            observed_dxgi_updates: None,
            dropped: dropped.saturating_sub(self.last_dropped),
            decode_to_scene_ms: (frames > 0)
                .then(|| self.paint.decode_to_scene_ns.load(Ordering::Relaxed) as f64 / 1e6),
            render_ms: None,
            loopback_capture_to_scene_ms: (self.same_clock && frames > 0)
                .then(|| self.paint.capture_to_scene_ns.load(Ordering::Relaxed) as f64 / 1e6),
            decoder_input: None,
            decoder_queue_high_water: None,
            presentation: Presentation::SceneSubmitted,
            // VideoToolbox verifies the hardware path before yielding a frame.
            hardware_decoder: (self.sequence != self.started_at).then_some(true),
            cpu_one_core_millipercent,
            resident_bytes,
        };
        self.last_painted = painted;
        self.last_dropped = dropped;
        if self.sequence != self.started_at {
            self.paint.stats.send_replace(Some(ReceiverStats {
                scene_fps: report.frames as f64 / elapsed,
                bitrate_mbps: metrics.bitrate_mbps,
                rtt_ms: metrics.path.rtt.as_secs_f64() * 1e3,
                decode_ms: metrics.decode_ms,
                scene_ms: report.decode_to_scene_ms.filter(|_| report.frames > 0),
                dropped: report.dropped,
            }));
        }
        report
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
