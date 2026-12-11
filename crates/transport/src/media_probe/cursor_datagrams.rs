//! Synthetic absolute positions on a dedicated, mutually pinned diagnostic connection.
//! There is no OS input source, production protocol negotiation or visible cursor.
use super::{ClockOffset, ProbeResult, distribution, elapsed_ns, ns_ms};
use crate::{ALPN, Identity, PairedEndpoint, PeerConnection, TransportError, TrustedPeer};
use std::{net::SocketAddr, time::Duration};
use tokio::time::{Instant, MissedTickBehavior, interval_at};

const PACKET_BYTES: usize = 16;
const HZ: u64 = 120;
const SLOTS: u64 = HZ * 15;

impl PairedEndpoint {
    pub fn bind_cursor_benchmark(
        local: SocketAddr,
        identity: &Identity,
        peer: &TrustedPeer,
    ) -> Result<Self, TransportError> {
        Self::bind_with_transport(local, identity, peer, &[ALPN], |config| {
            // Only one 16-byte payload can fit in each queue. Quinn drops an older
            // pending datagram when a new one arrives and never retransmits it.
            config
                .datagram_receive_buffer_size(Some(64))
                .datagram_send_buffer_size(64);
        })
    }
}

impl PeerConnection {
    pub fn benchmark_peer_address(&self) -> SocketAddr {
        self.0.remote_address()
    }
}

pub(super) async fn transmit(
    connection: quinn::Connection,
    epoch: Instant,
    start: Instant,
) -> ProbeResult {
    let mut timer = interval_at(start, Duration::from_nanos(1_000_000_000 / HZ));
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut attempted = 0u32;
    let mut previous_slot = None;
    loop {
        timer.tick().await;
        let slot = (start.elapsed().as_nanos() * u128::from(HZ) / 1_000_000_000) as u64;
        if slot >= SLOTS {
            break;
        }
        if previous_slot.replace(slot) == Some(slot) {
            continue;
        }
        let mut payload = [0; PACKET_BYTES];
        payload[..4].copy_from_slice(&(slot as u32).to_be_bytes());
        payload[4..6].copy_from_slice(&(slot as u16 * 17).to_be_bytes());
        payload[6..8].copy_from_slice(&(slot as u16 * 11).to_be_bytes());
        payload[8..].copy_from_slice(&elapsed_ns(epoch).to_be_bytes());
        connection.send_datagram(payload.to_vec().into())?;
        attempted += 1;
    }
    println!("Synthetic cursor updates offered: {attempted} of {SLOTS} sampling slots");
    Ok(())
}

pub(super) async fn measure(
    connection: quinn::Connection,
    epoch: Instant,
    clock: ClockOffset,
    mut done: tokio::sync::oneshot::Receiver<()>,
) -> ProbeResult {
    let mut previous: Option<(u32, u64, u64)> = None;
    let mut old = 0;
    let mut gap = Vec::with_capacity(SLOTS as usize);
    let mut low = Vec::with_capacity(SLOTS as usize);
    let mut high = Vec::with_capacity(SLOTS as usize);
    let mut stale_high = Vec::with_capacity(SLOTS as usize);
    loop {
        let packet = tokio::select! {
            _ = &mut done => break,
            packet = connection.read_datagram() => packet?,
        };
        let arrived = elapsed_ns(epoch);
        let packet: &[u8; PACKET_BYTES] = packet
            .as_ref()
            .try_into()
            .map_err(|_| "invalid synthetic cursor packet")?;
        let slot = u32::from_be_bytes(packet[..4].try_into()?);
        let sampled = u64::from_be_bytes(packet[8..].try_into()?);
        if u64::from(slot) >= SLOTS {
            return Err("invalid synthetic cursor sequence".into());
        }
        if u16::from_be_bytes(packet[4..6].try_into()?) != slot as u16 * 17
            || u16::from_be_bytes(packet[6..8].try_into()?) != slot as u16 * 11
        {
            return Err("synthetic absolute position differs from expected sample".into());
        }
        if let Some((last, last_arrival, last_sample)) = previous {
            if slot <= last {
                old += 1;
                continue;
            }
            gap.push(ns_ms(i128::from(arrived - last_arrival)));
            stale_high.push(ns_ms(clock.age(arrived, last_sample).1));
        }
        previous = Some((slot, arrived, sampled));
        let (lo, hi) = clock.age(arrived, sampled);
        low.push(ns_ms(lo));
        high.push(ns_ms(hi));
    }
    println!(
        "Synthetic cursor accepted {} novel positions, ignored {old} stale or reordered",
        high.len()
    );
    distribution("Synthetic cursor arrival gap", &mut gap);
    distribution(
        "Synthetic cursor sample-to-read lower age estimate",
        &mut low,
    );
    distribution(
        "Synthetic cursor sample-to-read upper age estimate",
        &mut high,
    );
    distribution(
        "Previous cursor position age before next read · upper estimate",
        &mut stale_high,
    );
    Ok(())
}
