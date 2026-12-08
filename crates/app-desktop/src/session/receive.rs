#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
pub(super) mod windows;

#[cfg(target_os = "macos")]
pub use macos::*;

use super::{ReceiverProgress, Request, SessionResult, wait_for_stop};
use display_protocol::{Codec, Control, DisplayMode, RejectReason, read_control, write_control};
use display_transport::{
    PairedEndpoint, PeerConnection,
    video::{VideoFrame, read_frame},
};
use std::{
    future::pending,
    net::SocketAddr,
    time::{Duration, Instant},
};
use tokio::{
    sync::watch,
    time::{MissedTickBehavior, sleep, timeout},
};

#[derive(Default)]
struct Activity {
    decoded: u32,
    decode_ns: u64,
}

struct SinkReport {
    frames: u64,
    dropped: u64,
    decode_to_scene_ms: Option<f64>,
    render_ms: Option<f64>,
    loopback_capture_to_scene_ms: Option<f64>,
}

trait Sink: Sized {
    const EVENT_INTERVAL: Option<Duration> = None;

    fn decode(&mut self, frame: VideoFrame) -> SessionResult<Activity>;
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

async fn run_with<S: Sink>(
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
                let connected_at = Instant::now();
                let result =
                    receive_session(&connection, request, &mut stop, &mut status, &mut start).await;
                connection.close();
                if connected_at.elapsed() > Duration::from_secs(10) {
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
    let mode = match reply {
        Control::Started { mode } if mode == request.mode => mode,
        Control::Rejected { reason } => return Ok(End::Rejected(reason)),
        _ => return Err("host returned an unexpected start response".into()),
    };

    // Accepting the media stream can wait for its first frame on the wire.
    let mut video = tokio::select! {
        biased;
        _ = wait_for_stop(stop) => {
            status(ReceiverProgress::Disconnecting);
            return stop_session(&mut control_out, &mut control_in).await;
        }
        result = connection.accept_video() => result?,
    };
    status(ReceiverProgress::WaitingForFrame);
    let mut sink = match start(mode) {
        Ok(sink) => sink,
        Err(error) => {
            drop(video);
            let _ = stop_session(&mut control_out, &mut control_in).await;
            return Ok(End::SetupFailed(error));
        }
    };
    status(ReceiverProgress::Connected(mode));
    let mut started = false;
    let mut metrics = ReceiveMetrics::new(connection);
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    tick.tick().await;
    let mut events = S::EVENT_INTERVAL.map(|duration| {
        let mut interval = tokio::time::interval(duration);
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        interval
    });

    let stopped_by_peer = {
        let control = read_control(&mut control_in);
        tokio::pin!(control);
        'media: loop {
            let reading = read_frame(&mut video);
            tokio::pin!(reading);
            let frame = loop {
                tokio::select! {
                    biased;
                    _ = wait_for_stop(stop) => break 'media false,
                    result = &mut control => {
                        if result? == (Control::Stopped {}) {
                            break 'media true;
                        }
                        return Err("unexpected control message in running session".into());
                    }
                    _ = tick.tick() => {
                        let report = metrics.report(connection);
                        let present = sink.report(&report);
                        report.log(&present);
                        if started {
                            status(ReceiverProgress::Statistics {
                                mode,
                                frame_fps: present.frames as f64 / report.elapsed,
                                bitrate_mbps: report.bitrate_mbps,
                                rtt_ms: report.path.rtt.as_secs_f64() * 1e3,
                            });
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
                        metrics.note_activity(activity);
                    }
                    result = &mut reading => break result?,
                }
            };
            metrics.bytes += frame.bytes.len() as u64;
            if !started && !frame.keyframe {
                continue;
            }
            started = true;
            metrics.frames += 1;
            metrics.capture_delay_ns += frame.capture_delay_ns.min(10_000_000_000);
            metrics.encode_ns += frame.encode_ns.min(10_000_000_000);
            metrics.note_activity(sink.decode(frame)?);
        }
    };
    drop(sink);
    if stopped_by_peer {
        Ok(End::Stopped)
    } else {
        status(ReceiverProgress::Disconnecting);
        stop_session(&mut control_out, &mut control_in).await
    }
}

async fn stop_session(
    control_out: &mut display_transport::SendStream,
    control_in: &mut display_transport::RecvStream,
) -> SessionResult<End> {
    let acknowledged = timeout(Duration::from_secs(8), async {
        write_control(control_out, &Control::Stop {}).await?;
        if read_control(control_in).await? != (Control::Stopped {}) {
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
    path: display_transport::PathMetrics,
    decoded: u64,
    frames: u64,
    bytes: u64,
    capture_delay_ns: u64,
    encode_ns: u64,
    decode_ns: u64,
}

struct Report {
    elapsed: f64,
    decode_fps: f64,
    bitrate_mbps: f64,
    sc_delivery_ms: f64,
    encode_ms: f64,
    decode_ms: f64,
    path: display_transport::PathMetrics,
    sent_packets: u64,
    lost_packets: u64,
    rtt_delta_ms: f64,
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
            encode_ns: 0,
            decode_ns: 0,
        }
    }

    fn note_activity(&mut self, activity: Activity) {
        self.decoded += u64::from(activity.decoded);
        self.decode_ns += activity.decode_ns;
    }

    fn report(&mut self, connection: &PeerConnection) -> Report {
        let elapsed = self.previous.elapsed().as_secs_f64();
        let frame_divisor = self.frames.max(1) as f64 * 1e6;
        let decode_divisor = self.decoded.max(1) as f64 * 1e6;
        let path = connection.path_metrics();
        let report = Report {
            elapsed,
            decode_fps: self.decoded as f64 / elapsed,
            bitrate_mbps: self.bytes as f64 * 8.0 / elapsed / 1e6,
            sc_delivery_ms: self.capture_delay_ns as f64 / frame_divisor,
            encode_ms: self.encode_ns as f64 / frame_divisor,
            decode_ms: self.decode_ns as f64 / decode_divisor,
            path,
            sent_packets: path.sent_packets.saturating_sub(self.path.sent_packets),
            lost_packets: path.lost_packets.saturating_sub(self.path.lost_packets),
            rtt_delta_ms: path.rtt.abs_diff(self.path.rtt).as_secs_f64() * 1e3,
        };
        *self = Self::new(connection);
        report
    }
}

impl Report {
    fn log(&self, present: &SinkReport) {
        tracing::info!(
            decode_fps = self.decode_fps,
            paint_fps = present.frames as f64 / self.elapsed,
            bitrate_mbps = self.bitrate_mbps,
            sc_delivery_ms = self.sc_delivery_ms,
            encode_ms = self.encode_ms,
            decode_ms = self.decode_ms,
            last_decode_to_scene_ms = present.decode_to_scene_ms,
            render_submit_ms = present.render_ms,
            last_loopback_capture_to_scene_ms = present.loopback_capture_to_scene_ms,
            rtt_ms = self.path.rtt.as_secs_f64() * 1e3,
            interval_rtt_delta_ms = self.rtt_delta_ms,
            path_sent_packets = self.sent_packets,
            path_lost_packets = self.lost_packets,
            congestion_window_bytes = self.path.congestion_window,
            paint_dropped = present.dropped,
            "receiver performance"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use display_protocol::SessionKind;
    use display_transport::{Identity, TrustedPeer, fingerprint, video::write_frame};
    use std::cell::Cell;

    struct CountingSink<'a>(&'a Cell<u8>);

    impl Sink for CountingSink<'_> {
        fn decode(&mut self, frame: VideoFrame) -> SessionResult<Activity> {
            assert!(frame.keyframe, "dependent frame arrived before a keyframe");
            self.0.set(self.0.get() + 1);
            Ok(Activity::default())
        }

        fn report(&mut self, _: &Report) -> SinkReport {
            unreachable!("this test stops before the first report")
        }
    }

    #[tokio::test]
    async fn receiver_waits_for_a_keyframe_and_acknowledges_a_local_disconnect() {
        let host = Identity::generate().unwrap();
        let receiver = Identity::generate().unwrap();
        let pin = |identity: &Identity| {
            let certificate = identity.certificate_der();
            TrustedPeer::verify(certificate, fingerprint(certificate)).unwrap()
        };
        let bind = SocketAddr::from(([127, 0, 0, 1], 0));
        let host_endpoint = PairedEndpoint::bind(bind, &host, &pin(&receiver)).unwrap();
        let receiver_endpoint = PairedEndpoint::bind(bind, &receiver, &pin(&host)).unwrap();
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
}
