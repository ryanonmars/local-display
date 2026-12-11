//! Local experiment only. Both endpoints use production framing, authentication and 1 MiB
//! connection limits. Only media stream credit or application submission pacing changes.
use super::{ProbeResult, distribution};
use crate::{ALPN, Identity, PairedEndpoint, PeerConnection, TrustedPeer, fingerprint, video};
use std::time::Duration;
use tokio::time::{Instant, sleep_until, timeout};

const COUNT: usize = 60 * 8;
const KEY_BYTES: usize = 658_600;
const DELTA_BYTES: usize = 17_800;

fn endpoint(identity: &Identity, peer: &Identity, stream_kib: u32) -> ProbeResult<PairedEndpoint> {
    let cert = peer.certificate_der();
    Ok(PairedEndpoint::bind_with_transport(
        "127.0.0.1:0".parse()?,
        identity,
        &TrustedPeer::verify(cert, fingerprint(cert))?,
        &[ALPN],
        |t| {
            t.stream_receive_window((stream_kib * 1024).into());
        },
    )?)
}

async fn payload(keyframe: bool, len: usize) -> ProbeResult<Vec<u8>> {
    let mut wire = Vec::new();
    video::write_frame(
        &mut wire,
        &video::VideoFrame {
            keyframe,
            captured_ns: 0,
            capture_delay_ns: 0,
            encode_ns: 0,
            bytes: vec![0; len],
        },
    )
    .await?;
    Ok(wire)
}

fn due(epoch: Instant, index: usize) -> Instant {
    epoch + Duration::from_nanos(index as u64 * 1_000_000_000 / 60)
}

async fn send(sender: &PeerConnection, epoch: Instant, paced: bool) -> ProbeResult {
    let mut media = sender.open_video().await?;
    let mut key = payload(true, KEY_BYTES).await?;
    let mut delta = payload(false, DELTA_BYTES).await?;
    let mut key_writes = Vec::new();
    let mut lateness = Vec::with_capacity(COUNT);
    let before = sender.0.stats();
    for i in 0..COUNT {
        sleep_until(due(epoch, i)).await;
        let begin = Instant::now();
        lateness.push(begin.saturating_duration_since(due(epoch, i)).as_secs_f64() * 1000.);
        let sync = i.is_multiple_of(60);
        let data = if sync { &mut key } else { &mut delta };
        let seq_at = data.len() - 4;
        data[seq_at..].copy_from_slice(&(i as u32).to_be_bytes());
        if paced && sync {
            // Submit eight parts over seven ms. Only one frame is held by the writer.
            let chunk = data.len().div_ceil(8);
            for (j, bytes) in data.chunks(chunk).enumerate() {
                if j > 0 {
                    sleep_until(begin + Duration::from_millis(j as u64)).await;
                }
                media.write_all(bytes).await?;
            }
        } else {
            media.write_all(data).await?;
        }
        if sync && i > 0 {
            key_writes.push(begin.elapsed().as_secs_f64() * 1000.);
        }
    }
    media.finish()?;
    media.stopped().await?;
    let after = sender.0.stats();
    println!(
        "credit frames TX STREAM_DATA_BLOCKED {} DATA_BLOCKED {}; RX MAX_STREAM_DATA {} MAX_DATA {}; loss {}; final RTT {:.2}ms",
        after.frame_tx.stream_data_blocked - before.frame_tx.stream_data_blocked,
        after.frame_tx.data_blocked - before.frame_tx.data_blocked,
        after.frame_rx.max_stream_data - before.frame_rx.max_stream_data,
        after.frame_rx.max_data - before.frame_rx.max_data,
        after.path.lost_packets - before.path.lost_packets,
        after.path.rtt.as_secs_f64() * 1000.
    );
    distribution("Key write duration", &mut key_writes);
    distribution("Local producer lateness", &mut lateness);
    Ok(())
}

async fn receive(receiver: &PeerConnection, epoch: Instant) -> ProbeResult {
    let mut media = receiver.accept_video().await?;
    let mut previous = None;
    let mut key_gaps = Vec::new();
    let mut key_ages = Vec::new();
    let mut regular_ages = Vec::new();
    for i in 0..COUNT {
        let frame = video::read_frame(&mut media).await?;
        let at = Instant::now();
        let sync = i.is_multiple_of(60);
        let expected_len = if sync { KEY_BYTES } else { DELTA_BYTES };
        assert_eq!(frame.bytes.len(), expected_len);
        assert_eq!(frame.keyframe, sync);
        assert_eq!(frame.bytes[expected_len - 4..], (i as u32).to_be_bytes());
        let age = (at - due(epoch, i)).as_secs_f64() * 1000.;
        if sync {
            if let Some(prev) = previous {
                key_gaps.push(at.duration_since(prev).as_secs_f64() * 1000.);
                key_ages.push(age);
            }
        } else {
            regular_ages.push(age);
        }
        previous = Some(at);
    }
    assert!(media.read(&mut [0]).await?.is_none());
    distribution("Key complete-read gap", &mut key_gaps);
    distribution(
        "Key due-to-complete-read age (same Mac clock)",
        &mut key_ages,
    );
    distribution(
        "Delta due-to-complete-read age (same Mac clock)",
        &mut regular_ages,
    );
    Ok(())
}

#[tokio::test]
#[ignore = "local-only controlled QUIC performance experiment"]
async fn loopback_credit_and_pacing() -> ProbeResult {
    let a = Identity::generate()?;
    let b = Identity::generate()?;
    for (kib, paced) in [
        (512, false),
        (1024, false),
        (1024, true),
        (1024, true),
        (1024, false),
        (512, false),
    ] {
        println!(
            "stream_kib={kib} paced={paced} frames={COUNT} key_bytes={KEY_BYTES} delta_bytes={DELTA_BYTES}"
        );
        let host = endpoint(&a, &b, 512)?;
        let display = endpoint(&b, &a, kib)?;
        let (outgoing, incoming) =
            tokio::try_join!(host.connect(display.local_addr()?), display.accept())?;
        let epoch = Instant::now() + Duration::from_millis(50);
        timeout(Duration::from_secs(12), async {
            tokio::try_join!(send(&outgoing, epoch, paced), receive(&incoming, epoch))
        })
        .await??;
        outgoing.close();
    }
    Ok(())
}
