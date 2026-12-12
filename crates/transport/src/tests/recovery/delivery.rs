//! cargo test --locked -p display-transport --lib delivery_matrix -- --ignored --nocapture
//! Real QUIC, simulated reference graph. Anchor every fourth picture. Only
//! anchors are referenced, and a sync anchor needs no predecessor. This
//! requires encoder cooperation and is NOT assumed for production H.264.
//! Same 50 kB/picture even on repair, so repair cost is optimistic. A single
//! loopback clock permits explicit deadlines and one-way transport ages.

use super::*;
use tokio::time::timeout_at;

const PROBE: &[u8] = b"display-delivery-fixture/1";
const CHUNK: usize = 1000;
const PARTS: usize = BYTES / CHUNK;
const STRIDE: u64 = 4;
const LAST: u64 = 5 * HZ;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Arm {
    Stream,
    Datagram,
    ReliableAnchors,
}

fn reliable(arm: Arm, n: u64) -> bool {
    // Establish and finish on a reliable sync, including last-static delivery.
    n == 0
        || n == LAST
        || arm == Arm::Stream
        || (arm == Arm::ReliableAnchors && n.is_multiple_of(STRIDE))
}

fn endpoint_for(a: &Identity, b: &Identity) -> PairedEndpoint {
    let cert = b.certificate_der();
    PairedEndpoint::bind_with_transport(
        "127.0.0.1:0".parse().unwrap(),
        a,
        &TrustedPeer::verify(cert, fingerprint(cert)).unwrap(),
        &[PROBE],
        |c| {
            c.max_concurrent_uni_streams(1u8.into())
                .datagram_receive_buffer_size(Some(BYTES * 4))
                .datagram_send_buffer_size(2 * CHUNK);
        },
    )
    .unwrap()
}

#[derive(Default)]
struct Fragments {
    // Fixed-size receipt bitmap. Never retain payload or allocate from a
    // sequence number. A fragment from an older generation cannot evict a newer one.
    slots: [Option<(u64, bool, u64)>; 4],
}

impl Fragments {
    fn insert(&mut self, n: u64, sync: bool, part: usize) -> bool {
        assert!(n < LAST && part < PARTS);
        let i = n as usize % self.slots.len();
        let slot = self.slots[i].get_or_insert((n, sync, 0));
        if slot.0 > n {
            return false;
        }
        if slot.0 < n {
            *slot = (n, sync, 0);
        }
        assert_eq!(slot.1, sync);
        let before = slot.2;
        slot.2 |= 1 << part;
        before != slot.2 && slot.2.count_ones() as usize == PARTS
    }
}

#[derive(Default)]
struct Chain {
    anchor: Option<u64>,
    requested: Option<u64>,
}

impl Chain {
    fn accept(&mut self, n: u64, sync: bool) -> bool {
        let is_anchor = n.is_multiple_of(STRIDE);
        assert!(!sync || is_anchor);
        if !sync && (n == 0 || self.anchor != Some((n - 1) / STRIDE * STRIDE)) {
            return false;
        }
        if is_anchor {
            self.anchor = Some(n);
            if sync {
                self.requested = None;
            }
        }
        true
    }

    fn request(&mut self, n: u64) -> bool {
        if self.requested.is_some_and(|last| n < last + 2 * STRIDE) {
            return false;
        }
        self.requested = Some(n);
        true
    }
}

#[test]
fn fragmented_units_and_repairs() {
    const { assert!(PARTS <= 64 && BYTES == PARTS * CHUNK) };
    let mut parts = Fragments::default();
    for i in (1..PARTS).rev() {
        assert!(!parts.insert(0, true, i));
        assert!(!parts.insert(0, true, i));
    }
    assert!(parts.insert(0, true, 0));
    assert!(!parts.insert(0, true, 0));
    assert!(!parts.insert(4, false, 0));
    assert!(!parts.insert(0, true, 0));
    let mut chain = Chain::default();
    assert!(!chain.accept(1, false));
    assert!(chain.accept(0, true));
    assert!(chain.accept(3, false)); // optional 1 and 2 absent
    assert!(!chain.accept(5, false)); // anchor 4 absent
    assert!(chain.request(5));
    assert!(!chain.request(6));
    assert!(!chain.accept(8, false));
    assert!(chain.request(13)); // prior repair itself lost
    assert!(chain.accept(16, true));
    assert!(chain.accept(17, false));
    assert!(chain.request(21));
}

async fn send(h: &PeerConnection, arm: Arm, start: Instant, repair: &Cell<bool>) -> usize {
    let mut stream = h.open_video().await.unwrap();
    let mut abandoned = 0;
    for n in 0..=LAST {
        sleep_until(start + due(n)).await;
        let sync = n.is_multiple_of(STRIDE) && (repair.replace(false) || n.is_multiple_of(HZ));
        if reliable(arm, n) {
            let frame = video::VideoFrame {
                keyframe: sync,
                captured_ns: due(n).as_nanos() as u64,
                capture_delay_ns: 0,
                encode_ns: 0,
                bytes: vec![n as u8; BYTES],
            };
            video::write_frame(&mut stream, &frame).await.unwrap();
        } else {
            // Stop submitting fragments after the next capture is due.
            // Bytes already enqueued in Quinn cannot be recalled.
            let until = start + due(n + 1);
            for i in 0..PARTS {
                let mut buf = vec![n as u8; CHUNK + 4];
                buf[..2].copy_from_slice(&(n as u16).to_be_bytes());
                buf[2] = u8::from(sync);
                buf[3] = i as u8;
                if Instant::now() >= until
                    || timeout_at(until, async {
                        h.0.send_datagram_wait(buf.into()).await.unwrap()
                    })
                    .await
                    .is_err()
                {
                    abandoned += 1;
                    break;
                }
            }
        }
    }
    stream.finish().unwrap();
    abandoned
}

async fn position(h: &PeerConnection, start: Instant) {
    for seq in 1..=2 * LAST {
        sleep_until(start + due(seq) / 2).await;
        cursor::send_position(
            h,
            cursor::Position {
                sequence: seq,
                revision: 1,
                visible: true,
                ..Default::default()
            },
        )
        .unwrap();
    }
}

#[derive(Default)]
struct Samples {
    arrivals: Vec<(Duration, Instant)>,
    cursor_age: Vec<Duration>,
    rejected: usize,
    expired: usize,
    requests: usize,
}

async fn receive(r: &PeerConnection, arm: Arm, start: Instant) -> Samples {
    let (mut tx, _) = r.open_control().await.unwrap();
    write_control(&mut tx, &Control::QueryCapabilities {})
        .await
        .unwrap();
    let mut chain = Chain::default();
    let mut samples = Samples::default();
    let mut fragments = Fragments::default();
    let mut cursor = 0;
    let mut newest = None;
    let (out, mut frames) = mpsc::channel(2);
    let reliable_reader = async {
        let mut stream = r.accept_video().await.unwrap();
        loop {
            let frame = video::read_frame(&mut stream).await.unwrap();
            let n = latest(Duration::from_nanos(frame.captured_ns), LAST);
            assert!(reliable(arm, n));
            assert_eq!(frame.bytes.len(), BYTES);
            assert_eq!(frame.bytes[0], n as u8);
            out.send((n, frame.keyframe)).await.unwrap();
            if n == LAST {
                break;
            }
        }
    };
    let ingest = async {
        loop {
            let (n, sync) = tokio::select! {
                frame = frames.recv() => frame.unwrap(),
                data = r.0.read_datagram() => {
                    let b = data.unwrap();
                    if b.len() == 17 {
                        let seq = u64::from_be_bytes(b[..8].try_into().unwrap());
                        if seq > cursor {
                            cursor = seq;
                            samples.cursor_age.push(Instant::now() - (start + due(seq) / 2));
                        }
                        continue;
                    }
                    assert_eq!(b.len(), CHUNK + 4);
                    let n = u64::from(u16::from_be_bytes([b[0], b[1]]));
                    assert!(!reliable(arm, n) && b[2] <= 1 && b[4] == n as u8);
                    let sync = b[2] == 1;
                    if !fragments.insert(n, sync, b[3] as usize) { continue; }
                    (n, sync)
                }
            };
            let now = Instant::now();
            if newest.is_some_and(|v| n <= v) {
                continue;
            }
            if !reliable(arm, n) && now > start + due(n + 2) {
                samples.expired += 1;
                continue;
            }
            if !chain.accept(n, sync) {
                samples.rejected += 1;
                // Reliable anchors are still in flight. A disposable arriving
                // first is useless but is not evidence of reference loss.
                if arm == Arm::Datagram && chain.request(n) {
                    write_control(&mut tx, &Control::RequestKeyframe {})
                        .await
                        .unwrap();
                    samples.requests += 1;
                }
                continue;
            }
            samples.arrivals.push((due(n), now));
            newest = Some(n);
            if n == LAST {
                assert!(sync);
                write_control(&mut tx, &Control::Stopped {}).await.unwrap();
                tx.finish().unwrap();
                break;
            }
        }
    };
    tokio::join!(reliable_reader, ingest);
    samples
}

async fn measure(arm: Arm) {
    let a = Identity::generate().unwrap();
    let b = Identity::generate().unwrap();
    let host = endpoint_for(&a, &b);
    let receiver = endpoint_for(&b, &a);
    let proxy = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let onset = Cell::new(None);
    let dropped = Cell::new(0);
    let forward = relay(
        &proxy,
        host.local_addr().unwrap(),
        receiver.local_addr().unwrap(),
        Fault::Periodic,
        &onset,
        &dropped,
    );
    let run = async {
        let (h, r) =
            tokio::try_join!(host.connect(proxy.local_addr().unwrap()), receiver.accept()).unwrap();
        for peer in [&h, &r] {
            assert!(peer.negotiated(PROBE) && peer.0.max_datagram_size().unwrap() >= CHUNK + 4);
        }
        let start = Instant::now() + 100 * MS;
        onset.set(Some(start + WARMUP));
        let repair = Cell::new(false);
        let control = async {
            let (_, mut rx) = h.accept_control().await.unwrap();
            assert_eq!(
                read_control(&mut rx).await.unwrap(),
                Control::QueryCapabilities {}
            );
            let mut requests = 0;
            loop {
                match read_control(&mut rx).await.unwrap() {
                    Control::RequestKeyframe {} => {
                        requests += 1;
                        repair.set(true);
                    }
                    Control::Stopped {} => break requests,
                    value => panic!("unexpected control {value:?}"),
                }
            }
        };
        let (abandoned, stats, requests, _) = tokio::join!(
            send(&h, arm, start, &repair),
            receive(&r, arm, start),
            control,
            position(&h, start)
        );
        assert_eq!(stats.requests, requests);
        assert_eq!(dropped.get(), 0);
        let arrivals = stats.arrivals;
        assert_eq!(arrivals.first().unwrap().0, due(0));
        assert_eq!(arrivals.last().unwrap().0, due(LAST));
        if arm == Arm::Stream {
            assert_eq!(arrivals.len(), LAST as usize + 1);
        }
        let ages: Vec<_> = arrivals.iter().map(|(t, at)| *at - (start + *t)).collect();
        let gaps: Vec<_> = arrivals.windows(2).map(|w| w[1].1 - w[0].1).collect();
        // Integrate the age of the last usable picture until the next one
        // arrives. Per-arrival ages alone reward throwing stale inputs away.
        let mean_age = gaps
            .iter()
            .zip(&ages)
            .map(|(&gap, &age)| ms(gap) * (ms(age) + ms(gap) * 0.5))
            .sum::<f64>()
            / gaps.iter().copied().map(ms).sum::<f64>();
        let render = |v: &[Duration]| {
            [50, 95, 99, 100]
                .map(|q| format!("{:.2}", ms(percentile(v, q))))
                .join("/")
        };
        println!(
            "{arm:?} valid={} abandoned={abandoned} expired={} rejected={} requests={requests} holds={} gap_ms={} age_ms={} dwell_age_ms={mean_age:.2} cursor={} cursor_age_ms={} inferred_loss={}",
            arrivals.len(),
            stats.expired,
            stats.rejected,
            gaps.iter().filter(|&&gap| gap >= 80 * MS).count(),
            render(&gaps),
            render(&ages),
            stats.cursor_age.len(),
            render(&stats.cursor_age),
            h.path_metrics().lost_packets
        );
        h.close();
    };
    tokio::select! { _=forward=>unreachable!(),_=run=>{} }
}

#[tokio::test]
#[ignore = "pinned QUIC loopback, simulated references and 90 ms forward service pauses"]
async fn delivery_matrix() {
    let arms = [Arm::Stream, Arm::Datagram, Arm::ReliableAnchors];
    for &arm in arms.iter().chain(arms.iter().rev()) {
        timeout(Duration::from_secs(8), measure(arm)).await.unwrap();
    }
}
