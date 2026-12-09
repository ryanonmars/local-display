#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
pub(super) mod windows;

#[cfg(target_os = "macos")]
pub use macos::*;
