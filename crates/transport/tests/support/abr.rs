//! Trial-only two-rate controller. No codec, OS, network type or device assumptions.
//! Feed one sample per successful ordered decoder receipt. Reset on a new session.
const WINDOW_US: u64 = 2_000_000;

#[derive(Clone, Copy)]
pub struct Sample {
    /// Monotonic on the sender, relative to session start.
    pub elapsed_us: u64,
    /// Sender-local write start to decoder receipt (includes return path).
    pub service_us: u64,
    pub bytes: usize,
    pub encode_us: u64,
    pub sync: bool,
    /// Most recent receiver-reported decode duration. None when absent or stale.
    pub decode_us: Option<u64>,
}

#[derive(Default)]
struct Window {
    start: u64,
    count: u64,
    busy: u64,
    tail: u64,
    spare: u64,
    path_us: u64,
    bytes: u64,
    ambiguous: bool,
}

#[derive(Clone, Copy)]
struct Observation {
    // Frame completions as a percentage of requested cadence.
    cadence: u64,
    mean_path: u64,
    bytes_per_frame: u64,
}

#[derive(Clone, Copy)]
enum Mode {
    Full,
    Probe(Observation),
    Reduced,
}

pub struct Controller {
    period: u64,
    full: u64,
    mode: Mode,
    window: Window,
    previous: u64,
    streak: u8,
    retry_after: u64,
}

impl Controller {
    pub fn new(period_us: u64, configured_bps: u64) -> Self {
        assert!(period_us > 0 && configured_bps > 0);
        Self {
            period: period_us,
            full: configured_bps,
            mode: Mode::Full,
            window: Window::default(),
            previous: 0,
            streak: 0,
            retry_after: 0,
        }
    }

    /// Return a replacement target only on a transition. Trials must honor it
    /// or stop. No retries of failed properties and no forced refresh request.
    pub fn observe(&mut self, s: Sample) -> Option<u64> {
        let w = &mut self.window;
        let gap = s
            .elapsed_us
            .checked_sub(self.previous)
            .expect("unordered receipt");
        self.previous = s.elapsed_us;
        let p = self.period;
        let decode = s.decode_us.unwrap_or(u64::MAX);
        // A long silence, missing feedback, a keyframe, or slow local stages
        // invalidate this window. A rare large tail is not proof of bandwidth pressure.
        w.ambiguous |= gap > 4 * p
            || s.sync
            || decode > p * 3 / 4
            || s.encode_us > 2 * p
            || s.service_us > 8 * p;
        let path = s.service_us.saturating_sub(decode);
        w.busy += u64::from(path >= p * 3 / 2);
        w.spare += u64::from(path <= p);
        w.count += 1;
        w.path_us += path;
        w.bytes += s.bytes as u64;
        let elapsed = s.elapsed_us - w.start;
        w.tail += u64::from(elapsed > WINDOW_US * 3 / 4);
        if elapsed < WINDOW_US {
            return None;
        }
        let w = std::mem::replace(
            w,
            Window {
                start: s.elapsed_us,
                ..Window::default()
            },
        );
        let now = Observation {
            cadence: 100 * w.count * p / elapsed,
            mean_path: w.path_us / w.count,
            bytes_per_frame: w.bytes / w.count,
        };
        let valid = !w.ambiguous && (60..=110).contains(&now.cadence);
        match self.mode {
            Mode::Full => {
                // A persistent high path floor AND missed source slots AND
                // substantial bytes per picture. Ignore idle and cheap workloads.
                let pressure = valid
                    && s.elapsed_us >= self.retry_after
                    && now.cadence < 94
                    // Ignore a bottleneck that cleared late in this bin.
                    && 100 * w.tail * p < 97 * (elapsed - WINDOW_US * 3 / 4)
                    && w.busy * 4 >= w.count * 3
                    && now.bytes_per_frame * 8_000_000 >= self.full * p * 4 / 5;
                self.streak = if pressure { self.streak + 1 } else { 0 };
                if self.streak < 3 {
                    return None;
                }
                self.streak = 0;
                self.mode = Mode::Probe(now);
                return Some(self.full * 3 / 4);
            }
            Mode::Probe(before) => {
                // If lowering the offered bytes didn't improve both throughput
                // and path time, restore quality and stop probing for a minute.
                if valid
                    && now.cadence >= before.cadence + 4
                    && now.mean_path * 10 <= before.mean_path * 9
                    && now.bytes_per_frame * 10 <= before.bytes_per_frame * 9
                {
                    self.mode = Mode::Reduced;
                    return None;
                }
                self.retry_after = s.elapsed_us + 60_000_000;
            }
            Mode::Reduced => {
                // Demand a sustained margin before testing full quality again.
                let spare = valid && now.cadence >= 97 && w.spare * 4 >= w.count * 3;
                self.streak = if spare { self.streak + 1 } else { 0 };
                if self.streak < 4 && !w.ambiguous {
                    return None;
                }
                self.retry_after = s.elapsed_us + 10_000_000;
            }
        }
        self.mode = Mode::Full;
        self.streak = 0;
        Some(self.full)
    }
}
