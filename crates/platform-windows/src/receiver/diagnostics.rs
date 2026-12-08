use std::{
    mem::size_of,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::FILETIME,
    System::{
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::{GetCurrentProcess, GetProcessTimes},
    },
};

const MAX_SAMPLES: usize = 1024;

#[derive(Debug)]
pub struct TimingSummary {
    pub median_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
}

#[derive(Default)]
pub(super) struct Timing {
    samples: Vec<Duration>,
    maximum: Duration,
}

impl Timing {
    pub fn note(&mut self, elapsed: Duration) {
        self.maximum = self.maximum.max(elapsed);
        if self.samples.len() < MAX_SAMPLES {
            self.samples.push(elapsed);
        }
    }

    pub fn finish(&mut self) -> Option<TimingSummary> {
        let count = self.samples.len();
        if count == 0 {
            return None;
        }
        self.samples.sort_unstable();
        let percentile = |percent: usize| -> f64 {
            let index = (count * percent).div_ceil(100) - 1;
            self.samples[index].as_secs_f64() * 1e3
        };
        let result = TimingSummary {
            median_ms: percentile(50),
            p95_ms: percentile(95),
            max_ms: self.maximum.as_secs_f64() * 1e3,
        };
        self.samples.clear();
        self.maximum = Duration::ZERO;
        Some(result)
    }
}

#[derive(Default)]
pub(super) struct DecodeTiming {
    pub prepared: Timing,
    pub pending: Timing,
    pub input_call: Timing,
    pub decoder: Timing,
    pub output_call: Timing,
    pub submitted: u64,
    pub pending_high_water: u32,
    pub inflight_high_water: u32,
    pub queue_high_water: u32,
    pub unmatched: u64,
}

pub struct DecoderReport {
    pub preparation: Option<TimingSummary>,
    pub pending_wait: Option<TimingSummary>,
    pub process_input: Option<TimingSummary>,
    pub decoder_wait: Option<TimingSummary>,
    pub process_output: Option<TimingSummary>,
    pub submitted: u64,
    pub pending_high_water: u32,
    pub inflight_high_water: u32,
    pub queue_high_water: u32,
    pub unmatched: u64,
}

impl DecodeTiming {
    pub fn finish(&mut self) -> DecoderReport {
        DecoderReport {
            preparation: self.prepared.finish(),
            pending_wait: self.pending.finish(),
            process_input: self.input_call.finish(),
            decoder_wait: self.decoder.finish(),
            process_output: self.output_call.finish(),
            submitted: std::mem::take(&mut self.submitted),
            pending_high_water: std::mem::take(&mut self.pending_high_water),
            inflight_high_water: std::mem::take(&mut self.inflight_high_water),
            queue_high_water: std::mem::take(&mut self.queue_high_water),
            unmatched: std::mem::take(&mut self.unmatched),
        }
    }
}

pub struct PresentationReport {
    pub gpu_blt_call: Option<TimingSummary>,
    pub present_call: Option<TimingSummary>,
    pub decode_to_present_submit: Option<TimingSummary>,
    pub busy: u64,
    pub occluded: u64,
    /// DXGI display updates observed by sampling; some intermediate updates may be missed.
    pub observed_updates: Option<u64>,
    pub presentation_id_gaps: u64,
}

pub struct ProcessReport {
    pub cpu_one_core_millipercent: Option<u32>,
    pub resident_bytes: Option<u64>,
}

pub(super) struct ProcessUsage {
    previous_cpu: Option<(Instant, u64)>,
}

impl ProcessUsage {
    pub fn new() -> Self {
        Self {
            previous_cpu: Self::cpu_ticks(),
        }
    }

    fn cpu_ticks() -> Option<(Instant, u64)> {
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // SAFETY: The current-process handle is borrowed. Each output points to a FILETIME.
        unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        }
        .ok()?;
        let ticks =
            |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
        Some((Instant::now(), ticks(kernel).checked_add(ticks(user))?))
    }

    pub fn sample(&mut self) -> ProcessReport {
        let current_cpu = Self::cpu_ticks();
        let previous_cpu = std::mem::replace(&mut self.previous_cpu, current_cpu);
        let cpu_one_core_millipercent =
            current_cpu
                .zip(previous_cpu)
                .and_then(|((now, total), (then, previous))| {
                    let ticks = u128::from(total.checked_sub(previous)?);
                    let elapsed_ns = now.checked_duration_since(then)?.as_nanos();
                    // FILETIME CPU ticks are 100 ns. One fully used logical core is 100_000.
                    let scaled = (ticks * 100 * 100_000).checked_div(elapsed_ns)?;
                    u32::try_from(scaled).ok()
                });
        let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let mut memory = PROCESS_MEMORY_COUNTERS {
            cb: size,
            ..Default::default()
        };
        // SAFETY: The buffer's size matches the structure. The pseudohandle needs no close.
        let valid = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut memory, size) };
        ProcessReport {
            cpu_one_core_millipercent,
            resident_bytes: valid.as_bool().then_some(memory.WorkingSetSize as u64),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timing_reports_percentiles_and_clears_the_interval() {
        let mut timing = Timing::default();
        assert!(timing.finish().is_none());
        for millis in (1..=20).rev() {
            timing.note(Duration::from_millis(millis));
        }
        let report = timing.finish().unwrap();
        assert_eq!(report.median_ms, 10.0);
        assert_eq!(report.p95_ms, 19.0);
        assert_eq!(report.max_ms, 20.0);
        assert!(timing.finish().is_none());
    }
}
