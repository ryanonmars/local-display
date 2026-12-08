#![cfg(target_os = "macos")]

pub mod display_topology;
pub mod permissions;
pub mod receiver_view;
pub mod stream;
pub mod virtual_display;

use core_foundation::base::TCFType;
use core_video::pixel_buffer::{CVPixelBuffer, CVPixelBufferRef};
use std::ffi::c_int;
use std::ptr;

unsafe extern "C" {
    fn ld_prefers_reduced_motion() -> bool;
    fn display_probe_h264(render: bool, output: *mut CVPixelBufferRef) -> c_int;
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
