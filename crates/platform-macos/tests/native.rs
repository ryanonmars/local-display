#![cfg(target_os = "macos")]

use core_video::pixel_buffer::kCVPixelFormatType_420YpCbCr8BiPlanarFullRange;
use display_platform_macos::virtual_display::{VirtualDisplay, VirtualDisplayError};
use std::io::{BufRead, BufReader};
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGGetOnlineDisplayList(limit: u32, displays: *mut u32, count: *mut u32) -> i32;
}

fn online_displays() -> Vec<u32> {
    let mut ids = [0; 64];
    let mut count = 0;
    // SAFETY: ids holds 64 writable display IDs and count holds one u32.
    let result = unsafe { CGGetOnlineDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    assert_eq!(result, 0);
    assert!((count as usize) < ids.len());
    let mut online = ids[..count as usize].to_vec();
    online.sort_unstable();
    online
}

struct ProbeChild(Child);

impl Drop for ProbeChild {
    fn drop(&mut self) {
        // Ensure a test assertion can never leave the probe display alive.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "requires an active macOS desktop and runs a temporary display"]
fn fresh_processes_can_extend_and_release_the_same_mode() {
    let baseline = online_displays();
    for attempt in 1..=3 {
        let output = Command::new(env!("CARGO_BIN_EXE_macos-probe"))
            .arg("virtual-display")
            .output()
            .expect("launch virtual-display probe");
        assert!(
            output.status.success(),
            "fresh process {attempt} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let message = String::from_utf8(output.stdout).expect("UTF-8 probe output");
        assert!(message.contains("1280x720 at 60 Hz, mirror=no"));
        assert!(message.contains("disappeared from the online list"));
        assert_eq!(online_displays(), baseline);
    }
}

#[test]
fn rejects_unknown_virtual_display_mode_before_accessing_window_server() {
    assert!(matches!(
        VirtualDisplay::create(3840, 2160, 75),
        Err(VirtualDisplayError::UnsupportedMode)
    ));
}

#[test]
fn position_helper_rejects_a_standalone_launch() {
    for helper in [
        "--local-display-position-helper",
        "--local-display-mode-helper",
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_macos-probe"))
            .arg(helper)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
    }
}

#[test]
#[ignore = "requires one active Mac display, temporarily moves a leased extension"]
fn moves_only_the_live_extension_and_releases_it() {
    let baseline = online_displays();
    let status = Command::new(env!("CARGO_BIN_EXE_macos-probe"))
        .arg("verify-placement")
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(online_displays(), baseline);
}

#[test]
#[ignore = "requires one active Mac display and creates two temporary extensions"]
fn moves_and_removes_two_equal_mode_extensions_independently() {
    let baseline = online_displays();
    let status = Command::new(env!("CARGO_BIN_EXE_macos-probe"))
        .arg("verify-multiple-displays")
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(online_displays(), baseline);
}

#[test]
#[ignore = "requires an active macOS desktop and creates temporary displays"]
fn supported_resolutions_and_refresh_rates_can_be_recreated() {
    let baseline = online_displays();
    for _ in 0..2 {
        for (width, height) in [(1280, 720), (1920, 1080), (2560, 1440), (3840, 2160)] {
            for refresh_hz in [30, 60] {
                let display = VirtualDisplay::create(width, height, refresh_hz)
                    .unwrap_or_else(|error| panic!("{width}x{height} at {refresh_hz} Hz: {error}"));
                let id = display.id();
                assert!(!baseline.contains(&id));
                assert!(online_displays().contains(&id));
                let observed = Command::new(env!("CARGO_BIN_EXE_macos-probe"))
                    .args(["inspect-display", &id.to_string()])
                    .output()
                    .expect("launch independent display observer");
                assert!(
                    observed.status.success(),
                    "observe {width}x{height} at {refresh_hz} Hz: {}",
                    String::from_utf8_lossy(&observed.stderr)
                );
                let report = String::from_utf8_lossy(&observed.stdout);
                assert!(
                    report.contains(&format!("{width}x{height} at {refresh_hz} Hz, mirror=no"))
                );
                if display.refresh_hz().is_none() {
                    println!(
                        "Creator mode cache did not expose refresh; independent process: {report}"
                    );
                }
                display.close().expect("remove the display");
                assert!(!online_displays().contains(&id));
            }
        }
    }
    assert_eq!(online_displays(), baseline);
}

#[test]
#[ignore = "requires an active macOS desktop and temporarily shows a test window"]
fn ordinary_application_window_can_move_to_virtual_display() {
    let display = VirtualDisplay::create(1280, 720, 60).expect("create display for test window");
    let output = Command::new(env!("CARGO_BIN_EXE_macos-probe"))
        .arg("window-on-display")
        .arg(display.id().to_string())
        .output()
        .expect("launch independent AppKit application");
    assert!(
        output.status.success(),
        "window test failed: {}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains(&format!("to display {}", display.id()))
    );
    display.close().expect("remove the display");
}

#[test]
#[ignore = "requires an active macOS desktop and runs a temporary display"]
fn window_server_removes_display_after_owner_sigkill() {
    let baseline = online_displays();
    let mut child = ProbeChild(
        Command::new(env!("CARGO_BIN_EXE_macos-probe"))
            .args(["virtual-display", "--hold-seconds", "15"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("launch virtual-display probe"),
    );

    let mut line = String::new();
    let mut reader = BufReader::new(child.0.stdout.take().expect("child stdout"));
    reader.read_line(&mut line).expect("read child display ID");
    let display: u32 = line
        .strip_prefix("Display ")
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|id| id.parse().ok())
        .unwrap_or_else(|| panic!("missing a display ID in {line:?}"));

    assert!(!baseline.contains(&display));
    assert!(online_displays().contains(&display));
    child.0.kill().expect("SIGKILL the probe child");
    assert_eq!(
        child.0.wait().expect("wait for probe child").signal(),
        Some(9)
    );

    let deadline = Instant::now() + Duration::from_secs(2);
    while online_displays().contains(&display) {
        assert!(
            Instant::now() < deadline,
            "virtual display survived SIGKILL"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[ignore = "requires macOS hardware VideoToolbox acceleration and Metal"]
fn hardware_video_round_trip_and_metal_render() {
    display_platform_macos::verify_video(true).expect("hardware codec and Metal probe");
}

#[test]
#[ignore = "requires macOS hardware VideoToolbox acceleration"]
fn decoded_frame_survives_native_session_teardown() {
    let frame = display_platform_macos::decoded_test_frame().expect("owned decoded frame");
    assert_eq!(
        frame.get_pixel_format(),
        kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
    );
    assert_eq!(frame.get_width(), 1280);
    assert_eq!(frame.get_height(), 720);
    assert_eq!(frame.get_plane_count(), 2);
}

#[test]
fn rejects_unqualified_workspace_before_creating_a_lease() {
    for (w, h, scale) in [
        (2560, 1440, 0),
        (1920, 1080, 3),
        (1280, 720, 2),
        (3840, 2160, 1),
    ] {
        assert!(matches!(
            VirtualDisplay::create_scaled(w, h, 60, scale),
            Err(VirtualDisplayError::UnsupportedMode)
        ));
    }
}

#[test]
#[ignore = "requires a macOS desktop and creates a temporary monitor per mode"]
fn explicit_workspace_scale_preserves_backing_and_releases_the_display() {
    use display_protocol::{REFRESH_RATES, STANDARD_RESOLUTIONS, TABLET_EXTENSIONS};
    let baseline = online_displays();
    for (w, h) in STANDARD_RESOLUTIONS.into_iter().chain(TABLET_EXTENSIONS) {
        let (w, h) = (u32::from(w), u32::from(h));
        for rate in REFRESH_RATES {
            let hz = rate / 1000;
            for scale in [1, 2] {
                if (h == 720 && scale == 2) || (h == 2160 && scale == 1) {
                    continue;
                }
                let display = VirtualDisplay::create_scaled(w, h, hz, scale)
                    .unwrap_or_else(|error| panic!("{w}x{h} at {hz} Hz {scale}x: {error}"));
                let observed = Command::new(env!("CARGO_BIN_EXE_macos-probe"))
                    .args(["inspect-display", &display.id().to_string()])
                    .output()
                    .expect("launch independent observer");
                let report = String::from_utf8_lossy(&observed.stdout);
                assert!(observed.status.success());
                assert!(
                    report.contains(&format!("{w}x{h} at {hz} Hz, mirror=no")),
                    "{report}"
                );
                assert!(
                    report.contains(&format!("Desktop bounds {}x{} pt", w / scale, h / scale)),
                    "{report}"
                );
                display.close().expect("remove the display");
                assert_eq!(online_displays(), baseline);
            }
        }
    }
}
