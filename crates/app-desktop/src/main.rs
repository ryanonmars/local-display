#[cfg(any(target_os = "macos", target_os = "windows"))]
mod desktop;

#[cfg(target_os = "macos")]
mod preview;

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn main() -> std::process::ExitCode {
    match desktop::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn main() -> std::process::ExitCode {
    eprintln!("Local Display is available for development on macOS and Windows.");
    std::process::ExitCode::FAILURE
}
