#[cfg(any(target_os = "macos", target_os = "ios", target_os = "tvos"))]
mod macos;
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "tvos"))]
pub(super) use macos::{create, load};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use windows::{create, load};

#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "tvos", windows)))]
pub(super) fn load() -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, crate::PairingError> {
    Err(crate::PairingError::Unsupported)
}

#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "tvos", windows)))]
pub(super) fn create(_: &[u8]) -> Result<bool, crate::PairingError> {
    Err(crate::PairingError::Unsupported)
}
