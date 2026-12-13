//! Opt-in loopback experiment. No native display, real decoder or physical pointer.
//! Run with --ignored --nocapture. All timestamps share one process clock.
use display_protocol::{
    Codec, Control, DisplayMode, Presentation, SessionKind, read_control, write_control,
};
use display_receiver::{Activity, Report, Request, SessionResult, Sink, SinkReport, run_with};
use display_transport::{
    Identity, PairedEndpoint, TrustedPeer,
    cursor::{self, Event, Position, Shape},
    feedback::{Outcome, Sequence},
    fingerprint,
    video::{VideoFrame, read_frame, write_frame},
};
use std::{
    net::SocketAddr,
    thread,
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::{sleep_until, timeout},
};

const MODE: DisplayMode = DisplayMode {
    width: 1280,
    height: 720,
    refresh_millihertz: 60_000,
};

#[derive(Clone)]
struct Probe {
    positions: mpsc::Sender<(Position, Instant)>,
    started: mpsc::Sender<Instant>,
}

impl Sink for Probe {
    const SYNCHRONOUS_OUTPUT: bool = true;

    fn cursor_listener(&self) -> Option<Box<dyn FnMut(Event)>> {
        let tx = self.positions.clone();
        Some(Box::new(move |event| {
            if let Event::Position(p) = event {
                tx.try_send((p, Instant::now())).unwrap();
            }
        }))
    }

    fn decode(&mut self, frame: VideoFrame, _: Duration) -> SessionResult<Activity> {
        // A controlled synchronous sink hold. No real H.264 payload.
        let hold_ms = u16::from_be_bytes(frame.bytes.try_into().unwrap());
        self.started.try_send(Instant::now()).unwrap();
        thread::sleep(Duration::from_millis(hold_ms.into()));
        Ok(Activity {
            decoded: 1,
            ..Activity::default()
        })
    }

    fn report(&mut self, _: &Report) -> SinkReport {
        SinkReport {
            frames: 0,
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

// Deliberately minimal comparator. Keep at most one synthetic input in service,
// preserve ordered, post-completion receipts and poll the real cursor concurrently.
async fn worker(endpoint: PairedEndpoint, addr: SocketAddr, probe: Probe) -> SessionResult {
    let peer = endpoint.connect(addr).await?;
    let (mut tx, mut rx) = peer.open_control().await?;
    write_control(
        &mut tx,
        &Control::Start {
            mode: MODE,
            kind: SessionKind::Extend,
            codec: Codec::H264,
        },
    )
    .await?;
    assert_eq!(
        read_control(&mut rx).await?,
        Control::StartedWithCursor { mode: MODE }
    );
    let mut receipts = peer.open_video().await?;
    let mut video = peer.accept_video().await?;
    let mut seq = Sequence::default();
    let media = async {
        loop {
            let frame = read_frame(&mut video).await.unwrap();
            let mut sink = probe.clone();
            let result = tokio::task::spawn_blocking(move || sink.decode(frame, Duration::ZERO))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(result.decoded, 1);
            seq.write(&mut receipts, Outcome::Decoded).await.unwrap();
        }
    };
    tokio::select! {
        result = read_control(&mut rx) => assert_eq!(result?, Control::Stopped {}),
        result = cursor::receive(&peer, probe.cursor_listener().unwrap()) => panic!("{result:?}"),
        _ = media => unreachable!(),
    }
    Ok(())
}

fn bind(local: &Identity, remote: &Identity) -> PairedEndpoint {
    let cert = remote.certificate_der();
    let pin = TrustedPeer::verify(cert, fingerprint(cert)).unwrap();
    PairedEndpoint::bind_with_receipts(([127, 0, 0, 1], 0).into(), local, &pin, false).unwrap()
}

async fn trial(offload: bool) {
    let host = Identity::generate().unwrap();
    let client = Identity::generate().unwrap();
    let endpoint = bind(&host, &client);
    let addr = endpoint.local_addr().unwrap();
    let (positions, mut events) = mpsc::channel(32);
    let (started, mut starts) = mpsc::channel(1);
    let probe = Probe { positions, started };
    // Do not let a blocked receiver stop the sender or its QUIC driver.
    let (done, finished) = oneshot::channel();
    let receiver = thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let endpoint = bind(&client, &host);
                if offload {
                    worker(endpoint, addr, probe).await.unwrap();
                } else {
                    let (_keep, stop) = watch::channel(false);
                    let request = Request {
                        mode: MODE,
                        kind: SessionKind::Extend,
                    };
                    run_with(
                        endpoint,
                        &[addr],
                        request,
                        stop,
                        |_| {},
                        |_| Ok(probe.clone()),
                    )
                    .await
                    .unwrap();
                }
            });
        done.send(()).unwrap();
    });
    let peer = endpoint.accept().await.unwrap();
    assert!(peer.supports_receipts() && peer.supports_cursor());
    let (mut tx, mut rx) = peer.accept_control().await.unwrap();
    assert!(matches!(
        read_control(&mut rx).await.unwrap(),
        Control::Start { .. }
    ));
    write_control(&mut tx, &Control::StartedWithCursor { mode: MODE })
        .await
        .unwrap();
    let mut video = peer.open_video().await.unwrap();
    let frame = |ms: u16| VideoFrame {
        captured_ns: 1,
        capture_delay_ns: 0,
        encode_ns: 0,
        keyframe: true,
        bytes: ms.to_be_bytes().to_vec(),
    };
    write_frame(&mut video, &frame(0)).await.unwrap();
    let mut shapes = peer.open_video().await.unwrap();
    cursor::write_shape(
        &mut shapes,
        &Shape {
            revision: 1,
            width: 1,
            height: 1,
            geometry: [0.01, 0.01, 0., 0.],
            rgba: vec![255; 4],
        },
    )
    .await
    .unwrap();
    let mut receipts = peer.accept_video().await.unwrap();
    let mut seq = Sequence::default();
    assert_eq!(seq.read(&mut receipts).await.unwrap(), Outcome::Decoded);
    starts.recv().await.unwrap();
    let mut id = 0;
    let mut send = |visible| {
        id += 1;
        let p = Position {
            sequence: id,
            revision: 1,
            visible,
            x: id as u16,
            y: 42,
        };
        let now = Instant::now();
        cursor::send_position(&peer, p).unwrap();
        (id, now)
    };
    let (seed, _) = send(true);
    loop {
        let (p, _) = events.recv().await.unwrap();
        assert_eq!(p.sequence, seed);
        if p.visible {
            break;
        }
    }

    // Hold an incomplete frame separately from blocking in the sink. When
    // cursor sends also pause, no receiver can supply a fresh position.
    for (ms, split, quiet, count) in [
        (0, false, false, 24),
        (5, false, false, 24),
        (0, true, false, 24),
        (0, true, true, 24),
        (120, false, false, 24),
        (300, false, false, 1), // one position then silence tests the lease
    ] {
        let mut wire = Vec::new();
        write_frame(&mut wire, &frame(ms)).await.unwrap();
        let cut = wire.len() - usize::from(split);
        video.write_all(&wire[..cut]).await.unwrap();
        let start = if split {
            Instant::now()
        } else {
            starts.recv().await.unwrap()
        };
        let deadline = |i: u64| {
            let pause = if quiet && i >= 3 { 120 } else { 0 };
            (start + Duration::from_millis(i * 8 + pause)).into()
        };
        let finish_frame = async {
            if split {
                sleep_until((start + Duration::from_millis(120)).into()).await;
                video.write_all(&wire[cut..]).await.unwrap();
                starts.recv().await.unwrap();
            }
            assert_eq!(seq.read(&mut receipts).await.unwrap(), Outcome::Decoded);
        };
        let motion = async {
            let mut sent = Vec::new();
            for i in 0..count {
                if i > 0 {
                    sleep_until(deadline(i)).await;
                }
                sent.push(send(true));
            }
            sent
        };
        let (sent, ()) = tokio::join!(motion, finish_frame);
        let last = sent.last().unwrap().0;
        let explicit_hide = count != 1;
        if explicit_hide {
            sleep_until(deadline(count)).await;
            send(false);
        }
        let mut ages = Vec::new();
        let mut previous = 0;
        let mut last_callback = start;
        let mut gap = Duration::ZERO;
        let hidden = loop {
            let (p, now) = events.recv().await.unwrap();
            if !p.visible {
                assert_eq!(p.sequence, last + u64::from(explicit_hide));
                break now.duration_since(sent.last().unwrap().1);
            }
            assert!(p.sequence > previous);
            previous = p.sequence;
            let (_, when) = sent.iter().find(|(id, _)| *id == p.sequence).unwrap();
            ages.push(now.duration_since(*when).as_micros());
            gap = gap.max(now.duration_since(last_callback));
            last_callback = now;
        };
        assert!(!ages.is_empty(), "no visible datagram delivered");
        ages.sort_unstable();
        let pct = |p: usize| ages[(ages.len() * p).div_ceil(100) - 1];
        eprintln!(
            "worker={offload} hold_ms={ms} split={split} quiet={quiet} visible={}/{count} age_us[p50,p95,max]={},{},{} max_gap_us={} last_send_to_hidden_us={}",
            ages.len(),
            pct(50),
            pct(95),
            pct(100),
            gap.as_micros(),
            hidden.as_micros()
        );
    }
    write_control(&mut tx, &Control::Stopped {}).await.unwrap();
    tx.finish().unwrap();
    finished.await.unwrap();
    receiver.join().unwrap();
}

#[tokio::test]
#[ignore = "controlled cursor timing probe on pinned QUIC loopback"]
async fn cursor_isolation() {
    for offload in [false, true, true, false] {
        timeout(Duration::from_secs(10), trial(offload))
            .await
            .unwrap();
    }
}
