#![cfg(target_os = "macos")]

pub mod cursor;
pub mod display_topology;
pub mod input;
pub mod permissions;
pub mod receiver_view;
pub mod stream;
pub mod updater;
pub mod virtual_display;

use core_foundation::base::TCFType;
use core_video::pixel_buffer::{CVPixelBuffer, CVPixelBufferRef};
use std::ffi::c_int;
use std::net::IpAddr;
use std::ptr;

unsafe extern "C" {
    fn ld_network_path(bytes: *const u8, length: usize) -> c_int;
    fn ld_prefers_reduced_motion() -> bool;
    fn ld_capture_probe(display_id: u32, width: u32, height: u32, seconds: u32) -> c_int;
    fn display_probe_h264(render: bool, output: *mut CVPixelBufferRef) -> c_int;
}

/// Describe the Mac interface matching the local address of an active session.
pub fn connection_type(address: IpAddr) -> &'static str {
    let address = address.to_canonical();
    if address.is_loopback() {
        return "This Mac";
    }
    let ipv4;
    let ipv6;
    let bytes: &[u8] = match address {
        IpAddr::V4(address) => {
            ipv4 = address.octets();
            &ipv4
        }
        IpAddr::V6(address) => {
            ipv6 = address.octets();
            &ipv6
        }
    };
    // SAFETY: The native call reads the supplied 4 or 16 bytes synchronously.
    match unsafe { ld_network_path(bytes.as_ptr(), bytes.len()) } {
        1 => "Wi-Fi",
        2 => "Wired",
        _ => "Local network",
    }
}

/// Read the system accessibility preference on the desktop thread.
pub fn prefers_reduced_motion() -> bool {
    // SAFETY: The AppKit query takes no foreign pointers.
    unsafe { ld_prefers_reduced_motion() }
}

#[derive(Clone, Copy, Debug)]
pub struct VideoProbeError;

impl std::fmt::Display for VideoProbeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the native hardware video probe failed")
    }
}

impl std::error::Error for VideoProbeError {}

/// Runs the hardware H.264 probe and optionally verifies decoded pixels in Metal.
pub fn verify_video(render: bool) -> Result<(), VideoProbeError> {
    // SAFETY: Null opts out of retaining and returning a frame.
    if unsafe { display_probe_h264(render, ptr::null_mut()) } == 0 {
        Ok(())
    } else {
        Err(VideoProbeError)
    }
}

/// Returns an IOSurface-backed, full-range NV12 frame after a hardware H.264
/// round trip. The frame contains a synthetic grayscale pattern.
pub fn decoded_test_frame() -> Result<CVPixelBuffer, VideoProbeError> {
    let mut frame = ptr::null_mut();
    // SAFETY: The pointer is valid for one ref. On success the native probe
    // returns an owned, retained CVPixelBuffer via this pointer.
    if unsafe { display_probe_h264(false, &mut frame) } != 0 || frame.is_null() {
        return Err(VideoProbeError);
    }
    // SAFETY: Transfer the native +1 reference to the Core Video wrapper.
    Ok(unsafe { CVPixelBuffer::wrap_under_create_rule(frame) })
}

/// Sample a controlled Core Animation workload on a newly leased virtual display.
/// Invoke on the AppKit main thread with existing Screen Recording permission.
pub fn benchmark_capture(
    width: u32,
    height: u32,
    seconds: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    if !(5..=120).contains(&seconds) {
        return Err("capture sample duration must be 5–120 seconds".into());
    }
    if !stream::capture_access_available() {
        return Err("Screen Recording permission is required for the signed app".into());
    }
    let display = virtual_display::VirtualDisplay::create(width, height, 60)?;
    let id = display.id();
    println!(
        "capture display={id} requested={width}x{height}@60 observed_hz={:?}",
        display.refresh_hz()
    );
    // SAFETY: The lease remains live for this synchronous call. Only scalar values cross the boundary.
    let status = unsafe { ld_capture_probe(id, width, height, seconds) };
    display.close()?;
    println!("capture display_removed={id} status={status}");
    if status != 0 {
        return Err(format!("capture benchmark failed (status {status})").into());
    }
    Ok(())
}
