#![cfg_attr(
    all(windows, not(debug_assertions), not(test)),
    windows_subsystem = "windows"
)]

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod app_profile;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod desktop;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod local_diagnostics;

#[cfg(target_os = "macos")]
mod preview;
#[cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]
mod session;
#[cfg(all(windows, not(debug_assertions)))]
mod windows_startup;

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn main() -> std::process::ExitCode {
    #[cfg(target_os = "macos")]
    if let Some(code) = display_platform_macos::display_topology::run_move_helper() {
        std::process::exit(code);
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    #[cfg(windows)]
    display_platform_windows::set_extend_log(local_diagnostics::extend_log);
    // The monitor watcher uses redirected handles. Run before GPUI and the
    // console/log initialization, including in the GUI-subsystem executable.
    #[cfg(all(windows, target_arch = "x86_64"))]
    if let [command] = args.as_slice() {
        use display_platform_windows::virtual_display;
        if command == "--vdd-watch" {
            return if virtual_display::watch().is_ok() {
                std::process::ExitCode::SUCCESS
            } else {
                std::process::ExitCode::FAILURE
            };
        }
        if command == "--prepare-vdd" {
            return match virtual_display::prepare() {
                Ok(()) => std::process::ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("{error}");
                    std::process::ExitCode::FAILURE
                }
            };
        }
    }
    #[cfg(all(windows, not(debug_assertions)))]
    let startup = windows_startup::Startup::init(&args);
    #[cfg(not(all(windows, not(debug_assertions))))]
    if !cfg!(all(target_os = "macos", debug_assertions))
        || args.first().is_none_or(|arg| arg != "--trial-offer")
    {
        desktop::init_tracing(args.is_empty());
    }
    match run(&args) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            #[cfg(all(windows, not(debug_assertions)))]
            startup.report_error(&error.to_string());
            #[cfg(not(all(windows, not(debug_assertions))))]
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
fn run(args: &[std::ffi::OsString]) -> Result<(), Box<dyn std::error::Error>> {
    if let [command, rest @ ..] = args {
        #[cfg(target_os = "macos")]
        if command == "--bench-capture" {
            let [width, height, seconds] = rest else {
                return Err("usage: --bench-capture WIDTH HEIGHT SECONDS".into());
            };
            let parse = |arg: &std::ffi::OsString| -> Result<u32, Box<dyn std::error::Error>> {
                Ok(arg.to_str().ok_or("expected a number")?.parse()?)
            };
            return display_platform_macos::benchmark_capture(
                parse(width)?,
                parse(height)?,
                parse(seconds)?,
            );
        }
        if command == "--pair" {
            return display_pairing::run_cli(rest);
        }
        #[cfg(any(target_os = "macos", all(windows, target_arch = "x86_64")))]
        if let Some(result) = session::command(command, rest) {
            return result.map_err(|error| error as Box<dyn std::error::Error>);
        }
    }
    desktop::run(args)
}
