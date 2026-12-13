//! Test-only authenticated QUIC experiment. No changes to network configuration.
//! cargo test --locked -p display-transport --test adaptive_rate shaped_quic -- --ignored --nocapture --test-threads=1
#[path = "support/abr.rs"]
mod abr;
#[path = "support/replay.rs"]
mod replay;
use abr::{Controller, Sample};
use display_transport::{
    Identity, PairedEndpoint, TrustedPeer,
    feedback::{Outcome, Sequence},
    fingerprint,
    video::{VideoFrame, read_frame, write_frame},
};
use std::{cell::Cell, collections::VecDeque, net::SocketAddr, time::Duration};
use tokio::{
    net::UdpSocket,
    sync::{Semaphore, mpsc},
    time::{Instant, sleep_until, timeout},
};

const PERIOD: u64 = 16667;
const FULL: u64 = 24_000_000;
const SLOTS: usize = 3;
const SECOND: u64 = 1_000_000;
fn micros(d: Duration) -> u64 {
    d.as_micros() as u64
}

fn bind(a: &Identity, b: &Identity) -> PairedEndpoint {
    let cert = b.certificate_der();
    let pin = TrustedPeer::verify(cert, fingerprint(cert)).unwrap();
    PairedEndpoint::bind_with_receipts(([127, 0, 0, 1], 0).into(), a, &pin, false).unwrap()
}

// Serialize only the outbound datagrams. Neither endpoint is exposed to LAN.
// Abort on relay overload rather than adding uncontrolled loss.
async fn shape(socket: &UdpSocket, src: SocketAddr, dst: SocketAddr, start: Instant) {
    let mut packet = [0; 65535];
    let mut pending = VecDeque::<(Instant, Vec<u8>)>::new();
    let mut free = start;
    loop {
        while pending.front().is_some_and(|p| p.0 <= Instant::now()) {
            let (_, data) = pending.pop_front().unwrap();
            socket.send_to(&data, dst).await.unwrap();
        }
        let wake = pending.front().map(|p| p.0);
        let (len, from) = tokio::select! {
            _=sleep_until(wake.unwrap_or(free)), if wake.is_some()=>continue,
            r=socket.recv_from(&mut packet)=>r.unwrap(),
        };
        if from == dst {
            socket.send_to(&packet[..len], src).await.unwrap();
        } else if from == src {
            let now = Instant::now();
            let mbps = if now.duration_since(start).as_secs() < 20 {
                21
            } else {
                120
            };
            free = free.max(now) + Duration::from_nanos((len as u64 * 8000).div_ceil(mbps));
            assert!(pending.len() < 1024);
            pending.push_back((free + Duration::from_millis(6), packet[..len].to_vec()));
        }
    }
}

fn stats(label: &str, samples: &[(u64, u64)], start: u64, end: u64) {
    let window: Vec<_> = samples
        .iter()
        .filter(|(t, _)| (start * SECOND..end * SECOND).contains(t))
        .collect();
    let dist = |mut values: Vec<u64>| {
        values.sort_unstable();
        [50, 95, 99, 100].map(|q| values[(q * values.len()).div_ceil(100) - 1])
    };
    eprintln!(
        "{label} [{start},{end}) fps={:.2} gap_us={:?} age_us={:?}",
        window.len() as f64 / (end - start) as f64,
        dist(window.windows(2).map(|w| w[1].1 - w[0].1).collect()),
        dist(window.iter().map(|(t, end)| end - t).collect())
    );
}

async fn trial(adaptive: bool) {
    let a = Identity::generate().unwrap();
    let b = Identity::generate().unwrap();
    let host = bind(&a, &b);
    let sink = bind(&b, &a);
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let start = Instant::now();
    let relay = shape(
        &socket,
        host.local_addr().unwrap(),
        sink.local_addr().unwrap(),
        start,
    );
    let session = async {
        let (h, r) =
            tokio::try_join!(host.connect(socket.local_addr().unwrap()), sink.accept()).unwrap();
        assert!(h.supports_receipts() && r.supports_receipts());
        let credits = Semaphore::new(SLOTS);
        let (tx, mut rx) = mpsc::channel(SLOTS);
        let bps = Cell::new(FULL);
        // The encode and decode work represent fixed service times only.
        // Supersede only inputs that haven't entered the encoder.
        let send = async {
            let mut out = h.open_video().await.unwrap();
            let mut next = 0;
            let mut sync = true;
            loop {
                sleep_until(start + Duration::from_micros(next)).await;
                let credit = credits.acquire().await.unwrap();
                let now = micros(start.elapsed());
                if now >= 32 * SECOND {
                    break;
                }
                let capture = now / PERIOD * PERIOD;
                next = capture + PERIOD;
                let bytes = (bps.get() / 480) as usize;
                tokio::time::sleep(Duration::from_millis(12)).await;
                let write = micros(start.elapsed());
                let frame = VideoFrame {
                    keyframe: sync,
                    captured_ns: capture * 1000,
                    capture_delay_ns: 0,
                    encode_ns: (write - now) * 1000,
                    bytes: vec![0; bytes],
                };
                write_frame(&mut out, &frame).await.unwrap();
                tx.send((credit, write, now, bytes, sync)).await.unwrap();
                sync = false;
            }
            out.finish().unwrap();
            drop(tx);
        };
        let receive = async {
            let mut video = r.accept_video().await.unwrap();
            let mut output = r.open_video().await.unwrap();
            let mut seq = Sequence::default();
            let mut data = Vec::new();
            loop {
                let frame = match read_frame(&mut video).await {
                    Ok(f) => f,
                    Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                    Err(e) => panic!("{e}"),
                };
                tokio::time::sleep(Duration::from_millis(4)).await;
                let done = micros(start.elapsed());
                data.push((frame.captured_ns / 1000, done));
                seq.write(&mut output, Outcome::Decoded).await.unwrap();
            }
            output.finish().unwrap();
            data
        };
        let feedback = async {
            let mut stream = h.accept_video().await.unwrap();
            let mut seq = Sequence::default();
            let mut controller = Controller::new(PERIOD, FULL);
            let mut count = 0;
            while let Some((credit, write, now, bytes, sync)) = rx.recv().await {
                assert_eq!(seq.read(&mut stream).await.unwrap(), Outcome::Decoded);
                let t = micros(start.elapsed());
                let sample = Sample {
                    elapsed_us: t,
                    service_us: t - write,
                    bytes,
                    encode_us: write - now,
                    sync,
                    decode_us: Some(4000),
                };
                if adaptive && let Some(next) = controller.observe(sample) {
                    eprintln!("target={next} at {t}us");
                    bps.set(next);
                }
                drop(credit);
                count += 1;
            }
            count
        };
        let ((), data, count) = tokio::join!(send, receive, feedback);
        assert_eq!(count, data.len());
        assert_eq!(credits.available_permits(), SLOTS);
        assert!(data.windows(2).all(|w| w[1].0 > w[0].0));
        let label = if adaptive { "adaptive" } else { "fixed" };
        eprintln!(
            "{label} receipts={count} inferred_lost_packets={}",
            h.path_metrics().lost_packets
        );
        stats(label, &data, 0, 20);
        stats(label, &data, 11, 20);
        stats(label, &data, 21, 32);
    };
    tokio::select! {
        _=relay=>unreachable!(),
        res=timeout(Duration::from_secs(42),session)=>res.unwrap(),
    }
}

#[tokio::test]
#[ignore = "real-time, loopback-only shaped path, four 32 s runs"]
async fn shaped_quic() {
    for adaptive in [false, true, true, false] {
        trial(adaptive).await;
    }
}
