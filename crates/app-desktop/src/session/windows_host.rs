//! Each accepted offer owns one capture thread and one bounded video queue.
use super::{HostProgress, Request, SessionResult, finish_control, wait_for_stop};
#[cfg(windows)]
use display_platform_windows::host::Capture;
use display_protocol::{
    Codec, Control, HostStatistics, RejectReason, SessionStatistics, read_control, write_control,
};
use display_receiver::statistics::{
    CONTROL_TIMEOUT, ControlOutput, REPORT_INTERVAL, average_us, milli_rate, path_sample,
};
use display_transport::{
    PeerConnection,
    video::{VideoFrame, write_frame},
};
use std::{
    cell::Cell,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicIsize},
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, watch},
    time::timeout,
};

fn stage(request: Request, message: &str) {
    if request.kind == display_protocol::SessionKind::Extend {
        #[cfg(windows)]
        crate::local_diagnostics::extend_log(message);
        #[cfg(not(windows))]
        tracing::info!("{message}");
    }
}

pub(super) struct Authorization {
    pub pin: [u8; 32],
    #[cfg(windows)]
    pub label: String,
    #[cfg(windows)]
    pub enabled: watch::Receiver<bool>,
}

pub(super) fn supported(request: Request) -> bool {
    display_core::config::supports_desktop_mode(request.mode)
        || (request.kind == display_protocol::SessionKind::Extend
            && request.mode.matches_presets(
                &display_protocol::TABLET_EXTENSIONS,
                &display_protocol::REFRESH_RATES,
            ))
}

// Stable across address changes. Zero represents a mirror. The driver rejects
// an already-live serial rather than sharing a monitor on a hash collision.
fn display_id(kind: display_protocol::SessionKind, pin: &[u8; 32]) -> u32 {
    if kind == display_protocol::SessionKind::Mirror {
        return 0;
    }
    let digest = display_transport::fingerprint(pin);
    u32::from_le_bytes(digest[..4].try_into().unwrap()).max(1)
}

#[cfg(windows)]
pub(super) async fn serve(
    receiver: &mut display_transport::media_listener::MediaReceiver,
    mut stop: watch::Receiver<bool>,
    request: Request,
    progress: &watch::Sender<HostProgress>,
    authorization: &Authorization,
) -> SessionResult {
    loop {
        stage(request, "Waiting for authenticated media connection");
        let peer = tokio::select! {
            _ = wait_for_stop(&mut stop) => return Ok(()),
            result = timeout(Duration::from_secs(15),receiver.accept()) => result
                .map_err(|_| "Receiver accepted but did not open the media connection within 15 seconds.")?
                .map_err(|e| format!("Media connection failed: {e}"))?,
        };
        let result = session(&peer, &mut stop, request, progress, authorization, capture).await;
        peer.close();
        if let Err(error) = &result {
            stage(request, &format!("Media session error: {error}"));
        }
        match result {
            Ok(()) => return Ok(()),
            Err(error)
                if matches!(*progress.borrow(), HostProgress::Active { .. }) && !*stop.borrow() =>
            {
                tracing::warn!(%error,"Windows display interrupted");
                progress.send_replace(HostProgress::Interrupted);
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(windows)]
fn capture(
    request: Request,
    frames: mpsc::Sender<VideoFrame>,
    keyframe: Arc<AtomicBool>,
    serial: u32,
    monitor: Arc<AtomicIsize>,
) -> Result<(), String> {
    let mode = request.mode;
    let (w, h, hz) = (
        mode.width.into(),
        mode.height.into(),
        mode.refresh_millihertz / 1000,
    );
    let mut source = match request.kind {
        display_protocol::SessionKind::Mirror => Capture::start(w, h, hz)?,
        display_protocol::SessionKind::Extend => {
            let (source, handle) = Capture::extend(serial, w, h, hz)?;
            monitor.store(handle, std::sync::atomic::Ordering::Release);
            source
        }
    };
    let epoch = Instant::now();
    let mut started = false;
    while !frames.is_closed() {
        if let Some(frame) =
            source.next_frame(keyframe.swap(false, std::sync::atomic::Ordering::Relaxed))?
        {
            started |= frame.keyframe;
            if started
                && frames
                    .blocking_send(VideoFrame {
                        keyframe: frame.keyframe,
                        captured_ns: epoch.elapsed().as_nanos() as u64,
                        capture_delay_ns: 0,
                        encode_ns: 0,
                        bytes: frame.avcc,
                    })
                    .is_err()
            {
                break;
            }
        }
    }
    Ok(())
}

async fn session(
    peer: &PeerConnection,
    stop: &mut watch::Receiver<bool>,
    request: Request,
    progress: &watch::Sender<HostProgress>,
    authorization: &Authorization,
    capture: impl FnOnce(
        Request,
        mpsc::Sender<VideoFrame>,
        Arc<AtomicBool>,
        u32,
        Arc<AtomicIsize>,
    ) -> Result<(), String>
    + Send
    + 'static,
) -> SessionResult {
    stage(request, "Media connected. Waiting for H.264 start request");
    let (mut out, mut input, start) = tokio::select! {
        _=wait_for_stop(stop)=>return Ok(()),
        result=timeout(CONTROL_TIMEOUT,async {
            let (out,mut input)=peer.accept_control().await?;
            let start=read_control(&mut input).await?;
            Ok::<_,Box<dyn std::error::Error+Send+Sync>>((out,input,start))
        })=>result.map_err(|_| "Timed out waiting for the receiver’s H.264 start request.")?
            .map_err(|e| format!("Reading the receiver’s start request failed: {e}"))?,
    };
    let Request { kind, mode } = request;
    if !supported(request)
        || !matches!(start,Control::Start{kind:k,mode:m,codec:Codec::H264} if k==kind && m==mode)
    {
        stage(
            request,
            "Rejected start request. Mode or session kind differs from invitation.",
        );
        return finish_control(
            &mut out,
            &Control::Rejected {
                reason: RejectReason::Unsupported,
            },
        )
        .await;
    }
    let serial = display_id(kind, &authorization.pin);
    let active = |statistics| {
        progress.send_replace(HostProgress::Active {
            display_id: serial,
            kind,
            mode,
            link: "Local network",
            statistics: Arc::new(statistics),
        });
    };
    let keyframe = Arc::new(AtomicBool::new(true));
    let (tx, mut frames) = mpsc::channel(1);
    let worker_key = keyframe.clone();
    let monitor = Arc::new(AtomicIsize::new(0));
    let worker_monitor = monitor.clone();
    stage(request, "Start request matched. Starting capture worker");
    let worker = tokio::task::spawn_blocking(move || {
        capture(request, tx, worker_key, serial, worker_monitor)
    });
    let result: SessionResult = async {
        let first = tokio::select! {
            _ = wait_for_stop(stop) => return Ok(()),
            _ = peer.closed() => return Err("Receiver disconnected during startup.".into()),
            first = timeout(Duration::from_secs(20), frames.recv()) => first,
        };
        let Ok(Some(first)) = first else {
            let reason = if first.is_err() {
                "Timed out waiting for the first encoded keyframe after 20 seconds."
            } else {
                "Capture ended before the first encoded keyframe."
            };
            stage(request, reason);
            let rejection = Control::Rejected {
                reason: RejectReason::PlatformFailure,
            };
            finish_control(&mut out, &rejection).await?;
            return Err(reason.into());
        };
        stage(request, "First keyframe ready. Acknowledging display start");
        timeout(
            CONTROL_TIMEOUT,
            write_control(&mut out, &Control::Started { mode }),
        )
        .await
        .map_err(|_| "Display start acknowledgement timed out.")?
        .map_err(|e| format!("Display start acknowledgement failed: {e}"))?;
        let mut video = timeout(CONTROL_TIMEOUT, peer.open_video())
            .await
            .map_err(|_| "Video stream opening timed out.")?
            .map_err(|e| format!("Opening video stream failed: {e}"))?;
        #[cfg(windows)]
        let _input = if serial != 0 {
            super::windows_input::start(
                peer,
                serial,
                monitor.load(std::sync::atomic::Ordering::Acquire),
                authorization.label.clone(),
                authorization.pin,
                authorization.enabled.clone(),
            )
        } else {
            None
        };
        active(SessionStatistics::default());
        let negotiated = peer.supports_session_statistics();
        let receiver = Cell::new(None);
        let controls = async {
            loop {
                match read_control(&mut input).await? {
                    Control::Stop {} => return SessionResult::Ok(()),
                    Control::RequestKeyframe {} => {
                        keyframe.store(true, std::sync::atomic::Ordering::Relaxed)
                    }
                    Control::ReceiverStatistics { statistics } if negotiated => {
                        receiver.set(Some(statistics))
                    }
                    _ => return Err("Unexpected receiver control.".into()),
                }
            }
        };
        let mut output = ControlOutput::default();
        let transmit = async {
            let mut sample = Sample::default();
            let mut previous = peer.path_metrics();
            let started = Instant::now();
            let mut last = started;
            let mut report = tokio::time::interval(REPORT_INTERVAL);
            report.tick().await;
            let mut pending = Some(first);
            let mut initial = true;
            while pending.is_some() || !frames.is_closed() || !frames.is_empty() {
                let frame = match pending.take() {
                    Some(frame) => Some(frame),
                    None => tokio::select! {
                        _ = report.tick() => None,
                        frame = frames.recv() => Some(frame.ok_or("Capture stopped.")?),
                    },
                };
                if let Some(frame) = frame {
                    let begin = Instant::now();
                    timeout(CONTROL_TIMEOUT, write_frame(&mut video, &frame))
                        .await
                        .map_err(|_| "Video transmission timed out.")?
                        .map_err(|e| format!("Video transmission failed: {e}"))?;
                    if initial {
                        stage(request, "First keyframe written to the QUIC video stream");
                        initial = false;
                    }
                    sample.count += 1;
                    sample.bytes += frame.bytes.len() as u64;
                    sample.write_ns += begin.elapsed().as_nanos() as u64;
                    continue;
                }
                let now = Instant::now();
                let path = peer.path_metrics();
                let elapsed = (now - last).as_secs_f64();
                let statistics = HostStatistics {
                    elapsed_secs: started.elapsed().as_secs(),
                    transmitted_millifps: milli_rate(sample.count, elapsed),
                    video_bps: (sample.bytes as f64 * 8.0 / elapsed) as u64,
                    hardware_encoder: Some(true),
                    send_write_us: average_us(sample.write_ns, sample.count),
                    transport_queue_depth: Some(frames.len() as u32),
                    path: path_sample(path, previous),
                    ..Default::default()
                };
                active(SessionStatistics {
                    host: Some(statistics),
                    receiver: receiver.get(),
                });
                last = now;
                previous = path;
                sample = Sample::default();
                if negotiated {
                    output
                        .send(&mut out, &Control::HostStatistics { statistics })
                        .await?;
                }
            }
            SessionResult::Err("Capture stopped.".into())
        };
        tokio::select! {
            _ = wait_for_stop(stop) => {},
            _ = peer.closed() => return Err("Receiver disconnected.".into()),
            result = controls => result?,
            result = transmit => return result,
        }
        output.flush(&mut out).await?;
        finish_control(&mut out, &Control::Stopped {}).await
    }
    .await;
    drop(frames);
    let outcome = worker.await?;
    stage(request, "Capture worker exited");
    outcome?;
    result
}

#[derive(Default)]
struct Sample {
    count: u64,
    bytes: u64,
    write_ns: u64,
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::session::{DEFAULT_MODE, LOOPBACK, pin};
    use display_protocol::SessionKind;
    use display_transport::{Identity, PairedEndpoint, video::read_frame};

    #[test]
    fn virtual_ids_follow_trust_and_ipad_modes_are_extend_only() {
        let a = display_id(SessionKind::Extend, &[1; 32]);
        assert_ne!(a, 0);
        assert_eq!(a, display_id(SessionKind::Extend, &[1; 32]));
        assert_ne!(a, display_id(SessionKind::Extend, &[2; 32]));
        assert_eq!(0, display_id(SessionKind::Mirror, &[1; 32]));
        for (width, height) in display_protocol::TABLET_EXTENSIONS {
            let mode = display_protocol::DisplayMode {
                width,
                height,
                ..DEFAULT_MODE
            };
            assert!(supported(Request {
                kind: SessionKind::Extend,
                mode
            }));
            assert!(!supported(Request {
                kind: SessionKind::Mirror,
                mode
            }));
        }
    }

    #[tokio::test]
    async fn extend_startup_failure_releases_worker_and_reports_the_original_stage() {
        let a = Identity::generate().unwrap();
        let b = Identity::generate().unwrap();
        let host = PairedEndpoint::bind(LOOPBACK, &a, &pin(&b).unwrap()).unwrap();
        let client = PairedEndpoint::bind(LOOPBACK, &b, &pin(&a).unwrap()).unwrap();
        let request = Request {
            kind: SessionKind::Extend,
            mode: DEFAULT_MODE,
        };
        let (progress, _rx) = watch::channel(HostProgress::Starting);
        let (_stop, mut stop) = watch::channel(false);
        let (released, mut done) = tokio::sync::oneshot::channel();
        let serving = async {
            let peer = host.accept().await.unwrap();
            let error = session(
                &peer,
                &mut stop,
                request,
                &progress,
                &Authorization { pin: [1; 32] },
                move |_, frames, _, _, _| {
                    drop(frames);
                    released.send(()).unwrap();
                    Err("Monitor activation timed out".into())
                },
            )
            .await
            .unwrap_err();
            assert_eq!(error.to_string(), "Monitor activation timed out");
            assert!(done.try_recv().is_ok());
            assert!(matches!(*progress.borrow(), HostProgress::Starting));
        };
        let receiving = async {
            let peer = client.connect(host.local_addr().unwrap()).await.unwrap();
            let (mut out, mut input) = peer.open_control().await.unwrap();
            write_control(
                &mut out,
                &Control::Start {
                    kind: request.kind,
                    mode: request.mode,
                    codec: Codec::H264,
                },
            )
            .await
            .unwrap();
            assert_eq!(
                read_control(&mut input).await.unwrap(),
                Control::Rejected {
                    reason: RejectReason::PlatformFailure
                }
            );
            assert_eq!(input.read(&mut [0; 1]).await.unwrap(), None);
        };
        timeout(Duration::from_secs(6), async {
            tokio::join!(serving, receiving)
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn exact_offer_precedes_capture_and_both_modes_join_backpressured_workers() {
        for (offered, requested) in [
            (SessionKind::Mirror, SessionKind::Extend),
            (SessionKind::Extend, SessionKind::Mirror),
            (SessionKind::Mirror, SessionKind::Mirror),
            (SessionKind::Extend, SessionKind::Extend),
        ] {
            let changed = offered != requested;
            let a = Identity::generate().unwrap();
            let b = Identity::generate().unwrap();
            let host = PairedEndpoint::bind(LOOPBACK, &a, &pin(&b).unwrap()).unwrap();
            let client = PairedEndpoint::bind(LOOPBACK, &b, &pin(&a).unwrap()).unwrap();
            let request = Request {
                kind: offered,
                mode: DEFAULT_MODE,
            };
            let (progress, _rx) = watch::channel(HostProgress::Starting);
            let (_stop, mut stop) = watch::channel(false);
            let (done, mut finished) = tokio::sync::oneshot::channel();
            let serving = async {
                let peer = host.accept().await.unwrap();
                session(
                    &peer,
                    &mut stop,
                    request,
                    &progress,
                    &Authorization { pin: [1; 32] },
                    move |_, frames, _, serial, _| {
                        assert!(!changed);
                        assert_eq!(serial, display_id(offered, &[1; 32]));
                        while frames
                            .blocking_send(VideoFrame {
                                keyframe: true,
                                captured_ns: 1,
                                capture_delay_ns: 0,
                                encode_ns: 0,
                                bytes: vec![1, 2, 3],
                            })
                            .is_ok()
                        {}
                        done.send(()).unwrap();
                        Ok(())
                    },
                )
                .await
                .unwrap();
            };
            let receiving = async {
                let peer = client.connect(host.local_addr().unwrap()).await.unwrap();
                let (mut out, mut input) = peer.open_control().await.unwrap();
                let mode = request.mode;
                let kind = requested;
                write_control(
                    &mut out,
                    &Control::Start {
                        kind,
                        mode,
                        codec: Codec::H264,
                    },
                )
                .await
                .unwrap();
                let reply = read_control(&mut input).await.unwrap();
                if changed {
                    assert_eq!(
                        reply,
                        Control::Rejected {
                            reason: RejectReason::Unsupported
                        }
                    );
                } else {
                    assert_eq!(reply, Control::Started { mode });
                    let mut video = peer.accept_video().await.unwrap();
                    assert!(read_frame(&mut video).await.unwrap().keyframe);
                    write_control(&mut out, &Control::Stop {}).await.unwrap();
                    assert_eq!(read_control(&mut input).await.unwrap(), Control::Stopped {});
                }
                assert_eq!(input.read(&mut [0; 1]).await.unwrap(), None);
            };
            timeout(Duration::from_secs(6), async {
                tokio::join!(serving, receiving)
            })
            .await
            .unwrap();
            assert_eq!(finished.try_recv().is_ok(), !changed);
        }
    }
}
