use display_core::config::{Config, ConfigError};
use display_pairing::DesktopProfile;
use std::path::PathBuf;

pub(crate) fn application_name() -> &'static str {
    DesktopProfile::current().application_name()
}

pub(crate) fn edition_label() -> Option<&'static str> {
    match DesktopProfile::current() {
        DesktopProfile::Normal => None,
        #[cfg(target_os = "macos")]
        DesktopProfile::Development => Some("Development"),
        #[cfg(target_os = "macos")]
        DesktopProfile::UpdateTest => Some("Update test"),
    }
}

pub(crate) fn settings_path() -> Result<PathBuf, ConfigError> {
    Config::path_for(application_name())
}

#[cfg(target_os = "macos")]
pub(crate) fn lock_instance() -> std::io::Result<std::fs::File> {
    lock(
        "instance.lock",
        application_name(),
        "This copy of Local Display is already running.",
    )
}

/// Retain the shared streaming port while a host is negotiating or streaming.
/// Existing receivers connect to this fixed port after accepting an invitation.
#[cfg(target_os = "macos")]
pub(crate) fn lock_host() -> std::io::Result<std::fs::File> {
    lock(
        "host.lock",
        "Local Display",
        "Another Local Display session is already hosting on this Mac.",
    )
}

#[cfg(target_os = "macos")]
fn lock(file: &str, directory: &str, busy: &str) -> std::io::Result<std::fs::File> {
    use std::{fs, io, os::unix::fs::OpenOptionsExt};

    let dirs = directories::BaseDirs::new().ok_or(io::ErrorKind::NotFound)?;
    let directory = dirs.cache_dir().join(directory);
    fs::create_dir_all(&directory)?;
    let path = directory.join(file);
    // Keep the same inode between runs. The OS releases the lock on exit.
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    file.try_lock().map_err(|error| match error {
        fs::TryLockError::WouldBlock => io::Error::new(io::ErrorKind::WouldBlock, busy),
        fs::TryLockError::Error(error) => error,
    })?;
    Ok(file)
}
