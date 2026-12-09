#[derive(Default)]
pub(super) struct ProcessUsage(Option<u64>);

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
