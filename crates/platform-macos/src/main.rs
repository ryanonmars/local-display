use std::process::ExitCode;

#[cfg(target_os = "macos")]
use display_platform_macos::virtual_display::{DisplayObservation, VirtualDisplay};

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn display_probe_capture_access() -> bool;
    fn display_probe_window_on_display(display: u32, hold_seconds: u32) -> std::ffi::c_int;
}

fn main() -> ExitCode {
    #[cfg(target_os = "macos")]
    if let Some(code) = display_platform_macos::display_topology::run_move_helper() {
        std::process::exit(code);
    }
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    match arguments.as_slice() {
        #[cfg(target_os = "macos")]
        [command] if command == "verify-placement" => {
            verify_placement();
            ExitCode::SUCCESS
        }
        [command] if command == "virtual-display" => virtual_display(1280, 720, 60, 0),
        [command, hold, seconds] if command == "virtual-display" && hold == "--hold-seconds" => {
            match seconds.parse::<u32>() {
                Ok(seconds @ 1..=60) => virtual_display(1280, 720, 60, seconds),
                _ => usage(),
            }
        }
        [command, mode, width, height, refresh_hz]
            if command == "virtual-display" && mode == "--mode" =>
        {
            match (width.parse(), height.parse(), refresh_hz.parse()) {
                (Ok(width), Ok(height), Ok(refresh_hz)) => {
                    virtual_display(width, height, refresh_hz, 0)
                }
                _ => usage(),
            }
        }
        [command, display] if command == "window-on-display" => match display.parse::<u32>() {
            Ok(display) => window_on_display(display, 1),
            Err(_) => usage(),
        },
        [command, display, hold, seconds]
            if command == "window-on-display" && hold == "--hold-seconds" =>
        {
            match (display.parse::<u32>(), seconds.parse::<u32>()) {
                (Ok(display), Ok(seconds @ 1..=60)) => window_on_display(display, seconds),
                _ => usage(),
            }
        }
        [command, display] if command == "inspect-display" => match display.parse() {
            Ok(display) => inspect_display(display),
            Err(_) => usage(),
        },
        [command] if command == "capture-access" => capture_access(),
        [command] if command == "h264" => h264(false),
        [command, flag] if command == "h264" && flag == "--render" => h264(true),
        _ => usage(),
    }
}

fn usage() -> ExitCode {
    eprintln!(
        "Usage: macos-probe virtual-display [--mode WIDTH HEIGHT HZ | --hold-seconds 1..60]\n       macos-probe window-on-display ID [--hold-seconds 1..60]\n       macos-probe inspect-display ID\n       macos-probe verify-placement\n       macos-probe h264 [--render] | capture-access"
    );
    ExitCode::from(2)
}

#[cfg(target_os = "macos")]
fn virtual_display(width: u32, height: u32, refresh_hz: u32, hold_seconds: u32) -> ExitCode {
    use std::{
        io::{self, Write},
        thread,
        time::Duration,
    };

    let display = match VirtualDisplay::create(width, height, refresh_hz) {
        Ok(display) => display,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let id = display.id();
    let (x, y) = display.initial_origin();
    let refresh = display.refresh_hz().map_or_else(
        || format!("{refresh_hz} Hz requested"),
        |refresh_hz| format!("{refresh_hz} Hz"),
    );
    println!(
        "Display {id} is online and active at ({x}, {y}), {width}x{height} at {refresh}, mirror=no"
    );
    if io::stdout().flush().is_err() {
        return ExitCode::FAILURE;
    }
    if hold_seconds > 0 {
        thread::sleep(Duration::from_secs(hold_seconds.into()));
    }
    match display.close() {
        Ok(()) => {
            println!("Display {id} disappeared from the online list after release.");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Display {id}: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn virtual_display(_width: u32, _height: u32, _refresh_hz: u32, _hold_seconds: u32) -> ExitCode {
    eprintln!("This probe requires macOS.");
    ExitCode::FAILURE
}

#[cfg(target_os = "macos")]
fn window_on_display(display: u32, hold_seconds: u32) -> ExitCode {
    // SAFETY: The native function takes two values and runs on the process's main thread.
    if unsafe { display_probe_window_on_display(display, hold_seconds) } == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(not(target_os = "macos"))]
fn window_on_display(_display: u32, _hold_seconds: u32) -> ExitCode {
    eprintln!("This probe requires macOS.");
    ExitCode::FAILURE
}

#[cfg(target_os = "macos")]
fn inspect_display(display: u32) -> ExitCode {
    match DisplayObservation::read(display) {
        Ok(info) => {
            let (x, y) = info.origin();
            let Some(refresh_hz) = info.refresh_hz() else {
                eprintln!("Display {display} mode could not be read in this process.");
                return ExitCode::FAILURE;
            };
            println!(
                "Display {display} is online and active at ({x}, {y}), {}x{} at {refresh_hz} Hz, mirror=no",
                info.width, info.height
            );
            if let Some(screen) = display_platform_macos::display_topology::snapshot()
                .and_then(|screens| screens.into_iter().find(|screen| screen.id == display))
            {
                println!("Desktop bounds {}x{} pt", screen.width, screen.height);
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Display {display}: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn inspect_display(_display: u32) -> ExitCode {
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

#[cfg(target_os = "macos")]
fn verify_placement() {
    use display_platform_macos::display_topology::{
        MoveError, generation, move_extension, snapshot,
    };
    let baseline = snapshot().expect("physical topology");
    assert_eq!(baseline.len(), 1, "requires one physical display");
    let main = &baseline[0];
    let right = main.width as i32;
    let bottom = main.height as i32;
    let generation_before = generation();
    let display = VirtualDisplay::create(1280, 720, 60).expect("create display");
    let id = display.id();
    let mut live = snapshot().expect("layout with extension");
    assert_ne!(generation(), generation_before);
    assert_eq!(live.len(), 2);
    assert_eq!(live[0], *main);
    assert!(live[1].lease_id.is_some());
    // The earlier physical snapshot warms the creator's Quartz mode cache.
    // The app must still verify a newly added display's backing and rate.
    assert_eq!((live[1].pixel_width, live[1].pixel_height), (1280, 720));
    assert_eq!(live[1].refresh_millihertz, Some(60_000));
    let observed = DisplayObservation::read(id).expect("read extension mode");
    assert_eq!((observed.width, observed.height), (1280, 720));
    assert_eq!(observed.refresh_hz(), Some(60.0));
    assert_eq!(
        move_extension(&live, main.id, 10, 10),
        Err(MoveError::NotOwned)
    );
    assert_eq!(
        move_extension(&live, id, 0, 0),
        Err(MoveError::InvalidLayout)
    );
    for (x, y) in [(-1280, -60), (150, -720), (right, 96), (-120, bottom)] {
        let before = live;
        live = move_extension(&before, id, x, y).expect("move leased display");
        assert_eq!(live[0], *main);
        assert_eq!((live[1].x, live[1].y), (x as f32, y as f32));
        let inspect = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["inspect-display", &id.to_string()])
            .output()
            .unwrap();
        let report = String::from_utf8_lossy(&inspect.stdout);
        assert!(
            inspect.status.success() && report.contains(&format!("({x}, {y})")),
            "{report}"
        );
        if live != before {
            assert_eq!(move_extension(&before, id, x, y), Err(MoveError::Changed));
        }
    }
    display.close().expect("release after origin changes");
    assert_eq!(
        move_extension(&live, id, right, 0),
        Err(MoveError::NotOwned)
    );
    assert_eq!(snapshot().unwrap(), baseline);

    // Reuse the same stable identity in this process. Stale moves remain
    // invalid even when Quartz assigns a previously seen numeric display ID.
    let next = VirtualDisplay::create(1280, 720, 60).expect("recreate display");
    let mut current = snapshot().expect("layout on reconnect");
    assert_eq!(current.len(), 2);
    assert_eq!(current[1].stable_id, live[1].stable_id);
    assert_ne!(current[1].lease_id, live[1].lease_id);
    let lease = current[1].lease_id;
    current[1].lease_id = live[1].lease_id;
    assert_eq!(
        move_extension(&current, next.id(), right, 55),
        Err(MoveError::NotOwned)
    );
    current[1].lease_id = lease;
    move_extension(&current, next.id(), right, 55).expect("move after reconnect");
    next.close().expect("release second lease");
    assert_eq!(snapshot().unwrap(), baseline);
}
