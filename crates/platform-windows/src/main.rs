#![cfg_attr(not(all(windows, target_arch = "x86_64")), forbid(unsafe_code))]

use std::process::ExitCode;

#[cfg(all(windows, target_arch = "x86_64"))]
mod probe;

#[cfg(all(windows, target_arch = "x86_64"))]
fn main() -> ExitCode {
    match probe::run() {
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
