use super::*;
use crate::{Identity, PairedEndpoint, TrustedPeer, fingerprint};
use display_protocol::input::Position;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::mpsc;

fn button(down: bool) -> Event {
    Event::Button {
        position: Position::Current,
        right: false,
        down,
        clicks: 1,
    }
}

#[test]
fn bounded_mailbox_keeps_edges_and_cancels_on_overflow_or_stall() {
    let mut queue = Queue {
        id: 1,
        ..Default::default()
    };
    let now = Instant::now();
    let movement = Event::Move(Position::Relative { x: 1., y: 0. });
    queue.push(2, button(true), now);
    queue.push(1, button(true), now);
    for _ in 0..100 {
        queue.push(1, movement, now);
    }
    queue.push(1, button(false), now);
    assert_eq!(queue.entries.len(), 3);
    assert_eq!(queue.pop().unwrap().1, button(true));
    assert_eq!(
        queue.pop().unwrap().1,
        Event::Move(Position::Relative { x: 100., y: 0. })
    );
    assert_eq!(queue.pop().unwrap().1, button(false));
    for i in 0..=CAPACITY {
        queue.push(1, button(i % 2 == 0), now);
    }
    assert_eq!(queue.pop().unwrap().1, Event::Reset);
    assert!(queue.pop().is_none());
    queue.push(1, button(true), now - MAX_QUEUE_AGE);
    assert_eq!(queue.pop().unwrap().1, Event::Reset);
}

#[test]
fn expired_replayed_wrong_session_and_bad_edges_fail_closed() {
    let now = Instant::now();
    let mut session = Session {
        grant: Grant {
            id: 9,
            rect: [0., 0., 1., 1.],
        },
        next_id: 9,
        last: now,
        sequence: 0,
        held: None,
    };
    let packet = Packet {
        id: 9,
        sequence: 1,
        stamp: 1,
        event: Some(button(true)),
    };
    assert!(!session.admit(Packet { id: 8, ..packet }, now, 1));
    assert!(!session.admit(
        Packet {
            sequence: 2,
            ..packet
        },
        now,
        1
    ));
    assert!(!session.admit(
        Packet {
            event: Some(button(false)),
            ..packet
        },
        now,
        1
    ));
    assert!(!session.admit(packet, now, 500));
    assert!(!session.admit(packet, now + EXPIRY, 1));
    assert!(session.admit(packet, now, 1));
    assert!(!session.admit(packet, now, 1));
    assert!(!session.admit(
        Packet {
            sequence: 2,
            ..packet
        },
        now,
        1
    ));
}

struct Synthetic {
    permission: Arc<AtomicBool>,
    sent: mpsc::Sender<(Event, Instant)>,
    held: bool,
}
impl Target for Synthetic {
    fn content(&self) -> Option<[f32; 4]> {
        self.permission
            .load(Ordering::Acquire)
            .then_some([0., 0., 1., 1.])
    }
    fn apply(&mut self, event: Event) -> bool {
        if let Event::Button { down, .. } = event {
            self.held = down;
        }
        self.sent.try_send((event, Instant::now())).is_ok()
    }
    fn release(&mut self) {
        if self.held {
            self.apply(button(false));
        }
    }
}

fn endpoint(a: &Identity, b: &Identity, input: bool, feedback: bool) -> PairedEndpoint {
    let cert = b.certificate_der();
    let pin = TrustedPeer::verify(cert, fingerprint(cert)).unwrap();
    let addr = ([127, 0, 0, 1], 0).into();
    if input {
        PairedEndpoint::bind_with_input(addr, a, &pin, feedback, false)
    } else if feedback {
        PairedEndpoint::bind_with_receipts(addr, a, &pin, false)
    } else {
        PairedEndpoint::bind(addr, a, &pin)
    }
    .unwrap()
}

#[tokio::test]
async fn input_requires_both_endpoints_and_preserves_video_negotiation() {
    let a = Identity::generate().unwrap();
    let b = Identity::generate().unwrap();
    for host in [false, true] {
        for client in [false, true] {
            for feedback in [false, true] {
                let listener = endpoint(&a, &b, host, feedback);
                let receiver = endpoint(&b, &a, client, true);
                let (server, remote) = tokio::join!(
                    listener.accept(),
                    receiver.connect(listener.local_addr().unwrap())
                );
                for peer in [server.unwrap(), remote.unwrap()] {
                    assert_eq!(peer.supports_input(), host && client);
                    assert_eq!(peer.supports_receipts(), feedback);
                    assert_eq!(peer.supports_cursor(), feedback || (host && client));
                    assert!(peer.supports_session_statistics());
                }
            }
        }
    }
}

#[tokio::test]
async fn pinned_pointer_is_independent_of_media_and_releases_on_revocation_and_disconnect() {
    timeout(Duration::from_secs(6), async {
        let a = Identity::generate().unwrap();
        let b = Identity::generate().unwrap();
        let listener = endpoint(&a, &b, true, true);
        let receiver = endpoint(&b, &a, true, true);
        let (server, remote) = tokio::join!(
            listener.accept(),
            receiver.connect(listener.local_addr().unwrap())
        );
        let (server, remote) = (server.unwrap(), remote.unwrap());
        let permission = Arc::new(AtomicBool::new(false));
        let (sent, mut events) = mpsc::channel(8);
        let target = Synthetic {
            permission: permission.clone(),
            sent,
            held: false,
        };
        let (enable, authorization) = watch::channel(false);
        let host = Worker::host(&server, authorization, move || target).unwrap();
        let source = Source::default();
        let (_worker, mut grants) = Worker::receiver(&remote, source.clone()).unwrap();
        assert!(timeout(RENEW * 2, grants.changed()).await.is_err());
        enable.send_replace(true);
        assert!(timeout(RENEW * 2, grants.changed()).await.is_err());
        permission.store(true, Ordering::Release);
        grants.changed().await.unwrap();
        let original = grants.borrow_and_update().id;
        assert_ne!(original, 0);
        source.submit(original, button(true));
        assert_eq!(events.recv().await.unwrap().0, button(true));
        permission.store(false, Ordering::Release);
        assert_eq!(events.recv().await.unwrap().0, button(false));
        grants.changed().await.unwrap();
        assert_eq!(*grants.borrow_and_update(), Grant::OFF);
        permission.store(true, Ordering::Release);
        grants.changed().await.unwrap();
        let id = grants.borrow_and_update().id;
        assert_ne!(id, original);
        source.submit(original, button(true));
        source.submit(id, button(true));
        assert_eq!(events.recv().await.unwrap().0, button(true));
        enable.send_replace(false);
        assert_eq!(events.recv().await.unwrap().0, button(false));
        grants.changed().await.unwrap();
        assert_eq!(*grants.borrow_and_update(), Grant::OFF);
        enable.send_replace(true);
        grants.changed().await.unwrap();
        let id = grants.borrow_and_update().id;
        source.submit(id, button(true));
        assert_eq!(events.recv().await.unwrap().0, button(true));
        remote.close();
        assert_eq!(events.recv().await.unwrap().0, button(false));
        drop(host);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn excess_input_releases_a_drag_without_closing_the_display_connection() {
    timeout(Duration::from_secs(4), async {
        let a = Identity::generate().unwrap();
        let b = Identity::generate().unwrap();
        let listener = endpoint(&a, &b, true, false);
        let receiver = endpoint(&b, &a, true, true);
        let (server, remote) = tokio::join!(
            listener.accept(),
            receiver.connect(listener.local_addr().unwrap())
        );
        let (server, remote) = (server.unwrap(), remote.unwrap());
        let (sent, mut events) = mpsc::channel(4);
        let target = Synthetic {
            permission: Arc::new(AtomicBool::new(true)),
            sent,
            held: false,
        };
        let (_enable, authorization) = watch::channel(true);
        let _host = Worker::host(&server, authorization, move || target).unwrap();
        let (mut out, mut input) = remote.accept_control().await.unwrap();
        let mut bytes = [0; 32];
        input.read_exact(&mut bytes).await.unwrap();
        let (grant, stamp) = Grant::decode(bytes).unwrap();
        // The first record starts a drag. Even well-formed, ordered
        // heartbeats must count against the per-session rate limit.
        let mut batch = Vec::new();
        for sequence in 1..=256 {
            batch.extend_from_slice(
                &Packet {
                    id: grant.id,
                    stamp,
                    sequence,
                    event: (sequence == 1).then(|| button(true)),
                }
                .encode(),
            );
        }
        out.write_all(&batch).await.unwrap();
        assert_eq!(events.recv().await.unwrap().0, button(true));
        assert_eq!(events.recv().await.unwrap().0, button(false));
        // Expiry alone would leave the worker alive for another grant.
        assert!(events.recv().await.is_none());
        let mut video = server.open_video().await.unwrap();
        video.write_all(b"frame").await.unwrap();
        let mut frame = [0; 5];
        remote
            .accept_video()
            .await
            .unwrap()
            .read_exact(&mut frame)
            .await
            .unwrap();
        assert_eq!(&frame, b"frame");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn silence_during_drag_expires_grant_without_a_video_frame() {
    let a = Identity::generate().unwrap();
    let b = Identity::generate().unwrap();
    let listener = endpoint(&a, &b, true, false);
    let receiver = endpoint(&b, &a, true, false);
    let (server, remote) = tokio::join!(
        listener.accept(),
        receiver.connect(listener.local_addr().unwrap())
    );
    let (server, remote) = (server.unwrap(), remote.unwrap());
    let (sent, mut events) = mpsc::channel(4);
    let target = Synthetic {
        permission: Arc::new(AtomicBool::new(true)),
        sent,
        held: false,
    };
    let (_enable, authorization) = watch::channel(true);
    let _host = Worker::host(&server, authorization, move || target).unwrap();
    timeout(Duration::from_secs(3), async {
        let (mut out, mut input) = remote.accept_control().await.unwrap();
        let mut bytes = [0; 32];
        input.read_exact(&mut bytes).await.unwrap();
        let (grant, stamp) = Grant::decode(bytes).unwrap();
        let down = Packet {
            id: grant.id,
            stamp,
            sequence: 1,
            event: Some(button(true)),
        };
        out.write_all(&down.encode()).await.unwrap();
        assert_eq!(events.recv().await.unwrap().0, button(true));
        assert_eq!(events.recv().await.unwrap().0, button(false));
        out.write_all(
            &Packet {
                sequence: 2,
                ..down
            }
            .encode(),
        )
        .await
        .unwrap();
        assert!(timeout(RENEW, events.recv()).await.is_err());
    })
    .await
    .unwrap();
}

/// Same-clock software probe. The target is a mailbox, not Quartz. Return
/// immediately over the cursor datagram path, without sampling or rendering.
#[tokio::test]
#[ignore = "local latency experiment with and without concurrent media traffic"]
async fn pointer_delivery_timing() {
    use crate::{cursor, video};
    let a = Identity::generate().unwrap();
    let b = Identity::generate().unwrap();
    for loaded in [false, true] {
        let listener = endpoint(&a, &b, true, true);
        let receiver = endpoint(&b, &a, true, true);
        let (server, remote) = tokio::join!(
            listener.accept(),
            receiver.connect(listener.local_addr().unwrap())
        );
        let (server, remote) = (server.unwrap(), remote.unwrap());
        let (sent, mut events) = mpsc::channel(4);
        let target = Synthetic {
            permission: Arc::new(AtomicBool::new(true)),
            sent,
            held: false,
        };
        let (_enable, authorization) = watch::channel(true);
        let _host = Worker::host(&server, authorization, move || target).unwrap();
        let source = Source::default();
        let (_worker, mut grants) = Worker::receiver(&remote, source.clone()).unwrap();
        let media = async {
            let write = async {
                let mut frames = server.open_video().await.unwrap();
                let mut cadence = interval(Duration::from_secs_f64(1. / 60.));
                let frame = video::VideoFrame {
                    keyframe: false,
                    captured_ns: 0,
                    capture_delay_ns: 0,
                    encode_ns: 0,
                    bytes: vec![0; 48 * 1024],
                };
                loop {
                    cadence.tick().await;
                    video::write_frame(&mut frames, &frame).await.unwrap();
                }
            };
            let read = async {
                let mut stream = remote.accept_video().await.unwrap();
                loop {
                    video::read_frame(&mut stream).await.unwrap();
                }
            };
            tokio::join!(write, read);
        };
        let measure = async {
            grants.changed().await.unwrap();
            let id = grants.borrow().id;
            let mut delivery = Vec::new();
            let mut echo = Vec::new();
            let mut ticks = interval(Duration::from_secs_f64(1. / 120.));
            ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
            for sequence in 1..=360 {
                ticks.tick().await;
                let start = Instant::now();
                source.submit(id, Event::Move(Position::Relative { x: 1., y: 0. }));
                let (_, at) = events.recv().await.unwrap();
                delivery.push((at - start).as_micros());
                cursor::send_position(
                    &server,
                    cursor::Position {
                        sequence,
                        revision: 1,
                        visible: true,
                        ..Default::default()
                    },
                )
                .unwrap();
                remote.0.read_datagram().await.unwrap();
                echo.push(start.elapsed().as_micros());
            }
            delivery.sort_unstable();
            echo.sort_unstable();
            let timing = source.take_timing();
            assert_eq!(timing.samples, 360);
            println!(
                "media={loaded} n=360 enqueue_to_quic_mean_us={} mailbox_p50_p95_us={}/{} cursor_echo_p50_p95_us={}/{}",
                timing.total.as_micros() / 360,
                delivery[179],
                delivery[341],
                echo[179],
                echo[341]
            );
        };
        tokio::select! {
            _=media,if loaded=>panic!("media stopped"),
            result=timeout(Duration::from_secs(10),measure)=>result.unwrap(),
        }
    }
}
