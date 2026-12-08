use super::SessionResult;
use display_protocol::{Control, PathStatistics, encode_control};
use display_transport::{PathMetrics, SendStream};
use std::time::Duration;

pub(super) const REPORT_INTERVAL: Duration = Duration::from_secs(5);
pub(super) const CONTROL_TIMEOUT: Duration = Duration::from_secs(3);

/// Quinn's partial write is cancellation-safe. Remember its cursor so that a
/// stop racing a report can finish the report before appending its final frame.
#[derive(Default)]
pub(super) struct ControlOutput {
    bytes: Vec<u8>,
    written: usize,
}

impl ControlOutput {
    pub(super) async fn send(
        &mut self,
        stream: &mut SendStream,
        message: &Control,
    ) -> SessionResult {
        debug_assert!(self.bytes.is_empty());
        self.bytes = encode_control(message)?;
        self.flush(stream).await
    }

    pub(super) async fn flush(&mut self, stream: &mut SendStream) -> SessionResult {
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

pub(super) fn milli_rate(count: u64, elapsed: f64) -> u32 {
    (count as f64 * 1e3 / elapsed).round() as u32
}

pub(super) fn average_us(nanos: u64, count: u64) -> Option<u32> {
    nanos
        .checked_div(count)
        .map(|mean| (mean / 1000).min(u64::from(u32::MAX)) as u32)
}

pub(super) fn duration_us(duration: Duration) -> u32 {
    duration.as_micros().min(u128::from(u32::MAX)) as u32
}

pub(super) fn path_sample(now: PathMetrics, previous: PathMetrics) -> PathStatistics {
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

#[cfg(target_os = "macos")]
#[derive(Default)]
pub(super) struct ProcessUsage(Option<u64>);

#[cfg(target_os = "macos")]
impl ProcessUsage {
    pub(super) fn begin() -> Self {
        Self(display_platform_macos::stream::process_usage().0)
    }

    pub(super) fn sample(&mut self, elapsed: f64) -> (Option<u32>, Option<u64>) {
        let (cpu_ns, resident_bytes) = display_platform_macos::stream::process_usage();
        let last = std::mem::replace(&mut self.0, cpu_ns);
        let utilization = cpu_ns
            .zip(last)
            .and_then(|(now, last)| now.checked_sub(last))
            .map(|ns| (ns as f64 / 1e9 / elapsed * 100_000.).round() as u32);
        (utilization, resident_bytes)
    }
}
