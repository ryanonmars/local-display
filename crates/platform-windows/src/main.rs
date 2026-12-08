#![cfg_attr(not(all(windows, target_arch = "x86_64")), forbid(unsafe_code))]

use std::process::ExitCode;

#[cfg(all(windows, target_arch = "x86_64"))]
mod probe;

#[cfg(all(windows, target_arch = "x86_64"))]
fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let result = match args.as_slice() {
        [] => probe::run(),
        [command, rest @ ..] if command == "--bench" => {
            display_platform_windows::receiver::benchmark::run(rest)
        }
        _ => Err("usage: windows-probe [--bench decode|render|combined WIDTH HEIGHT FPS SECONDS [FIXTURE.h264] [--basic] [--poll-1ms] [--codec-low-latency] [--startup-gap]]".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
fn main() -> ExitCode {
    eprintln!("This probe requires Windows x64.");
    ExitCode::FAILURE
}
