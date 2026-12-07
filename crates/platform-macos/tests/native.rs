#![cfg(target_os = "macos")]

use core_video::pixel_buffer::kCVPixelFormatType_420YpCbCr8BiPlanarFullRange;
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
    ids[..count as usize].to_vec()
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
fn virtual_display_is_extended_and_is_removed_on_release() {
    let output = Command::new(env!("CARGO_BIN_EXE_macos-probe"))
        .arg("virtual-display")
        .output()
        .expect("launch virtual-display probe");
    assert!(
        output.status.success(),
        "probe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let message = String::from_utf8(output.stdout).expect("UTF-8 probe output");
    assert!(message.contains("1280x720 at 60 Hz, mirror=no"));
    assert!(message.contains("disappeared from the online list"));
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
