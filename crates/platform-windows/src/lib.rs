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
