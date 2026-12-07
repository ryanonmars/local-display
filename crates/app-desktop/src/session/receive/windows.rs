use super::{Activity, Report, Sink, SinkReport, run_with};
use crate::session::{Request, SessionResult};
use display_platform_windows::receiver::{FrameResult, Receiver};
use display_transport::{PairedEndpoint, video::VideoFrame};
use std::{cell::RefCell, net::SocketAddr, time::Duration};
use tokio::sync::watch;

pub async fn run(
    endpoint: PairedEndpoint,
    remote: &[SocketAddr],
    request: Request,
    stop: watch::Receiver<bool>,
    status: impl FnMut(String),
) -> SessionResult {
    let status = RefCell::new(status);
    run_with(
        endpoint,
        remote,
        request,
        stop,
        |message| status.borrow_mut()(message),
        |mode| {
            let receiver = Receiver::new(
                u32::from(mode.width),
                u32::from(mode.height),
                mode.refresh_millihertz / 1000,
            )?;
            status.borrow_mut()(format!(
                "Receiving {} × {} at {} Hz",
                mode.width,
                mode.height,
                mode.refresh_millihertz / 1000,
            ));
            Ok(WindowsSink {
                receiver,
                status: &status,
                presented: 0,
                dropped: 0,
                render_ns: 0,
            })
        },
    )
    .await
}

struct WindowsSink<'a, F> {
    receiver: Receiver,
    status: &'a RefCell<F>,
    presented: u64,
    dropped: u64,
    render_ns: u64,
}

impl<F: FnMut(String)> WindowsSink<'_, F> {
    fn record(&mut self, result: FrameResult) -> Activity {
        self.presented += u64::from(result.presented);
        self.dropped += u64::from(result.dropped);
        self.render_ns += result.render_ns;
        Activity {
            decoded: result.decoded,
            decode_ns: result.decode_ns,
        }
    }
}

impl<F: FnMut(String)> Sink for WindowsSink<'_, F> {
    const EVENT_INTERVAL: Option<Duration> = Some(Duration::from_millis(8));

    fn decode(&mut self, frame: VideoFrame) -> SessionResult<Activity> {
        let result = self
            .receiver
            .decode_and_present(&frame.bytes, frame.keyframe)?;
        Ok(self.record(result))
    }

    fn poll(&mut self) -> SessionResult<Option<Activity>> {
        if !self.receiver.pump_events() {
            return Ok(None);
        }
        let result = self.receiver.poll_frames()?;
        Ok(Some(self.record(result)))
    }

    fn report(&mut self, report: &Report) -> SinkReport {
        let divisor = self.presented.max(1) as f64 * 1e6;
        self.status.borrow_mut()(format!(
            "{:.0} FPS · {:.1} Mbps · {:.0} ms RTT",
            self.presented as f64 / report.elapsed,
            report.bitrate_mbps,
            report.path.rtt.as_secs_f64() * 1000.0,
        ));
        let present = SinkReport {
            frames: self.presented,
            dropped: self.dropped,
            decode_to_scene_ms: None,
            render_ms: Some(self.render_ns as f64 / divisor),
            loopback_capture_to_scene_ms: None,
        };
        self.presented = 0;
        self.dropped = 0;
        self.render_ns = 0;
        present
    }
}
