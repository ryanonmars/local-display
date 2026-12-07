#[cfg(any(target_os = "macos", target_os = "windows"))]
mod desktop;

#[cfg(target_os = "macos")]
mod preview;
#[cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]
mod session;

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn main() -> std::process::ExitCode {
    desktop::init_tracing();
    match run() {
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

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let [command, rest @ ..] = args.as_slice() {
        if command == "--pair" {
            return display_pairing::run_cli(rest);
        }
        #[cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]
        if let Some(result) = session::command(command, rest) {
            return result.map_err(|error| error as Box<dyn std::error::Error>);
        }
    }
    desktop::run()
}
