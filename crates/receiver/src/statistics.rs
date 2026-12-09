use crate::SessionResult;
use display_protocol::{Control, PathStatistics, encode_control};
use display_transport::{PathMetrics, SendStream};
use std::time::{Duration, Instant};

pub const REPORT_INTERVAL: Duration = Duration::from_secs(5);
pub const CONTROL_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameArrivalSample {
    pub count: u32,
    pub omitted: u32,
    pub p50_us: u32,
    pub p95_us: u32,
    pub p99_us: u32,
    pub max_us: u32,
}

/// Samples the time between complete media reads on the receiver's clock.
/// The same budget handles all supported refresh rates without allocating per frame.
pub(crate) struct FrameArrivals {
    previous: Option<Instant>,
    intervals: Vec<u32>,
    omitted: u32,
}

impl FrameArrivals {
    const MAX_SAMPLES: usize = 1024;

    pub fn new() -> Self {
        Self {
            previous: None,
            intervals: Vec::with_capacity(Self::MAX_SAMPLES),
            omitted: 0,
        }
    }

    pub fn record(&mut self, arrival: Instant) {
        if let Some(previous) = self.previous.replace(arrival) {
            if self.intervals.len() < Self::MAX_SAMPLES {
                self.intervals
                    .push(duration_us(arrival.duration_since(previous)));
            } else {
                self.omitted = self.omitted.saturating_add(1);
            }
        }
    }

    pub fn take_sample(&mut self) -> Option<FrameArrivalSample> {
        self.intervals.sort_unstable();
        let count = self.intervals.len();
        let max_us = *self.intervals.last()?;
        let percentile = |percent: usize| self.intervals[(count * percent).div_ceil(100) - 1];
        let sample = FrameArrivalSample {
            count: count as u32,
            omitted: std::mem::take(&mut self.omitted),
            p50_us: percentile(50),
            p95_us: percentile(95),
            p99_us: percentile(99),
            max_us,
        };
        self.intervals.clear();
        Some(sample)
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_tail_gaps_from_the_receivers_clock() {
        let mut arrivals = FrameArrivals::new();
        let mut clock = Instant::now();
        arrivals.record(clock);
        for milliseconds in (1..=100).rev() {
            clock += Duration::from_millis(milliseconds);
            arrivals.record(clock);
        }
        assert_eq!(
            arrivals.take_sample(),
            Some(FrameArrivalSample {
                count: 100,
                omitted: 0,
                p50_us: 50_000,
                p95_us: 95_000,
                p99_us: 99_000,
                max_us: 100_000,
            })
        );
        assert_eq!(arrivals.take_sample(), None);
    }

    #[test]
    fn samples_are_bounded_and_preserve_the_gap_at_a_report_boundary() {
        let mut arrivals = FrameArrivals::new();
        let now = Instant::now();
        arrivals.record(now);
        assert_eq!(arrivals.take_sample(), None);
        for index in 1..=1024 {
            arrivals.record(now + Duration::from_micros(index * 16_667));
        }
        let last = now + Duration::from_micros(1024 * 16_667 + 1_000_000);
        arrivals.record(last);
        assert_eq!(
            arrivals.take_sample(),
            Some(FrameArrivalSample {
                count: 1024,
                omitted: 1,
                p50_us: 16_667,
                p95_us: 16_667,
                p99_us: 16_667,
                max_us: 16_667,
            })
        );
        arrivals.record(last + Duration::from_millis(29));
        assert_eq!(arrivals.take_sample().unwrap().p99_us, 29_000);
    }
}
