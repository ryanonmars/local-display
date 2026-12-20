use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
};

const LOG_ROTATION_BYTES: u64 = 5 * 1024 * 1024;

pub(crate) fn version() -> &'static str {
    option_env!("LOCAL_DISPLAY_BUILD_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

pub(crate) fn log_directory() -> io::Result<PathBuf> {
    #[cfg(target_os = "macos")]
    let directory = directories::BaseDirs::new().map(|dirs| {
        dirs.home_dir()
            .join("Library/Logs")
            .join(crate::app_profile::application_name())
    });
    #[cfg(windows)]
    let directory = directories::ProjectDirs::from("local", "", "Local Display")
        .map(|dirs| dirs.data_local_dir().join("logs"));
    directory.ok_or(io::ErrorKind::NotFound.into())
}

pub(crate) fn open_log() -> io::Result<(PathBuf, File)> {
    let directory = log_directory()?;
    fs::create_dir_all(&directory)?;
    let path = directory.join("local-display.log");
    rotate_log(&path);
    let file = OpenOptions::new().create(true).append(true).open(&path)?;
    Ok((path, file))
}

fn rotate_log(path: &Path) {
    if fs::metadata(path).is_ok_and(|metadata| metadata.len() >= LOG_ROTATION_BYTES) {
        // Keep logging if the current file is in use by another instance.
        let _ = fs::rename(path, path.with_extension("previous.log"));
    }
}

#[cfg(windows)]
pub(crate) fn extend_path() -> io::Result<PathBuf> {
    Ok(log_directory()?.join("windows-extend.txt"))
}

// The watcher also logs CCD cleanup here, keeping its binary stdout pipe clean.
#[cfg(windows)]
pub(crate) fn extend_log(message: &str) {
    use std::io::Write;
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let Ok(_guard) = LOCK.lock() else { return };
    let Ok(path) = extend_path() else { return };
    rotate_log(&path);
    if let Ok(mut file) = OpenOptions::new().append(true).create(true).open(path) {
        let time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let _ = writeln!(
            file,
            "{}.{:03} {:?} {message}",
            time.as_secs(),
            time.subsec_millis(),
            std::thread::current().id()
        );
    }
}
