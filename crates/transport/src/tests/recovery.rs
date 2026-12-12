//! Local-only, ignored experiment. Run with:
//! cargo test --locked -p display-transport wireless_recovery -- --ignored --nocapture
//! cargo test --locked -p display-transport wireless_ack_recovery -- --ignored --nocapture
//! cargo test --locked -p display-transport wireless_read_recovery -- --ignored --nocapture
//! cargo test --locked -p display-transport wireless_cursor_recovery -- --ignored --nocapture
//! cargo test --locked -p display-transport bounded_cursor_recovery -- --ignored --nocapture
//! cargo test --locked -p display-transport asymmetric_recovery -- --ignored --nocapture
//! cargo test --locked -p display-transport receipt_age_recovery -- --ignored --nocapture
//! cargo test --locked -p display-transport paced_cursor_recovery -- --ignored --nocapture
//! cargo test --locked -p display-transport periodic_service_recovery -- --ignored --nocapture
//!
//! Exercise real pinned QUIC peers and reliable video framing, with synthetic
//! markers instead of H.264. No capture, codec or display is timed.
//! The proxy only relays between two exact addresses on IPv4 loopback.
//! Timing is from scheduled capture to read completion on a single clock.
//! Stock uses the normal 1 MiB sender budget. Tight limits it to 128 KiB.
//! Relief temporarily restores 1 MiB for a large sync write. This global
//! budget also affects control streams. The receipt-age and pacing fixtures
//! separately time control delivery.
//! AckGate keeps stock QUIC settings and delays releasing a writer slot
//! during sustained ACK silence, allowing late raw captures to supersede.
//! Receipts and ReadGate return one sequence number per complete frame on
//! a test-only reverse QUIC stream. Gated arms budget unread frames.

mod delivery;
mod feedback;
mod periodic;

use super::*;
use feedback::ReadBudget;
use std::{cell::Cell, collections::VecDeque};
use tokio::{
    net::UdpSocket,
    sync::{Notify, mpsc},
    time::{Instant, sleep_until},
};

const HZ: u64 = 60;
const BYTES: usize = 50_000; // 24 Mbit/s before framing.
const WARMUP: Duration = Duration::from_secs(1);
const MS: Duration = Duration::from_millis(1);

#[derive(Clone, Copy, Debug)]
enum Window {
    Stock,
    Tight,
    Relief,
    AckGate,
    Receipts,
    ReadGate,
    Cursor512,
    Cursor512Receipts,
    Cursor512Bounded,
    Cursor512Age,
    Cursor1024,
    Cursor1024Bounded,
    Cursor1024Age,
    Priority,
    Chunked,
    Paced,
}

const READ_BUDGET: usize = 4;

impl Window {
    fn receipts(self) -> bool {
        matches!(self, Self::Receipts | Self::Cursor512Receipts) || self.gated()
    }

    fn gated(self) -> bool {
        matches!(
            self,
            Self::ReadGate
                | Self::Cursor512Bounded
                | Self::Cursor512Age
                | Self::Cursor1024Bounded
                | Self::Cursor1024Age
                | Self::Priority
                | Self::Chunked
                | Self::Paced
        )
    }

    fn full_credit(self) -> bool {
        matches!(
            self,
            Self::Cursor1024
                | Self::Cursor1024Bounded
                | Self::Cursor1024Age
                | Self::Priority
                | Self::Chunked
                | Self::Paced
        )
    }

    fn motion(self) -> bool {
        matches!(
            self,
            Self::Cursor512 | Self::Cursor512Receipts | Self::Cursor512Bounded | Self::Cursor512Age
        ) || self.full_credit()
    }
}

#[derive(Clone, Copy, Debug)]
enum Fault {
    Clean,
    Burst,
    LoseOne,
    Blackout(u32),
    ForwardBlackout(u32),
    ReverseBlackout(u32),
    BurstBlackout(u32),
    StaticBlackout(u32),
    ReaderPause(u32),
    Periodic,
    PeriodicStatic,
}

impl Fault {
    fn periodic(self) -> bool {
        matches!(self, Self::Periodic | Self::PeriodicStatic)
    }

    fn duration(self) -> Duration {
        match self {
            Self::Periodic | Self::PeriodicStatic => periodic::span(),
            Self::Blackout(ms)
            | Self::ForwardBlackout(ms)
            | Self::ReverseBlackout(ms)
            | Self::BurstBlackout(ms)
            | Self::StaticBlackout(ms)
            | Self::ReaderPause(ms) => MS * ms,
            _ => Duration::ZERO,
        }
    }

    fn blocks(self, forward: bool) -> bool {
        match self {
            Self::Blackout(_) | Self::BurstBlackout(_) | Self::StaticBlackout(_) => true,
            Self::ForwardBlackout(_) => forward,
            Self::ReverseBlackout(_) => !forward,
            _ => false,
        }
    }

    fn last_capture(self) -> u64 {
        let span = match self {
            Self::StaticBlackout(_) => self.duration() / 2,
            Self::PeriodicStatic => self.duration() - periodic::PAUSE / 2,
            _ => self.duration() + 1500 * MS,
        };
        latest(WARMUP + span, u64::MAX)
    }

    // One sync burst and 59 smaller deltas in place of 60 ordinary
    // markers. The offered byte budget is identical over that second.
    fn marker(self, raw: u64) -> (bool, usize) {
        if matches!(self, Self::Burst | Self::BurstBlackout(_)) && (HZ..2 * HZ).contains(&raw) {
            const SAVED: usize = 10_315;
            if raw == HZ {
                (true, BYTES + (HZ as usize - 1) * SAVED)
            } else {
                (false, BYTES - SAVED)
            }
        } else {
            (raw == 0, BYTES)
        }
    }
}

fn serialization_time(bytes: usize) -> Duration {
    Duration::from_nanos(bytes as u64 * 125) // 64 Mbit/s
}

// Shape the forward path only. Replies pass through immediately. Drop at
// proxy ingress in the specified directions. Keep pre-event packets
// already on the simulated link. No modification of OS networking or traffic.
async fn relay(
    socket: &UdpSocket,
    host: SocketAddr,
    receiver: SocketAddr,
    fault: Fault,
    onset: &Cell<Option<Instant>>,
    dropped: &Cell<usize>,
) {
    let mut pending = VecDeque::<(Instant, Vec<u8>)>::new();
    let mut free = Instant::now();
    let mut buf = vec![0; 65_535];
    loop {
        while pending.front().is_some_and(|v| v.0 <= Instant::now()) {
            let (_, bytes) = pending.pop_front().unwrap();
            socket.send_to(&bytes, receiver).await.unwrap();
        }
        let wake = pending.front().map_or_else(Instant::now, |v| v.0);
        let (count, source) = tokio::select! {
            biased;
            _ = sleep_until(wake), if !pending.is_empty() => continue,
            packet = socket.recv_from(&mut buf) => packet.unwrap(),
        };
        if source != host && source != receiver {
            continue;
        }
        let now = Instant::now();
        if let Some(t) = onset.get()
            && now >= t
            && ((fault.blocks(source == host) && now < t + fault.duration())
                || matches!(fault, Fault::LoseOne)
                    && source == host
                    && count > 512
                    && dropped.get() == 0)
        {
            dropped.set(dropped.get() + 1);
            continue;
        }
        if source == host {
            // 64 Mbit/s, 8ms fixed propagation. Fail on proxy overload rather
            // than introducing unmeasured queue loss.
            let ready = free.max(now);
            let service = serialization_time(count);
            free = match onset.get() {
                Some(t) if fault.periodic() => periodic::finish(t, ready, service),
                _ => ready + service,
            };
            assert!(pending.len() < 1024);
            pending.push_back((free + 8 * MS, buf[..count].to_vec()));
        } else {
            socket.send_to(&buf[..count], host).await.unwrap();
        }
    }
}

fn due(raw: u64) -> Duration {
    Duration::from_nanos((raw * 1_000_000_000).div_ceil(HZ))
}

fn latest(elapsed: Duration, last: u64) -> u64 {
    ((elapsed.as_nanos() * u128::from(HZ) / 1_000_000_000) as u64).min(last)
}

#[test]
fn latest_raw_source_is_never_early_and_includes_the_final_static_picture() {
    for index in 1..=200 {
        assert_eq!(latest(due(index), 200), index);
        assert_eq!(latest(due(index) - Duration::from_nanos(1), 200), index - 1);
    }
    assert_eq!(latest(Duration::from_secs(8), 200), 200);
}

#[test]
fn interruption_direction_does_not_affect_the_opposite_path() {
    for (fault, expected) in [
        (Fault::ReaderPause(300), [false, false]),
        (Fault::ForwardBlackout(300), [true, false]),
        (Fault::ReverseBlackout(300), [false, true]),
        (Fault::Blackout(300), [true, true]),
        (Fault::BurstBlackout(300), [true, true]),
        (Fault::StaticBlackout(300), [true, true]),
    ] {
        assert_eq!(fault.duration(), 300 * MS);
        assert_eq!([fault.blocks(true), fault.blocks(false)], expected);
    }
}

#[test]
fn burst_conserves_the_offered_bytes() {
    let total = |fault: Fault| (HZ..2 * HZ).map(|i| fault.marker(i).1).sum::<usize>();
    assert_eq!(total(Fault::Burst), total(Fault::Clean));
    assert_eq!(Fault::Burst.marker(HZ), (true, 658_585));
}

// Model the native three reservations including the writer. Encoding takes
// zero simulated time. Coalesce only *raw* work when admission resumes.
async fn admit(
    start: Instant,
    last: u64,
    tx: mpsc::Sender<u64>,
    credit: Option<&ReadBudget>,
) -> Vec<(u64, Instant)> {
    let mut admitted = Vec::new();
    let mut next = 0;
    while next <= last {
        sleep_until(start + due(next)).await;
        // Reserve *before* choosing the source image. The codec never
        // sees the obsolete captures, and no encoded picture is abandoned.
        if let Some(s) = credit {
            s.acquire().await;
        }
        let permit = tx.reserve().await.unwrap();
        let now = Instant::now();
        let raw = latest(now - start, last);
        assert!(raw >= next);
        if let Some(s) = credit {
            s.record(start + due(raw));
        }
        admitted.push((raw, now));
        permit.send(raw);
        next = raw + 1;
    }
    admitted
}

// A connection-wide ACK frame indicates path activity, not that a particular
// video picture arrived. Unrelated traffic may therefore release this early.
#[derive(Default)]
struct AckSilence {
    progress: Option<u64>,
    first: Option<Instant>,
}

impl AckSilence {
    fn should_hold(&mut self, now: Instant, acks: u64, rtt: Duration, idle: bool) -> bool {
        if idle {
            *self = Self::default();
        } else if self.progress != Some(acks) {
            self.progress = Some(acks);
            self.first = Some(now);
        } else if self
            .first
            .is_some_and(|t| now - t >= (rtt * 2).max(40 * MS))
        {
            // At least two writes without progress. Never wait twice on
            // the same ACK count, even if the first wait times out.
            self.first = None;
            return true;
        }
        false
    }
}

#[test]
fn ack_gate_requires_repeated_writes_and_resets_on_progress_or_idle() {
    let mut gate = AckSilence::default();
    let t = Instant::now();
    assert!(!gate.should_hold(t, 7, MS, false));
    assert!(!gate.should_hold(t + 39 * MS, 7, MS, false));
    assert!(gate.should_hold(t + 40 * MS, 7, MS, false));
    assert!(!gate.should_hold(t + 800 * MS, 7, MS, false));
    assert!(!gate.should_hold(t + 810 * MS, 8, 30 * MS, false));
    assert!(!gate.should_hold(t + 869 * MS, 8, 30 * MS, false));
    assert!(gate.should_hold(t + 870 * MS, 8, 30 * MS, false));
    assert!(!gate.should_hold(t + 880 * MS, 9, MS, false));
    assert!(!gate.should_hold(t + 950 * MS, 9, MS, true));
    assert!(!gate.should_hold(t + 1200 * MS, 9, MS, false));
}

#[test]
fn acknowledgments_restart_the_deadline_even_after_a_slow_write() {
    let mut gate = AckSilence::default();
    let t = Instant::now();
    assert!(!gate.should_hold(t, 2, MS, false));
    assert!(!gate.should_hold(t + 30 * MS, 2, MS, false));
    assert!(!gate.should_hold(t + 85 * MS, 3, MS, false));
    assert!(!gate.should_hold(t + 100 * MS, 3, MS, false));
    assert!(gate.should_hold(t + 125 * MS, 3, MS, false));
}

#[derive(Default)]
struct WriterMeasurements {
    peak: Duration,
    waits: usize,
    held: Duration,
    timeouts: usize,
}

async fn write(
    host: &PeerConnection,
    fault: Fault,
    window: Window,
    mut rx: mpsc::Receiver<u64>,
) -> WriterMeasurements {
    let mut media = host.open_video().await.unwrap();
    if matches!(window, Window::Priority) {
        media.set_priority(-1).unwrap();
    }
    let mut metrics = WriterMeasurements::default();
    let mut gate = AckSilence::default();
    let mut previous = Duration::ZERO;
    let mut picture = video::VideoFrame {
        keyframe: true,
        captured_ns: 0,
        capture_delay_ns: 0,
        encode_ns: 0,
        bytes: vec![0; BYTES],
    };
    let mut encoded = 0_u64;
    while let Some(raw) = rx.recv().await {
        let (sync, size) = fault.marker(raw);
        picture.keyframe = sync;
        picture.bytes.resize(size, 0);
        picture.captured_ns = due(raw).as_nanos() as u64;
        picture.bytes[..8].copy_from_slice(&encoded.to_be_bytes());
        // Isolate the cost of serially opening credit for a large sync.
        let relief = matches!(window, Window::Relief) && sync && size > 128 * 1024;
        if relief {
            host.0.set_send_window(1024 * 1024);
        }
        let start = Instant::now();
        timeout(Duration::from_secs(2), async {
            if size > 128 * 1024 && matches!(window, Window::Chunked | Window::Paced) {
                // Both controls pay exactly the same fixture-only copy.
                // Keep the wire format, bytes, order and reader unchanged.
                let mut unit = Vec::with_capacity(size + 64);
                video::write_frame(&mut unit, &picture).await?;
                for (i, part) in unit.chunks(16_384).enumerate() {
                    if matches!(window, Window::Paced) && i != 0 {
                        // Optimistic oracle: only the fixture knows the
                        // forward service rate. No pacing after a late wake.
                        let deadline = start + serialization_time(i * 16_384);
                        if deadline > Instant::now() {
                            sleep_until(deadline).await;
                        }
                    }
                    media.write_all(part).await?;
                }
                Ok(())
            } else {
                video::write_frame(&mut media, &picture).await
            }
        })
        .await
        .expect("production write timeout")
        .unwrap();
        metrics.peak = metrics.peak.max(start.elapsed());
        if relief {
            host.0.set_send_window(128 * 1024);
        }
        if matches!(window, Window::AckGate) {
            let begin = Instant::now();
            let stats = host.0.stats();
            let acks = stats.frame_rx.acks;
            // Release the last frame promptly and don't count an inactive
            // source interval as a blocked link when capture resumes.
            let idle = (rx.is_closed() && rx.is_empty()) || due(raw) - previous > 250 * MS;
            previous = due(raw);
            if gate.should_hold(begin, acks, stats.path.rtt, idle) {
                let deadline = begin + 750 * MS;
                metrics.waits += 1;
                while host.0.stats().frame_rx.acks == acks {
                    let now = Instant::now();
                    if now >= deadline {
                        metrics.timeouts += 1;
                        break;
                    }
                    sleep_until(deadline.min(now + 3 * MS)).await;
                }
                metrics.held += begin.elapsed();
            }
        }
        encoded += 1;
    }
    media.finish().unwrap();
    assert!(media.stopped().await.unwrap().is_none());
    metrics
}

// This stream is local to the fixture and has one writer. Validate the
// complete sequence before returning each credit, including the last one.
async fn receipts(host: &PeerConnection, window: Window, credit: &ReadBudget) -> Vec<Instant> {
    if !window.receipts() {
        return Vec::new();
    }
    let mut input = host.0.accept_uni().await.unwrap();
    let mut returned = Vec::new();
    let mut buf = [0; 8];
    loop {
        let Some(n) = input.read(&mut buf).await.unwrap() else {
            return returned;
        };
        if n < buf.len() {
            input.read_exact(&mut buf[n..]).await.unwrap();
        }
        assert_eq!(u64::from_be_bytes(buf), returned.len() as u64);
        let now = Instant::now();
        returned.push(now);
        if window.gated() {
            credit.release(now);
        }
    }
}

async fn read(
    receiver: &PeerConnection,
    fault: Fault,
    last: u64,
    start: Instant,
    window: Window,
) -> Vec<(Duration, Instant)> {
    let mut media = receiver.accept_video().await.unwrap();
    let mut feedback = if window.receipts() {
        Some(receiver.0.open_uni().await.unwrap())
    } else {
        None
    };
    let mut samples = Vec::new();
    let mut paused = false;
    loop {
        let picture = video::read_frame(&mut media).await.unwrap();
        if !paused && matches!(fault, Fault::ReaderPause(_)) && start.elapsed() >= WARMUP {
            // Model a reader that cannot hand off its completed frame.
            // Packet transport continues during this pause.
            paused = true;
            sleep_until(start + WARMUP + fault.duration()).await;
        }
        let at = Instant::now();
        let captured = Duration::from_nanos(picture.captured_ns);
        let expected = fault.marker(latest(captured, last));
        assert_eq!((picture.keyframe, picture.bytes.len()), expected);
        assert_eq!(picture.bytes[..8], (samples.len() as u64).to_be_bytes());
        if let Some(output) = feedback.as_mut() {
            output.write_all(&picture.bytes[..8]).await.unwrap();
        }
        samples.push((captured, at));
        if captured == due(last) {
            assert!(media.read(&mut [0]).await.unwrap().is_none());
            if let Some(mut output) = feedback {
                output.finish().unwrap();
            }
            return samples;
        }
    }
}

fn ms(t: Duration) -> f64 {
    t.as_secs_f64() * 1000.
}

fn percentile(values: &[Duration], p: usize) -> Duration {
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    sorted[(p * sorted.len()).div_ceil(100) - 1]
}

// Time to the first of five fresh reads. Only pictures captured after
// service resumed can start the streak. Limit the input to one event.
fn fresh_ms(
    start: Instant,
    resume: Instant,
    read: &[(Duration, Instant)],
    ages: &[Duration],
    reference: Duration,
) -> String {
    let eligible = read.partition_point(|v| v.0 < resume - start);
    ages[eligible..]
        .windows(5)
        .position(|w| w.iter().all(|&age| age <= reference + due(1)))
        .map(|offset| format!("{:.2}", ms(read[eligible + offset].1 - resume)))
        .unwrap_or_else(|| "unresolved".into())
}

fn report(
    start: Instant,
    fault: Fault,
    dropped: usize,
    window: Window,
    writer: WriterMeasurements,
    admitted: &[(u64, Instant)],
    read: &[(Duration, Instant)],
) {
    assert_eq!(admitted.len(), read.len());
    assert_eq!(admitted[0].0, 0, "missed the start of the trial");
    let last = admitted.last().unwrap().0;
    let mut backlog = 0;
    let mut ages = Vec::new();
    for (i, ((raw, since), (capture, at))) in admitted.iter().zip(read).enumerate() {
        assert_eq!(due(*raw), *capture);
        backlog = backlog.max(i + 1 - read.partition_point(|v| v.1 < *since));
        ages.push(*at - (start + *capture));
    }
    match fault {
        Fault::Clean | Fault::ReaderPause(_) | Fault::Periodic | Fault::PeriodicStatic => {
            assert_eq!(dropped, 0);
        }
        Fault::Burst | Fault::BurstBlackout(_) => {
            assert_eq!(dropped == 0, matches!(fault, Fault::Burst));
            assert!(admitted.iter().any(|a| a.0 == HZ), "missed the sync burst");
        }
        Fault::LoseOne => assert_eq!(dropped, 1),
        Fault::Blackout(_)
        | Fault::ForwardBlackout(_)
        | Fault::ReverseBlackout(_)
        | Fault::StaticBlackout(_) => {
            assert!(dropped > 0);
        }
    }
    if window.gated() {
        assert!(backlog <= READ_BUDGET);
    }
    let onset = start + WARMUP;
    let end = onset + fault.duration();
    let before = read.partition_point(|v| v.1 < onset);
    let after = read.partition_point(|v| v.1 < end);
    if matches!(fault, Fault::StaticBlackout(_) | Fault::PeriodicStatic) {
        assert_eq!(last, fault.last_capture());
        let (capture, received) = *read.last().unwrap();
        let pause = if fault.periodic() {
            periodic::PAUSE
        } else {
            fault.duration()
        };
        assert!(start + capture > end - pause && start + capture < end);
        assert!(received >= end);
        println!(
            "static {fault:?} {window:?} received={} raw_superseded={} peak_unread={backlog} final_age_ms={:.2} after_restore_ms={:.2}",
            read.len(),
            last + 1 - read.len() as u64,
            ms(received - (start + capture)),
            ms(received - end),
        );
        return;
    }
    assert!(
        before >= 40 && after + 5 <= read.len(),
        "insufficient baseline or tail"
    );
    let reference = percentile(&ages[..before], 50);
    if fault.periodic() {
        periodic::report(start, window, read, &ages, reference);
    }
    let gap = read[before - 1..]
        .windows(2)
        .map(|w| w[1].1 - w[0].1)
        .max()
        .unwrap();
    let stale = ages[after..]
        .iter()
        .filter(|&&age| age > reference + due(1))
        .count();
    let fresh = fresh_ms(start, end, read, &ages, reference);
    println!(
        "{fault:?},{window:?},{dropped},{},{},{backlog},{:.2},{:.2},{:.2},{:.2},{:.2},{stale},{fresh},{:.2},{},{:.2},{}",
        read.len(),
        last + 1 - read.len() as u64,
        ms(reference),
        ms(gap),
        ms(percentile(&ages[before..], 95)),
        ms(percentile(&ages[before..], 99)),
        ms(percentile(&ages[before..], 100).saturating_sub(reference)),
        ms(writer.peak),
        writer.waits,
        ms(writer.held),
        writer.timeouts,
    );
}

// Drive the negotiated cursor implementation without moving the OS pointer.
// The shape channel is opened first here, so wait for its first revision
// before allowing the media reader to accept another unidirectional stream.
async fn with_motion(
    host: &PeerConnection,
    receiver: &PeerConnection,
    start: Instant,
    fault: Fault,
    window: Window,
    transfer: impl Future<Output = ()>,
) {
    use cursor::{Event, Position, Shape};
    assert!(host.supports_cursor() && receiver.supports_cursor());
    let mut stream = host.open_video().await.unwrap();
    let mut shape = Shape {
        revision: 1,
        width: 32,
        height: 32,
        geometry: [0.02, 0.03, 0.01, 0.015],
        rgba: vec![128; 4096],
    };
    cursor::write_shape(&mut stream, &shape).await.unwrap();
    let mut revision = 0;
    let mut visible = false;
    let mut newest = 0;
    let mut age = Vec::new();
    let mut arrivals = Vec::new();
    let (sender, ready) = tokio::sync::oneshot::channel();
    let mut first = Some(sender);
    let step = 8 * MS;
    let resume = start + WARMUP + fault.duration();
    let hide_at = resume + 1100 * MS;
    let hidden = Notify::new();
    let mut recovered = None;
    let listener = cursor::receive(receiver, |event| match event {
        Event::Shape(s) => {
            assert_eq!(s.revision, revision + 1);
            revision = s.revision;
            if let Some(notify) = first.take() {
                notify.send(()).unwrap();
            }
        }
        Event::Position(p) => {
            visible = p.visible;
            let scheduled = start + step * (p.sequence - 1) as u32;
            if !visible && scheduled >= hide_at {
                hidden.notify_one();
            }
            if visible {
                assert_eq!(p.revision, revision);
                assert!(p.sequence > newest);
                newest = p.sequence;
                let now = Instant::now();
                assert!(now >= scheduled);
                age.push(now - scheduled);
                arrivals.push(now);
                if scheduled >= resume {
                    recovered.get_or_insert(now - resume);
                }
            }
        }
    });
    let positions = async {
        let mut next = 0u32;
        let mut changed = false;
        let mut hides = 0;
        while hides < 3 {
            sleep_until(start + next * step).await;
            let tick = (start.elapsed().as_millis() / step.as_millis()) as u32;
            let delay = tick * step;
            if !changed && delay >= WARMUP {
                shape.revision = 2;
                shape.rgba.fill(224);
                cursor::write_shape(&mut stream, &shape).await.unwrap();
                changed = true;
            }
            let show = start + delay < hide_at;
            if !show {
                hides += 1;
            }
            cursor::send_position(
                host,
                Position {
                    sequence: u64::from(tick) + 1,
                    revision: if changed { 2 } else { 1 },
                    visible: show,
                    x: tick.wrapping_mul(1543) as u16,
                    y: tick.wrapping_mul(3011) as u16,
                },
            )
            .unwrap();
            next = tick + 1;
        }
        // The final static picture may finish long before position traffic.
        // Observe an actual hide rather than relying on an earlier lease expiry.
        if matches!(fault, Fault::StaticBlackout(_) | Fault::PeriodicStatic) {
            hidden.notified().await;
        }
    };
    tokio::select! {
        result = listener => panic!("cursor receiver stopped early: {result:?}"),
        _ = async {
            ready.await.unwrap();
            assert!(Instant::now() < start);
            tokio::join!(positions, transfer);
        } => {}
    }
    assert_eq!(revision, 2);
    assert!(!visible, "stale pointer after exit");
    assert!(age.len() >= 2);
    let gap = arrivals.windows(2).map(|w| w[1] - w[0]).max().unwrap();
    println!(
        "cursor {fault:?} {window:?} updates={} scheduled_age_p50_p95_p99_max_ms={:.2}/{:.2}/{:.2}/{:.2} gap_ms={:.2} fresh_ms={:.2}",
        age.len(),
        ms(percentile(&age, 50)),
        ms(percentile(&age, 95)),
        ms(percentile(&age, 99)),
        ms(percentile(&age, 100)),
        ms(gap),
        ms(recovered.unwrap())
    );
}

fn peers(a: &Identity, b: &Identity, window: Window) -> (PairedEndpoint, PairedEndpoint) {
    if window.motion() {
        let cert = a.certificate_der();
        let receiver = PairedEndpoint::bind_cursor_with_credit(
            "127.0.0.1:0".parse().unwrap(),
            b,
            &TrustedPeer::verify(cert, fingerprint(cert)).unwrap(),
            window.full_credit(),
        )
        .unwrap();
        return (with_cursor(a, b), receiver);
    }
    let cert = b.certificate_der();
    let host = PairedEndpoint::bind_with_transport(
        "127.0.0.1:0".parse().unwrap(),
        a,
        &TrustedPeer::verify(cert, fingerprint(cert)).unwrap(),
        &[STATISTICS_ALPN, ALPN],
        |config| {
            if matches!(window, Window::Tight | Window::Relief) {
                config.send_window(128 * 1024);
            }
        },
    )
    .unwrap();
    (host, endpoint(b, a))
}

async fn trial(fault: Fault, window: Window, probes: bool) {
    let (host, receiver) = peers(
        &Identity::generate().unwrap(),
        &Identity::generate().unwrap(),
        window,
    );
    let proxy = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let onset = Cell::new(None);
    let dropped = Cell::new(0);
    let relay = relay(
        &proxy,
        host.local_addr().unwrap(),
        receiver.local_addr().unwrap(),
        fault,
        &onset,
        &dropped,
    );
    let run = async {
        let (h, r) =
            tokio::try_join!(host.connect(proxy.local_addr().unwrap()), receiver.accept()).unwrap();
        let start = Instant::now() + if window.motion() { 100 * MS } else { 20 * MS };
        onset.set(Some(start + WARMUP));
        let transfer = async {
            let last = fault.last_capture();
            let (tx, rx) = mpsc::channel(2);
            let credit = ReadBudget::new(matches!(
                window,
                Window::Cursor512Age | Window::Cursor1024Age
            ));
            let gate = window.gated().then_some(&credit);
            let (admitted, writer, samples, received, _) = tokio::join!(
                admit(start, last, tx, gate),
                write(&h, fault, window, rx),
                read(&r, fault, last, start, window),
                receipts(&h, window, &credit),
                async {
                    if probes {
                        feedback::control(&h, &r, start, fault, window).await;
                    }
                },
            );
            assert_eq!(
                received.len(),
                if window.receipts() { samples.len() } else { 0 }
            );
            credit.verify_drained();
            if probes && window.receipts() {
                credit.report(fault, window, start, &samples, &received);
            }
            report(
                start,
                fault,
                dropped.get(),
                window,
                writer,
                &admitted,
                &samples,
            );
        };
        if window.motion() {
            with_motion(&h, &r, start, fault, window, transfer).await;
        } else {
            transfer.await;
        }
        h.close();
    };
    tokio::select! {
        _ = relay => unreachable!(),
        _ = run => {}
    }
}

#[tokio::test]
#[ignore = "local-only real-time QUIC interruption experiment"]
async fn wireless_recovery() {
    compare(&[Window::Stock, Window::Tight, Window::Relief]).await;
}

#[tokio::test]
#[ignore = "local-only ACK silence experiment"]
async fn wireless_ack_recovery() {
    compare(&[Window::Stock, Window::AckGate]).await;
}

#[tokio::test]
#[ignore = "local-only complete-read feedback experiment"]
async fn wireless_read_recovery() {
    compare(&[Window::Stock, Window::Receipts, Window::ReadGate]).await;
}

#[tokio::test]
#[ignore = "local-only media burst and independent cursor experiment"]
async fn wireless_cursor_recovery() {
    compare(&[Window::Cursor512, Window::Cursor1024]).await;
}

// Can byte credit accommodate a whole sync without also admitting a
// half-second of small pictures? Hold the byte budget and cursor fixed.
#[tokio::test]
#[ignore = "local-only combined complete-read and independent cursor experiment"]
async fn bounded_cursor_recovery() {
    compare(&[Window::Cursor1024, Window::Cursor1024Bounded]).await;
}

// Bound how much of the cursor tail can be attributed to filling the link
// ahead of a datagram. The oracle may only be used on this simulated path.
#[tokio::test]
#[ignore = "local-only burst serialization, stream priority and cursor scheduling"]
async fn paced_cursor_recovery() {
    report_header();
    let arms = [
        Window::Cursor1024Bounded,
        Window::Priority,
        Window::Chunked,
        Window::Paced,
    ];
    for fault in [Fault::Burst, Fault::BurstBlackout(300)] {
        for &window in arms.iter().chain(arms.iter().rev()) {
            timeout(Duration::from_secs(8), trial(fault, window, true))
                .await
                .unwrap();
        }
    }
}

// Reverse loss removes both receipt feedback and transport ACKs. Comparing
// the two arms measures the incremental effect of gating under that fault.
#[tokio::test]
#[ignore = "local-only one-way interruption with media and independent cursor"]
async fn asymmetric_recovery() {
    compare_faults(
        &[Window::Cursor1024, Window::Cursor1024Bounded],
        [100, 300, 600]
            .into_iter()
            .flat_map(|ms| [Fault::ForwardBlackout(ms), Fault::ReverseBlackout(ms)]),
    )
    .await;
}

async fn compare(policies: &[Window]) {
    compare_faults(
        policies,
        [
            Fault::Clean,
            Fault::Burst,
            Fault::LoseOne,
            Fault::Blackout(100),
            Fault::Blackout(300),
            Fault::Blackout(600),
            Fault::ReaderPause(300),
            Fault::BurstBlackout(300),
        ],
    )
    .await;
}

fn report_header() {
    println!(
        "fault,window,proxy_drops,received,raw_superseded,peak_unread,base_age_ms,gap_ms,age_p95_ms,age_p99_ms,peak_excess_ms,stale_reads,fresh_ms,peak_write_ms,waits,held_ms,timeouts"
    );
}

async fn compare_faults(policies: &[Window], faults: impl IntoIterator<Item = Fault>) {
    report_header();
    for fault in faults {
        if matches!(fault, Fault::BurstBlackout(_)) && !policies.iter().any(|w| w.motion()) {
            continue;
        }
        if matches!(fault, Fault::ReaderPause(_))
            && !policies.iter().any(|w| w.receipts() || w.motion())
        {
            continue;
        }
        for &window in policies.iter().chain(policies.iter().rev()) {
            // Relief and Tight are identical whenever no large keyframe is sent.
            if matches!(window, Window::Relief) && !matches!(fault, Fault::Burst) {
                continue;
            }
            timeout(Duration::from_secs(8), trial(fault, window, false))
                .await
                .unwrap();
        }
    }
}
