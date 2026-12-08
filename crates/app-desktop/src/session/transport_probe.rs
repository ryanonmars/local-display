//! Opt-in LAN diagnostic using the same pinned QUIC endpoints and media framing
//! as a display session. No capture, codecs or display windows are involved.

use super::{SessionResult, checked_text, parse_address, runtime};
use display_transport::{
    Identity, PairedEndpoint, PeerConnection, TrustedPeer, fingerprint,
    video::{VideoFrame, read_frame, write_frame},
};
use std::{ffi::OsString, net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::{Instant, sleep_until, timeout},
};

const MAGIC: &[u8; 5] = b"LDB01";
const HZ: u32 = 60;
const RUN: Duration = Duration::from_secs(15);
const FRAME_COUNT: u32 = RUN.as_secs() as u32 * HZ;
const CALIBRATION_PROBES: usize = 5;
const TEST_TIMEOUT: Duration = Duration::from_secs(40);

pub(super) fn command(args: &[OsString]) -> SessionResult {
    match args {
        [action, rate] if action == "loopback" => {
            let size = frame_size(checked_text(rate)?.parse()?)?;
            runtime()?.block_on(async { timeout(TEST_TIMEOUT, loopback(size, FRAME_COUNT)).await })??;
        }
        [action, addr, label, rate] if action == "listen" => {
            let size = frame_size(checked_text(rate)?.parse()?)?;
            let address = parse_address(addr)?;
            let identity = display_pairing::load_identity()?;
            let peer = display_pairing::load_trusted_peer(checked_text(label)?)?;
            runtime()?.block_on(async {
                let endpoint = PairedEndpoint::bind(address, &identity, &peer)?;
                println!("Ready for trusted transport probe on {}", endpoint.local_addr()?);
                // Keep the diagnostic listener short lived, even if nobody connects.
                let connection = timeout(Duration::from_secs(60), async {
                    loop {
                        match endpoint.accept().await {
                            Err(display_transport::TransportError::Timeout(_)) => continue,
                            result => return result,
                        }
                    }
                }).await??;
                timeout(TEST_TIMEOUT, send(&connection, size, FRAME_COUNT)).await?
            })?;
        }
        [action, addr, label] if action == "receive" => {
            let address = parse_address(addr)?;
            let identity = display_pairing::load_identity()?;
            let peer = display_pairing::load_trusted_peer(checked_text(label)?)?;
            runtime()?.block_on(async {
                let bind: SocketAddr = if address.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }.parse()?;
                let endpoint = PairedEndpoint::bind(bind, &identity, &peer)?;
                let connection = endpoint.connect(address).await?;
                timeout(TEST_TIMEOUT, receive(&connection)).await?
            })?;
        }
        _ => return Err(
            "usage: --bench-transport listen LOCAL_IP:PORT PAIRED_LABEL MBPS | receive HOST_IP:PORT PAIRED_LABEL | loopback MBPS".into()
        ),
    }
    Ok(())
}

fn frame_size(mbps: u32) -> SessionResult<usize> {
    if !(1..=60).contains(&mbps) {
        return Err("transport probe rate must be 1–60 Mbps".into());
    }
    Ok((mbps * 1_000_000 / 8 / HZ) as usize)
}

fn probe_pin(identity: &Identity) -> SessionResult<TrustedPeer> {
    let der = identity.certificate_der();
    Ok(TrustedPeer::verify(der, fingerprint(der))?)
}

async fn loopback(size: usize, frames: u32) -> SessionResult {
    let mac = Identity::generate()?;
    let receiver = Identity::generate()?;
    let bind = "127.0.0.1:0".parse()?;
    let tx = PairedEndpoint::bind(bind, &mac, &probe_pin(&receiver)?)?;
    let rx = PairedEndpoint::bind(bind, &receiver, &probe_pin(&mac)?)?;
    let address = tx.local_addr()?;
    tokio::try_join!(
        async {
            let connection = tx.accept().await?;
            send(&connection, size, frames).await
        },
        async {
            let connection = rx.connect(address).await?;
            receive(&connection).await
        }
    )?;
    Ok(())
}

async fn send(connection: &PeerConnection, size: usize, frames: u32) -> SessionResult {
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
    let mut frame = VideoFrame {
        keyframe: false,
        captured_ns: 0,
        capture_delay_ns: 0,
        encode_ns: 0,
        bytes: vec![0; size],
    };
    let start = Instant::now();
    let mut writes = Vec::with_capacity(frames as usize);
    let mut lateness = Vec::with_capacity(frames as usize);
    let path_start = connection.path_metrics();
    for index in 0..frames {
        let due = start + Duration::from_nanos(u64::from(index) * 1_000_000_000 / u64::from(HZ));
        sleep_until(due).await;
        let write_start = Instant::now();
        lateness.push(ns_ms(
            write_start.saturating_duration_since(due).as_nanos() as i128
        ));
        // Frame sequence in an otherwise opaque synthetic payload.
        frame.bytes[..4].copy_from_slice(&index.to_be_bytes());
        frame.captured_ns = elapsed_ns(epoch);
        timeout(Duration::from_secs(2), write_frame(&mut media, &frame)).await??;
        writes.push(write_start.elapsed().as_secs_f64() * 1000.);
    }
    media.finish()?;
    // Include delivery acknowledgement, not only Quinn accepting the last frame.
    if request.read_u32().await? != frames {
        return Err("receiver did not confirm all diagnostic frames".into());
    }
    let path = connection.path_metrics();
    println!(
        "Confirmed {frames} frames of {size} bytes in {:.3}s · RTT {:.2} ms · QUIC packets sent {} lost {} · congestion events {}",
        start.elapsed().as_secs_f64(),
        path.rtt.as_secs_f64() * 1000.,
        path.sent_packets.saturating_sub(path_start.sent_packets),
        path.lost_packets.saturating_sub(path_start.lost_packets),
        path.congestion_events
            .saturating_sub(path_start.congestion_events),
    );
    distribution("Sender pacing lateness", &mut lateness);
    distribution("QUIC write wait", &mut writes);
    control.finish()?;
    control.stopped().await?;
    Ok(())
}

async fn receive(connection: &PeerConnection) -> SessionResult {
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
    if !(1..=FRAME_COUNT).contains(&frames) || !(4..=frame_size(60)?).contains(&size) {
        return Err("invalid transport diagnostic size".into());
    }

    let mut media = connection.accept_video().await?;
    let mut previous = None;
    let mut gaps = Vec::with_capacity(frames as usize);
    let mut lower = Vec::with_capacity(frames as usize);
    let mut upper = Vec::with_capacity(frames as usize);
    for index in 0..frames {
        let frame = read_frame(&mut media).await?;
        let arrived = elapsed_ns(epoch);
        if frame.bytes.len() != size || frame.bytes[..4] != index.to_be_bytes() {
            return Err("transport diagnostic frame did not match the expected sequence".into());
        }
        if let Some(previous) = previous.replace(arrived) {
            gaps.push(ns_ms(i128::from(arrived.saturating_sub(previous))));
        }
        let (min, max) = clock.age(arrived, frame.captured_ns);
        lower.push(ns_ms(min));
        upper.push(ns_ms(max));
    }
    if media.read(&mut [0; 1]).await?.is_some() {
        return Err("transport diagnostic stream had extra data".into());
    }
    request.write_u32(frames).await?;
    request.finish()?;
    // Await final control acknowledgement so closing the endpoint cannot lose it.
    if control.read(&mut [0; 1]).await?.is_some() {
        return Err("transport diagnostic control stream had extra data".into());
    }
    println!(
        "Received {frames} frames of {size} bytes · clock offset bracket {:.2} ms",
        ns_ms(clock.width()),
    );
    let arrival_span_secs = gaps.iter().sum::<f64>() / 1000.;
    if arrival_span_secs > 0. {
        let fps = gaps.len() as f64 / arrival_span_secs;
        let mbps = fps * size as f64 * 8. / 1e6;
        println!("Delivered {:.2} FPS · {:.2} Mbps", fps, mbps);
    }
    distribution("Frame arrival gap", &mut gaps);
    distribution("Enqueue-to-read age lower bound estimate", &mut lower);
    distribution("Enqueue-to-read age upper bound estimate", &mut upper);
    Ok(())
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
        "{label} · p50 {:.2} ms · p95 {:.2} ms · max {:.2} ms",
        percentile(50),
        percentile(95),
        samples[samples.len() - 1],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_estimate_brackets_age_with_different_origins() {
        let clock = ClockOffset::new(10, 108, 20);
        assert_eq!(clock.width(), 10);
        assert_eq!(clock.age(57, 130), (15, 25));
    }

    #[tokio::test]
    async fn transfers_and_acknowledges_ordered_frames_over_pinned_quic() {
        timeout(Duration::from_secs(8), loopback(2048, 4))
            .await
            .unwrap()
            .unwrap();
    }
}
