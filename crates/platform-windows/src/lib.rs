#[cfg(any(test, all(windows, target_arch = "x86_64")))]
mod bench_fixture;

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
mod h264;

#[cfg(all(windows, target_arch = "x86_64"))]
pub mod receiver;

#[cfg(all(windows, target_arch = "x86_64"))]
pub mod host;

#[cfg(all(windows, target_arch = "x86_64"))]
pub mod topology;

#[cfg(all(windows, target_arch = "x86_64"))]
pub mod virtual_display;

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
pub mod input;

#[cfg(any(test, all(windows, target_arch = "x86_64")))]
mod pool_protocol;

#[cfg(all(windows, target_arch = "x86_64"))]
static EXTEND_LOG: std::sync::OnceLock<fn(&str)> = std::sync::OnceLock::new();

#[cfg(all(windows, target_arch = "x86_64"))]
pub fn set_extend_log(sink: fn(&str)) {
    let _ = EXTEND_LOG.set(sink);
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn extend_log(message: String) {
    if let Some(sink) = EXTEND_LOG.get() {
        sink(&message);
    }
}
