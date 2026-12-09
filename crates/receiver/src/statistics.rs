use crate::SessionResult;
use display_protocol::{Control, PathStatistics, encode_control};
use display_transport::{PathMetrics, SendStream};
use std::time::Duration;

pub const REPORT_INTERVAL: Duration = Duration::from_secs(5);
pub const CONTROL_TIMEOUT: Duration = Duration::from_secs(3);

/// Quinn's partial write is cancellation-safe. Remember its cursor so that a
/// stop racing a report can finish the report before appending its final frame.
#[derive(Default)]
pub struct ControlOutput {
    bytes: Vec<u8>,
    written: usize,
}

impl ControlOutput {
    pub async fn send(&mut self, stream: &mut SendStream, message: &Control) -> SessionResult {
        debug_assert!(self.bytes.is_empty());
        self.bytes = encode_control(message)?;
        self.flush(stream).await
    }

    pub async fn flush(&mut self, stream: &mut SendStream) -> SessionResult {
        tokio::time::timeout(CONTROL_TIMEOUT, async {
            while self.written < self.bytes.len() {
                self.written += stream.write(&self.bytes[self.written..]).await?;
            }
            self.bytes.clear();
            self.written = 0;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
        })
        .await??;
        Ok(())
    }
}

pub fn milli_rate(count: u64, elapsed: f64) -> u32 {
    (count as f64 * 1e3 / elapsed).round() as u32
}

pub fn average_us(nanos: u64, count: u64) -> Option<u32> {
    nanos
        .checked_div(count)
        .map(|mean| (mean / 1000).min(u64::from(u32::MAX)) as u32)
}

pub fn duration_us(duration: Duration) -> u32 {
    duration.as_micros().min(u128::from(u32::MAX)) as u32
}

pub fn path_sample(now: PathMetrics, previous: PathMetrics) -> PathStatistics {
    PathStatistics {
        rtt_us: duration_us(now.rtt),
        rtt_sample_delta_us: duration_us(now.rtt.abs_diff(previous.rtt)),
        sent_packets: now.sent_packets.saturating_sub(previous.sent_packets),
        lost_packets: now.lost_packets.saturating_sub(previous.lost_packets),
        congestion_events: now
            .congestion_events
            .saturating_sub(previous.congestion_events),
        congestion_window_bytes: now.congestion_window,
    }
}
