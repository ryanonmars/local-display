//! High byte credit with a sender-local age limit. The controller sees only
//! scheduled capture times and validated receipt arrival times. Read timestamps
//! share a clock with the sender in this fixture and are for analysis only.

use super::*;
use std::cell::RefCell;
use tokio::sync::Semaphore;

pub(super) struct ReadBudget {
    slots: Semaphore,
    adaptive: bool,
    pending: RefCell<VecDeque<Instant>>,
    withheld: Cell<usize>,
    reductions: Cell<usize>,
}

impl ReadBudget {
    pub(super) fn new(adaptive: bool) -> Self {
        Self {
            slots: Semaphore::new(READ_BUDGET),
            adaptive,
            pending: RefCell::new(VecDeque::with_capacity(READ_BUDGET)),
            withheld: Cell::new(0),
            reductions: Cell::new(0),
        }
    }

    pub(super) async fn acquire(&self) {
        self.slots.acquire().await.unwrap().forget();
    }

    pub(super) fn record(&self, capture: Instant) {
        let mut pending = self.pending.borrow_mut();
        assert!(pending.len() < READ_BUDGET);
        pending.push_back(capture);
    }

    pub(super) fn release(&self, now: Instant) {
        let capture = self.pending.borrow_mut().pop_front().unwrap();
        let age = now.checked_duration_since(capture).unwrap();
        let held = self.withheld.get();
        // Hypothesis: refilling all four slots as late reads arrive can
        // prolong congestion. Withhold one slot per old receipt. Keep one
        // available for forward progress, then reopen gradually on fresh
        // receipts. A slow return path alone can also trigger this policy.
        let grant = if self.adaptive && age >= due(3) && held + 1 < READ_BUDGET {
            self.withheld.set(held + 1);
            self.reductions.set(self.reductions.get() + 1);
            0
        } else if self.adaptive && age <= due(2) && held > 0 {
            self.withheld.set(held - 1);
            2
        } else {
            1
        };
        if grant != 0 {
            self.slots.add_permits(grant);
        }
    }

    pub(super) fn verify_drained(&self) {
        assert!(self.pending.borrow().is_empty());
        assert_eq!(
            self.slots.available_permits() + self.withheld.get(),
            READ_BUDGET
        );
    }

    pub(super) fn report(
        &self,
        fault: Fault,
        window: Window,
        start: Instant,
        samples: &[(Duration, Instant)],
        receipts: &[Instant],
    ) {
        let mut age = Vec::new();
        let mut reverse = Vec::new();
        for (&(capture, read), &receipt) in samples.iter().zip(receipts) {
            assert!(receipt >= read);
            age.push(receipt - (start + capture));
            reverse.push(receipt - read);
        }
        let gap = receipts.windows(2).map(|p| p[1] - p[0]).max().unwrap();
        println!(
            "feedback {fault:?} {window:?} reductions={} receipt_age_ms_p50_p95_max={:.2}/{:.2}/{:.2} return_ms_p95_max={:.2}/{:.2} receipt_gap_ms={:.2}",
            self.reductions.get(),
            ms(percentile(&age, 50)),
            ms(percentile(&age, 95)),
            ms(percentile(&age, 100)),
            ms(percentile(&reverse, 95)),
            ms(percentile(&reverse, 100)),
            ms(gap),
        );
    }
}

#[tokio::test]
async fn slow_receipts_never_starve_the_final_static_picture() {
    let t = Instant::now();
    for adaptive in [false, true] {
        let budget = ReadBudget::new(adaptive);
        for _ in 0..READ_BUDGET {
            budget.acquire().await;
            budget.record(t);
        }
        for _ in 0..READ_BUDGET {
            budget.release(t + due(3));
        }
        let minimum = if adaptive { 1 } else { READ_BUDGET };
        assert_eq!(budget.slots.available_permits(), minimum);
        budget.acquire().await;
        budget.record(t + due(Fault::StaticBlackout(300).last_capture()));
        budget.release(t + WARMUP + 500 * MS);
        budget.verify_drained();
        assert_eq!(budget.slots.available_permits(), minimum);
        for (n, age) in [due(2) + MS, due(2), due(2), due(2)]
            .into_iter()
            .enumerate()
        {
            let capture = t + WARMUP + MS * (600 + n as u32 * 50);
            budget.acquire().await;
            budget.record(capture);
            budget.release(capture + age);
            assert_eq!(
                budget.slots.available_permits(),
                (minimum + n).min(READ_BUDGET)
            );
        }
        budget.verify_drained();
    }
}

/// One independent, authenticated control exchange straddles the fault.
/// The synthetic peer advertises only decoding. No actual session is started.
pub(super) async fn control(
    host: &PeerConnection,
    receiver: &PeerConnection,
    start: Instant,
    fault: Fault,
    window: Window,
) {
    let onset = start + WARMUP;
    let response = Control::Capabilities {
        extend: false,
        mirror: false,
        h264_encode: false,
        h264_decode: true,
    };
    let exchange = async {
        let (mut tx, mut rx) = host.open_control().await.unwrap();
        sleep_until(onset + 8 * MS).await;
        let sent = Instant::now();
        write_control(&mut tx, &Control::QueryCapabilities {})
            .await
            .unwrap();
        let (mut reply, mut query) = receiver.accept_control().await.unwrap();
        assert_eq!(
            read_control(&mut query).await.unwrap(),
            Control::QueryCapabilities {}
        );
        let arrived = Instant::now();
        write_control(&mut reply, &response).await.unwrap();
        assert_eq!(read_control(&mut rx).await.unwrap(), response);
        (arrived - sent, arrived.elapsed())
    };
    let path = async {
        let mut samples = Vec::new();
        let resume = onset + fault.duration();
        for at in [
            onset - 50 * MS,
            resume + 50 * MS,
            resume + 400 * MS,
            resume + 1000 * MS,
        ] {
            sleep_until(at).await;
            samples.push(host.path_metrics());
        }
        samples
    };
    let ((forward, reverse), p) = tokio::join!(exchange, path);
    println!(
        "control {fault:?} {window:?} forward_ms={:.2} return_ms={:.2} cwnd_bytes={}/{}/{}/{} congestion_events={} inferred_loss={}",
        ms(forward),
        ms(reverse),
        p[0].congestion_window,
        p[1].congestion_window,
        p[2].congestion_window,
        p[3].congestion_window,
        p[3].congestion_events - p[0].congestion_events,
        p[3].lost_packets - p[0].lost_packets,
    );
}

#[tokio::test]
#[ignore = "local-only receipt age, control and final static recovery experiment"]
async fn receipt_age_recovery() {
    report_header();
    let arms = [
        Window::Cursor1024,
        Window::Cursor1024Bounded,
        Window::Cursor1024Age,
    ];
    for fault in [
        Fault::Clean,
        Fault::Burst,
        Fault::ForwardBlackout(300),
        Fault::ReverseBlackout(300),
        Fault::BurstBlackout(300),
        Fault::StaticBlackout(300),
    ] {
        for &window in arms.iter().chain(arms.iter().rev()) {
            timeout(Duration::from_secs(8), trial(fault, window, true))
                .await
                .unwrap();
        }
    }
}

// Exercise the production receipt protocol on a single connection after an
// interruption similar in length to the gap observed on a physical receiver.
#[tokio::test]
#[ignore = "local-only directional interruption and receipt recovery experiment"]
async fn receipt_blackout_recovery() {
    use crate::feedback::{Outcome, Sequence};

    for fault in [Fault::ForwardBlackout(2400), Fault::ReverseBlackout(2400)] {
        let a = Identity::generate().unwrap();
        let b = Identity::generate().unwrap();
        let bind = |local: &Identity, peer: &Identity| {
            let cert = peer.certificate_der();
            let trusted = TrustedPeer::verify(cert, fingerprint(cert)).unwrap();
            PairedEndpoint::bind_with_receipts(([127, 0, 0, 1], 0).into(), local, &trusted, false)
                .unwrap()
        };
        let host = bind(&a, &b);
        let receiver = bind(&b, &a);
        let proxy = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let onset = Cell::new(None);
        let dropped = Cell::new(0);
        let received = Cell::<Option<Instant>>::new(None);
        let session = async {
            let (host, receiver) =
                tokio::try_join!(host.connect(proxy.local_addr().unwrap()), receiver.accept())
                    .unwrap();
            assert!(host.supports_receipts() && receiver.supports_receipts());
            let send = async {
                let mut media = host.open_video().await.unwrap();
                let mut receipts = None;
                let mut sequence = Sequence::default();
                for id in 1..=3 {
                    let start = Instant::now();
                    if id == 2 && fault.blocks(true) {
                        onset.set(Some(start));
                    }
                    video::write_frame(
                        &mut media,
                        &video::VideoFrame {
                            keyframe: id == 1,
                            captured_ns: id,
                            capture_delay_ns: 0,
                            encode_ns: 0,
                            bytes: vec![id as u8; BYTES],
                        },
                    )
                    .await
                    .unwrap();
                    if receipts.is_none() {
                        receipts = Some(host.accept_video().await.unwrap());
                    }
                    let outcome = sequence.read(receipts.as_mut().unwrap()).await.unwrap();
                    assert_eq!(outcome, Outcome::Decoded);
                    assert_eq!(sequence.ordinal(), id);
                    if id == 2 {
                        let arrived = received.get().unwrap();
                        println!(
                            "{fault:?} forward_ms={:.1} receipt_return_ms={:.1} within_host_budget={}",
                            ms(arrived - start),
                            ms(arrived.elapsed()),
                            start.elapsed() < Duration::from_secs(5),
                        );
                    }
                }
            };
            let receive = async {
                let mut media = receiver.accept_video().await.unwrap();
                let mut receipts = receiver.open_video().await.unwrap();
                let mut sequence = Sequence::default();
                for id in 1..=3 {
                    let frame = video::read_frame(&mut media).await.unwrap();
                    assert_eq!(frame.captured_ns, id);
                    if id == 2 {
                        let arrived = Instant::now();
                        received.set(Some(arrived));
                        if fault.blocks(false) {
                            onset.set(Some(arrived));
                        }
                    }
                    sequence
                        .write(&mut receipts, Outcome::Decoded)
                        .await
                        .unwrap();
                }
            };
            tokio::join!(send, receive);
        };
        tokio::select! {
            _ = relay(&proxy, host.local_addr().unwrap(), receiver.local_addr().unwrap(),
                      fault, &onset, &dropped) => unreachable!(),
            result = timeout(Duration::from_secs(12), session) => result.unwrap(),
        }
        assert!(dropped.get() > 0);
    }
}
