//! Timed macOS topology control. No sockets, captured content or saved placements.
//! Capture is opt-in and targets only this process's new temporary extension.
#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use display_platform_macos::{
        display_topology::{move_extension, run_move_helper, snapshot},
        stream::{capture_access_available, monotonic_ns},
        virtual_display::VirtualDisplay,
    };
    use std::{io::Write, time::Duration};
    if let Some(code) = run_move_helper() {
        std::process::exit(code);
    }
    let args: Vec<_> = std::env::args().skip(1).collect();
    let capture = match args.as_slice() {
        [s] if s == "empty" => false,
        [s] if s == "capture" => true,
        _ => return Err("choose empty or capture".into()),
    };
    if capture
        && (!capture_access_available()
            || std::env::vars_os()
                .any(|(name, _)| name.to_string_lossy().starts_with("LOCAL_DISPLAY_CAPTURE_")))
    {
        return Err("requires existing capture permission and no capture overrides".into());
    }
    let mark = |phase: &str| {
        println!("phase={phase} host_ns={}", monotonic_ns());
        std::io::stdout().flush().expect("phase log");
    };
    let wait = |s| std::thread::sleep(Duration::from_secs(s));
    let before = snapshot().ok_or("no topology")?;
    if before.len() != 1 || !before[0].main {
        return Err("requires one primary display".into());
    }
    mark("create");
    let display = VirtualDisplay::create(2732, 2048, 60)?;
    let id = display.id();
    mark("empty");
    wait(76);
    if capture {
        unsafe extern "C" {
            fn ld_capture_probe(id: u32, width: u32, height: u32, seconds: u32) -> i32;
        }
        for _ in 0..2 {
            mark("capture");
            // SAFETY: Main thread, held lease, fixed mode and duration. No other display.
            if unsafe { ld_capture_probe(id, 2732, 2048, 12) } != 0 {
                return Err("capture probe failed".into());
            }
            mark("stopped");
            wait(12);
        }
    } else {
        let live = snapshot().ok_or("no topology")?;
        if live.len() != 2 || live[0] != before[0] || live[1].id != id {
            return Err("topology changed".into());
        }
        mark("offset");
        let moved = move_extension(&live, id, before[0].width as i32, 93)?;
        wait(76);
        mark("restore");
        move_extension(&moved, id, live[1].x as i32, live[1].y as i32)?;
        wait(76);
    }
    mark("close");
    display.close()?;
    if snapshot().ok_or("no topology")? != before {
        return Err("topology did not return to baseline".into());
    }
    mark("removed");
    Ok(())
}
