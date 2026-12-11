//! Timed synthetic media on the same pinned connection and framing as a live session.
#[cfg(test)]
mod credit_trials;
pub mod cursor_datagrams;

use crate::{
    PeerConnection,
    video::{VideoFrame, read_frame, write_frame},
};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::{Instant, sleep_until, timeout},
};

pub type ProbeResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
const MAGIC: &[u8; 5] = b"LDB01";
const HZ: u32 = 60;
const RUN: Duration = Duration::from_secs(15);
pub const FRAME_COUNT: u32 = RUN.as_secs() as u32 * HZ;
const CALIBRATION_PROBES: usize = 5;

impl crate::PairedEndpoint {
    /// Let Quinn finish sending terminal ACKs and close packets before a short-lived
    /// diagnostic process exits, particularly on the physical phone.
    pub async fn wait_probe_idle(&self) {
        self.endpoint.wait_idle().await;
    }
}

pub fn frame_size(mbps: u32) -> ProbeResult<usize> {
    if !(1..=60).contains(&mbps) {
        return Err("transport probe rate must be 1–60 Mbps".into());
    }
    Ok((mbps * 1_000_000 / 8 / HZ) as usize)
}

/// Fixed and burst-shaped synthetic access units. The optional burst experiment
/// uses the same byte total and deadlines across every block of sixty frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayloadPattern {
    Flat,
    LargeKeyframes,
    LargeKeyframesWithCursorProbe,
}

impl PayloadPattern {
    fn sizes(self, average: usize) -> ProbeResult<(usize, usize)> {
        if !(4..=frame_size(60)?).contains(&average) {
            return Err("invalid average diagnostic frame size".into());
        }
        match self {
            Self::Flat => Ok((average, average)),
            Self::LargeKeyframes | Self::LargeKeyframesWithCursorProbe => {
                let cycle = average * 60;
                let regular = cycle
                    .checked_sub(717_000)
                    .ok_or("rate too small for synthetic keyframe")?
                    / 59;
                if regular < 4 {
                    return Err("rate too small for numbered delta frames".into());
                }
                Ok((regular, cycle - 59 * regular))
            }
        }
    }

    fn keyframe(self, index: u32) -> bool {
        self != Self::Flat && index.is_multiple_of(60)
    }
}

pub async fn send(connection: &PeerConnection, size: usize, frames: u32) -> ProbeResult {
    send_pattern(connection, size, frames, PayloadPattern::Flat).await
}

pub async fn send_pattern(
    connection: &PeerConnection,
    size: usize,
    frames: u32,
    pattern: PayloadPattern,
) -> ProbeResult {
    if !(1..=FRAME_COUNT).contains(&frames) {
        return Err("invalid transport diagnostic frame count".into());
    }
    let (regular_size, key_size) = pattern.sizes(size)?;
    let (mut control, mut request) = connection.accept_control().await?;
    let mut magic = [0; MAGIC.len()];
    request.read_exact(&mut magic).await?;
    if &magic != MAGIC {
        return Err("expected a transport diagnostic client".into());
    }
    let epoch = Instant::now();
    for _ in 0..CALIBRATION_PROBES {
        if request.read_u8().await? != 1 {
            return Err("invalid transport diagnostic clock probe".into());
        }
        control.write_u64(elapsed_ns(epoch)).await?;
    }
    control.write_u32(frames).await?;
    control.write_u32(size as u32).await?;

    let mut media = connection.open_video().await?;
    let make_frame = |keyframe, size| VideoFrame {
        keyframe,
        captured_ns: 0,
        capture_delay_ns: 0,
        encode_ns: 0,
        bytes: vec![0; size],
    };
    let mut regular = make_frame(false, regular_size);
    let mut large = make_frame(true, key_size);
    let mut key_writes = Vec::new();
    let start = Instant::now();
    let mut writes = Vec::with_capacity(frames as usize);
    let mut lateness = Vec::with_capacity(frames as usize);
    let mut cursor = tokio::task::JoinSet::new();
    if pattern == PayloadPattern::LargeKeyframesWithCursorProbe {
        cursor.spawn(cursor_datagrams::transmit(
            connection.0.clone(),
            epoch,
            start,
        ));
    }
    let path_start = connection.path_metrics();
    for index in 0..frames {
        let due = start + Duration::from_nanos(u64::from(index) * 1_000_000_000 / u64::from(HZ));
        sleep_until(due).await;
        let write_start = Instant::now();
        lateness.push(ns_ms(
            write_start.saturating_duration_since(due).as_nanos() as i128
        ));
        // Frame sequence in an otherwise opaque synthetic payload.
        let frame = if pattern.keyframe(index) {
            &mut large
        } else {
            &mut regular
        };
        frame.bytes[..4].copy_from_slice(&index.to_be_bytes());
        frame.captured_ns = elapsed_ns(epoch);
        timeout(Duration::from_secs(2), write_frame(&mut media, frame)).await??;
        let wait_ms = write_start.elapsed().as_secs_f64() * 1000.;
        writes.push(wait_ms);
        if frame.keyframe {
            key_writes.push(wait_ms);
        }
    }
    if let Some(result) = cursor.join_next().await {
        result??;
    }
    media.finish()?;
    // Include delivery acknowledgement, not only Quinn accepting the last frame.
    if request.read_u32().await? != frames {
        return Err("receiver did not confirm all diagnostic frames".into());
    }
    let path = connection.path_metrics();
    println!(
        "Confirmed {frames} frames · mean payload {size} bytes in {:.3}s · RTT {:.2} ms · QUIC packets sent {} lost {} · congestion events {}",
        start.elapsed().as_secs_f64(),
        path.rtt.as_secs_f64() * 1000.,
        path.sent_packets.saturating_sub(path_start.sent_packets),
        path.lost_packets.saturating_sub(path_start.lost_packets),
        path.congestion_events
            .saturating_sub(path_start.congestion_events),
    );
    distribution("Sender pacing lateness", &mut lateness);
    distribution("QUIC write wait", &mut writes);
    if pattern != PayloadPattern::Flat {
        println!(
            "Synthetic GOP of 60 · large frame {key_size} bytes · 59 regular frames of {regular_size} bytes"
        );
        distribution("Large frame QUIC write wait", &mut key_writes);
    }
    control.finish()?;
    control.stopped().await?;
    Ok(())
}

pub async fn receive(connection: &PeerConnection) -> ProbeResult {
    receive_pattern(connection, PayloadPattern::Flat).await
}

pub async fn receive_pattern(connection: &PeerConnection, pattern: PayloadPattern) -> ProbeResult {
    let (mut request, mut control) = connection.open_control().await?;
    request.write_all(MAGIC).await?;
    let epoch = Instant::now();
    let mut calibration = None::<ClockOffset>;
    for _ in 0..CALIBRATION_PROBES {
        let before = elapsed_ns(epoch);
        request.write_u8(1).await?;
        let remote = control.read_u64().await?;
        let after = elapsed_ns(epoch);
        let sample = ClockOffset::new(before, remote, after);
        if calibration.is_none_or(|best| sample.width() < best.width()) {
            calibration = Some(sample);
        }
    }
    let clock = calibration.expect("at least one clock probe");
    let frames = control.read_u32().await?;
    let size = control.read_u32().await? as usize;
    if !(1..=FRAME_COUNT).contains(&frames) {
        return Err("invalid transport diagnostic frame count".into());
    }

    let (regular_size, key_size) = pattern.sizes(size)?;
    let mut key_gaps = Vec::new();
    let mut key_age_upper = Vec::new();
    let mut key_body_times = Vec::new();
    let mut regular_body_times = Vec::with_capacity(frames as usize);
    let (cursor_done, done) = tokio::sync::oneshot::channel();
    let mut cursor = tokio::task::JoinSet::new();
    if pattern == PayloadPattern::LargeKeyframesWithCursorProbe {
        cursor.spawn(cursor_datagrams::measure(
            connection.0.clone(),
            epoch,
            clock,
            done,
        ));
    }
    let mut media = connection.accept_video().await?;
    let mut previous: Option<(u64, u64)> = None;
    let mut measured_bytes = 0_u64;
    let mut gaps = Vec::with_capacity(frames as usize);
    let mut peak_age_low = Vec::with_capacity(frames as usize);
    let mut peak_age_high = Vec::with_capacity(frames as usize);
    let mut longest_gap = None::<DeliveryGap>;
    let mut lower = Vec::with_capacity(frames as usize);
    let mut upper = Vec::with_capacity(frames as usize);
    for index in 0..frames {
        // Time from the first readable byte to the complete access unit. Replay the
        // consumed header byte locally so validation uses the production frame reader.
        let first = [media.read_u8().await?];
        let first_byte = elapsed_ns(epoch);
        let mut reader = first.as_slice().chain(&mut media);
        let frame = read_frame(&mut reader).await?;
        let arrived = elapsed_ns(epoch);
        let is_keyframe = pattern.keyframe(index);
        let expected_size = if is_keyframe { key_size } else { regular_size };
        if frame.keyframe != is_keyframe
            || frame.bytes.len() != expected_size
            || frame.bytes[..4] != index.to_be_bytes()
        {
            return Err("transport diagnostic frame did not match the expected sequence".into());
        }
        if let Some((previous_arrival, previous_enqueue)) =
            previous.replace((arrived, frame.captured_ns))
        {
            measured_bytes += frame.bytes.len() as u64;
            let gap = DeliveryGap::new(
                index,
                previous_arrival,
                arrived,
                previous_enqueue,
                frame.captured_ns,
            )?;
            let gap_ms = ns_ms(gap.reader_ns.into());
            gaps.push(gap_ms);
            if is_keyframe {
                key_gaps.push(gap_ms);
            }
            if longest_gap.is_none_or(|old| gap.reader_ns > old.reader_ns) {
                longest_gap = Some(gap);
            }
            // Until the next complete frame arrives, the reader can only use the
            // previous one. Include that wait even during a sender-side stall.
            let (low, high) = clock.age(arrived, previous_enqueue);
            peak_age_low.push(ns_ms(low));
            peak_age_high.push(ns_ms(high));
        }
        let (min, max) = clock.age(arrived, frame.captured_ns);
        lower.push(ns_ms(min));
        upper.push(ns_ms(max));
        let body_ms = ns_ms(i128::from(arrived - first_byte));
        if is_keyframe {
            key_age_upper.push(ns_ms(max));
            key_body_times.push(body_ms);
        } else {
            regular_body_times.push(body_ms);
        }
    }
    if media.read(&mut [0; 1]).await?.is_some() {
        return Err("transport diagnostic stream had extra data".into());
    }
    let _ = cursor_done.send(());
    if let Some(result) = cursor.join_next().await {
        result??;
    }
    request.write_u32(frames).await?;
    request.finish()?;
    // Await final control acknowledgement so closing the endpoint cannot lose it.
    if control.read(&mut [0; 1]).await?.is_some() {
        return Err("transport diagnostic control stream had extra data".into());
    }
    println!(
        "Received {frames} frames · mean payload {size} bytes · clock offset bracket {:.2} ms",
        ns_ms(clock.width()),
    );
    let arrival_span_secs = gaps.iter().sum::<f64>() / 1000.;
    if arrival_span_secs > 0. {
        let fps = gaps.len() as f64 / arrival_span_secs;
        let mbps = measured_bytes as f64 * 8. / arrival_span_secs / 1e6;
        println!("Delivered {:.2} FPS · {:.2} Mbps", fps, mbps);
    }
    if let Some(gap) = longest_gap {
        println!(
            "Longest delivery gap before frame {} · reader {:.2} ms · sender enqueue interval {:.2} ms · change in enqueue-to-read delay {:+.2} ms",
            gap.frame,
            ns_ms(gap.reader_ns.into()),
            ns_ms(gap.sender_ns.into()),
            ns_ms(gap.delay_change_ns()),
        );
        println!(
            "Complete-frame read gaps over two 60 Hz periods {} / {} · over 50 ms {} · over 100 ms {}",
            gaps.iter()
                .filter(|&&ms| ms > 2000. / f64::from(HZ))
                .count(),
            gaps.len(),
            gaps.iter().filter(|&&ms| ms > 50.).count(),
            gaps.iter().filter(|&&ms| ms > 100.).count(),
        );
    }
    distribution("Frame arrival gap", &mut gaps);
    distribution(
        "Regular frames · first byte to complete read",
        &mut regular_body_times,
    );
    distribution(
        "Large frames · first byte to complete read",
        &mut key_body_times,
    );
    distribution("Read gap ending at a large frame", &mut key_gaps);
    distribution(
        "Large frame enqueue-to-read upper age estimate",
        &mut key_age_upper,
    );
    distribution("Enqueue-to-read age lower bound estimate", &mut lower);
    distribution("Enqueue-to-read age upper bound estimate", &mut upper);
    distribution(
        "Previous frame age just before next read · lower bound estimate",
        &mut peak_age_low,
    );
    distribution(
        "Previous frame age just before next read · upper bound estimate",
        &mut peak_age_high,
    );
    Ok(())
}

#[derive(Clone, Copy)]
struct DeliveryGap {
    frame: u32,
    reader_ns: u64,
    sender_ns: u64,
}

impl DeliveryGap {
    fn new(
        frame: u32,
        previous_read: u64,
        read: u64,
        previous_send: u64,
        send: u64,
    ) -> ProbeResult<Self> {
        Ok(Self {
            frame,
            reader_ns: read
                .checked_sub(previous_read)
                .ok_or("reader clock went backwards")?,
            sender_ns: send
                .checked_sub(previous_send)
                .ok_or("sender clock went backwards")?,
        })
    }

    /// Interval differences cancel the independent clocks' offsets. Residual
    /// rate drift and scheduling at either endpoint still affect this value.
    fn delay_change_ns(self) -> i128 {
        i128::from(self.reader_ns) - i128::from(self.sender_ns)
    }
}

fn elapsed_ns(epoch: Instant) -> u64 {
    epoch.elapsed().as_nanos() as u64
}

fn ns_ms(ns: i128) -> f64 {
    ns as f64 / 1_000_000.
}

#[derive(Clone, Copy)]
struct ClockOffset {
    low: i128,
    high: i128,
}

impl ClockOffset {
    fn new(before: u64, remote: u64, after: u64) -> Self {
        Self {
            low: i128::from(before) - i128::from(remote),
            high: i128::from(after) - i128::from(remote),
        }
    }

    fn width(self) -> i128 {
        self.high - self.low
    }

    /// Uses bracketing instead of assuming equal delays in both directions.
    /// Independent clock rate drift during the short probe is not compensated.
    fn age(self, arrival: u64, enqueued: u64) -> (i128, i128) {
        let delta = i128::from(arrival) - i128::from(enqueued);
        (delta - self.high, delta - self.low)
    }
}

fn distribution(label: &str, samples: &mut [f64]) {
    if samples.is_empty() {
        return;
    }
    samples.sort_unstable_by(f64::total_cmp);
    let percentile = |percent: usize| samples[(samples.len() * percent).div_ceil(100) - 1];
    println!(
        "{label} · p50 {:.2} ms · p95 {:.2} ms · p99 {:.2} ms · max {:.2} ms",
        percentile(50),
        percentile(95),
        percentile(99),
        samples[samples.len() - 1],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_and_bursty_suites_offer_identical_bytes_per_second() {
        let average = frame_size(44).unwrap();
        let (delta, key) = PayloadPattern::LargeKeyframes.sizes(average).unwrap();
        assert!((717_000..717_059).contains(&key));
        assert_eq!(59 * delta + key, 60 * average);
        assert_eq!(
            (0..FRAME_COUNT)
                .filter(|&n| PayloadPattern::LargeKeyframes.keyframe(n))
                .count(),
            15
        );
        assert!(PayloadPattern::LargeKeyframes.sizes(4).is_err());
    }

    #[test]
    fn clock_estimate_brackets_age_with_different_origins() {
        let clock = ClockOffset::new(10, 108, 20);
        assert_eq!(clock.width(), 10);
        assert_eq!(clock.age(57, 130), (15, 25));
    }

    #[test]
    fn paired_intervals_expose_growth_and_catch_up_across_clock_origins() {
        let stall = DeliveryGap::new(2, 500, 555, 2, 18).unwrap();
        assert_eq!(stall.delay_change_ns(), 39);
        let next = DeliveryGap::new(3, 555, 557, 18, 34).unwrap();
        assert_eq!(next.delay_change_ns(), -14);
        assert!(DeliveryGap::new(4, 557, 573, 34, 4).is_err());
    }

    #[test]
    fn age_before_next_read_includes_source_silence() {
        let clock = ClockOffset::new(100, 0, 102);
        assert_eq!(clock.age(155, 10), (43, 45));
        assert_eq!(clock.age(155, 52), (1, 3));
    }
}
