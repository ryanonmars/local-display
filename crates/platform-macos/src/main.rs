use std::process::ExitCode;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn display_probe_capture_access() -> bool;
    fn display_probe_virtual_display(hold_seconds: std::ffi::c_uint) -> std::ffi::c_int;
}

fn main() -> ExitCode {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    match arguments.as_slice() {
        [command] if command == "virtual-display" => virtual_display(0),
        [command, hold, seconds] if command == "virtual-display" && hold == "--hold-seconds" => {
            match seconds.parse::<u32>() {
                Ok(seconds @ 1..=60) => virtual_display(seconds),
                _ => usage(),
            }
        }
        [command] if command == "capture-access" => capture_access(),
        [command] if command == "h264" => h264(false),
        [command, flag] if command == "h264" && flag == "--render" => h264(true),
        _ => usage(),
    }
}

fn usage() -> ExitCode {
    eprintln!(
        "Usage: macos-probe virtual-display [--hold-seconds 1..60] | h264 [--render] | capture-access"
    );
    ExitCode::from(2)
}

#[cfg(target_os = "macos")]
fn virtual_display(hold_seconds: u32) -> ExitCode {
    // SAFETY: The probe takes no pointers and is called once on the main thread.
    if unsafe { display_probe_virtual_display(hold_seconds) } == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(not(target_os = "macos"))]
fn virtual_display(_hold_seconds: u32) -> ExitCode {
    eprintln!("This probe requires macOS.");
    ExitCode::FAILURE
}

#[cfg(target_os = "macos")]
fn h264(render: bool) -> ExitCode {
    if display_platform_macos::verify_video(render).is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(not(target_os = "macos"))]
fn h264(_render: bool) -> ExitCode {
    eprintln!("This probe requires macOS.");
    ExitCode::FAILURE
}

#[cfg(target_os = "macos")]
fn capture_access() -> ExitCode {
    // SAFETY: The native function performs a public permission preflight and takes no pointers.
    if unsafe { display_probe_capture_access() } {
        println!("Screen recording access is granted for this process.");
        ExitCode::SUCCESS
    } else {
        eprintln!("Screen recording access is unavailable for this process.");
        ExitCode::FAILURE
    }
}

#[cfg(not(target_os = "macos"))]
fn capture_access() -> ExitCode {
    eprintln!("This probe requires macOS.");
    ExitCode::FAILURE
}
