use core_foundation::{base::TCFType, data::CFData};
use core_video::pixel_buffer::{CVPixelBuffer, CVPixelBufferRef};
use std::{
    ffi::{c_int, c_void},
    fmt,
    ptr::{self, NonNull},
    time::Duration,
};

const MAX_ACCESS_UNIT: usize = 8 * 1024 * 1024;
const MAX_NAL_UNITS: usize = 256;

#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct CaptureConfig {
    pub display_id: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
    pub exclude_own_application: bool,
    pub shorter_capture_interval: bool,
}

#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct CaptureMetrics {
    pub captured: u64,
    pub submitted: u64,
    pub encoded: u64,
    pub capture_dropped: u64,
    pub encoder_dropped: u64,
    pub queue_dropped: u64,
    pub queue_depth: u64,
    pub encoder_pending: u64,
    pub idle_samples: u64,
    pub other_samples: u64,
    pub complete_gap_ns: u64,
    pub complete_gap_count: u64,
    pub complete_gaps_over_24_ms: u64,
}

#[derive(Debug)]
pub struct EncodedFrame {
    /// A length-prefixed H.264 access unit. IDR units include SPS and PPS first.
    pub bytes: Vec<u8>,
    pub keyframe: bool,
    /// Local monotonic timestamp when ScreenCaptureKit delivered the pixel buffer.
    pub captured_ns: u64,
    /// ScreenCaptureKit display time to buffer delivery, or zero when unavailable.
    pub capture_delay_ns: u64,
    /// VideoToolbox submission to the encoder callback.
    pub encode_ns: u64,
}

#[derive(Debug)]
pub struct DecodedFrame {
    pub pixel_buffer: CVPixelBuffer,
    /// Time spent assembling the native sample and waiting for VideoToolbox.
    pub decode_ns: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StreamError {
    UnsupportedOs,
    PermissionDenied,
    DisplayUnavailable,
    CaptureSetupFailed,
    CaptureTimedOut,
    CaptureStopped,
    EncoderUnavailable,
    DecoderUnavailable,
    MalformedFrame,
    NativeCodec(i32),
}

impl fmt::Display for StreamError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::UnsupportedOs => "ScreenCaptureKit requires macOS 12.3 or later",
            Self::PermissionDenied => "Screen Recording permission is required",
            Self::DisplayUnavailable => "the selected display is unavailable to ScreenCaptureKit",
            Self::CaptureSetupFailed => "ScreenCaptureKit could not start display capture",
            Self::CaptureTimedOut => "ScreenCaptureKit did not start before the deadline",
            Self::CaptureStopped => "ScreenCaptureKit stopped the stream",
            Self::EncoderUnavailable => "the hardware H.264 encoder could not be configured",
            Self::DecoderUnavailable => "the hardware H.264 decoder could not be configured",
            Self::MalformedFrame => "invalid H.264 video access unit",
            Self::NativeCodec(code) => return write!(formatter, "VideoToolbox error {code}"),
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for StreamError {}

unsafe extern "C" {
    fn ld_process_usage(cpu_ns: *mut u64, resident_bytes: *mut u64) -> u32;
    fn ld_capture_access_available() -> bool;
    fn ld_request_capture_access() -> bool;
    fn ld_main_display_id() -> u32;
    fn ld_media_monotonic_ns() -> u64;
    fn ld_capture_start(config: *const CaptureConfig, output: *mut *mut c_void) -> c_int;
    fn ld_capture_stop(handle: *mut c_void);
    fn ld_capture_read(handle: *mut c_void, wait_ms: u32, output: *mut NativeFrame) -> c_int;
    fn ld_capture_request_keyframe(handle: *mut c_void);
    fn ld_capture_metrics(handle: *mut c_void, output: *mut CaptureMetrics);
    fn ld_decoder_create() -> *mut c_void;
    fn ld_decoder_free(handle: *mut c_void);
    fn ld_decoder_decode(
        handle: *mut c_void,
        data: *const u8,
        len: usize,
        sps: *const u8,
        sps_len: usize,
        pps: *const u8,
        pps_len: usize,
        output: *mut CVPixelBufferRef,
    ) -> c_int;
}

#[repr(C)]
struct NativeFrame {
    data: core_foundation::data::CFDataRef,
    captured_ns: u64,
    capture_delay_ns: u64,
    encode_ns: u64,
    keyframe: bool,
}

pub fn capture_access_available() -> bool {
    // SAFETY: A parameterless platform permission check.
    unsafe { ld_capture_access_available() }
}

/// Ask for Screen Recording permission in response to an explicit user action.
pub fn request_capture_access() -> bool {
    // SAFETY: The platform presents its own permission UI if required.
    unsafe { ld_request_capture_access() }
}

pub fn main_display_id() -> u32 {
    // SAFETY: The platform returns its current main display ID without borrowed data.
    unsafe { ld_main_display_id() }
}

pub fn monotonic_ns() -> u64 {
    // SAFETY: Parameterless CoreMedia host clock read.
    unsafe { ld_media_monotonic_ns() }
}

/// Return total CPU time and current resident memory of the application process.
pub fn process_usage() -> (Option<u64>, Option<u64>) {
    let mut cpu_ns = 0;
    let mut resident_bytes = 0;
    // SAFETY: Both outputs are valid writable values for the entire native call.
    let available = unsafe { ld_process_usage(&mut cpu_ns, &mut resident_bytes) };
    (
        (available & 1 != 0).then_some(cpu_ns),
        (available & 2 != 0).then_some(resident_bytes),
    )
}

pub struct Capture(NonNull<c_void>);

// SAFETY: Live capture methods coordinate through the native condition lock. Drop
// only starts teardown after callers stop holding references to this handle.
unsafe impl Send for Capture {}
// SAFETY: Reading, collecting metrics, and requesting keyframes lock native state.
unsafe impl Sync for Capture {}

impl Capture {
    /// Start capture from an active graphical session on a worker thread.
    pub fn start(config: CaptureConfig) -> Result<Self, StreamError> {
        let mut handle = ptr::null_mut();
        // SAFETY: The native function copies config and initializes the out-pointer
        // to an owned retained capture object on success.
        let status = unsafe { ld_capture_start(&config, &mut handle) };
        if status == 0 {
            return NonNull::new(handle)
                .map(Self)
                .ok_or(StreamError::CaptureSetupFailed);
        }
        Err(match status {
            1 => StreamError::UnsupportedOs,
            2 => StreamError::PermissionDenied,
            3 => StreamError::DisplayUnavailable,
            4 => StreamError::CaptureTimedOut,
            6 => StreamError::EncoderUnavailable,
            _ => StreamError::CaptureSetupFailed,
        })
    }

    /// Wait for the next encoded frame on a worker thread. One reader per capture.
    pub fn next_frame(&self, timeout: Duration) -> Result<Option<EncodedFrame>, StreamError> {
        let mut output = NativeFrame {
            data: ptr::null_mut(),
            captured_ns: 0,
            capture_delay_ns: 0,
            encode_ns: 0,
            keyframe: false,
        };
        let wait_ms = timeout.as_millis().clamp(0, u32::MAX as u128) as u32;
        // SAFETY: The live handle and writable native frame struct remain valid for the call.
        let status = unsafe { ld_capture_read(self.0.as_ptr(), wait_ms, &mut output) };
        match status {
            0 => Ok(None),
            1 if !output.data.is_null() => {
                // SAFETY: A successful native read transfers a +1 reference.
                let data = unsafe { CFData::wrap_under_create_rule(output.data) };
                Ok(Some(EncodedFrame {
                    bytes: data.bytes().to_vec(),
                    keyframe: output.keyframe,
                    captured_ns: output.captured_ns,
                    capture_delay_ns: output.capture_delay_ns,
                    encode_ns: output.encode_ns,
                }))
            }
            _ => Err(StreamError::CaptureStopped),
        }
    }

    pub fn request_keyframe(&self) {
        // SAFETY: This method only adjusts native state behind its lock.
        unsafe { ld_capture_request_keyframe(self.0.as_ptr()) };
    }

    pub fn metrics(&self) -> CaptureMetrics {
        let mut output = CaptureMetrics::default();
        // SAFETY: The out-pointer is valid for one CaptureMetrics structure.
        unsafe { ld_capture_metrics(self.0.as_ptr(), &mut output) };
        output
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // SAFETY: This uniquely owns the native reference and has no outstanding callers.
        unsafe { ld_capture_stop(self.0.as_ptr()) };
    }
}

struct AccessUnit<'a> {
    video_bytes: &'a [u8],
    sps: &'a [u8],
    pps: &'a [u8],
}

impl<'a> AccessUnit<'a> {
    fn parse(bytes: &'a [u8]) -> Result<Self, StreamError> {
        if bytes.is_empty() || bytes.len() > MAX_ACCESS_UNIT {
            return Err(StreamError::MalformedFrame);
        }
        let mut pending = bytes;
        let mut unit = Self {
            video_bytes: bytes,
            sps: &[],
            pps: &[],
        };
        let mut saw_slice = false;
        let mut saw_idr = false;
        let mut video_started = false;
        let mut count = 0;

        while !pending.is_empty() {
            let (length, rest) = pending
                .split_first_chunk::<4>()
                .ok_or(StreamError::MalformedFrame)?;
            let (nal, remaining) = rest
                .split_at_checked(u32::from_be_bytes(*length) as usize)
                .ok_or(StreamError::MalformedFrame)?;
            let (&header, _) = nal.split_first().ok_or(StreamError::MalformedFrame)?;
            count += 1;
            if count > MAX_NAL_UNITS || header & 0x80 != 0 {
                return Err(StreamError::MalformedFrame);
            }

            match header & 0x1f {
                7 if !video_started && unit.sps.is_empty() && (4..=65_535).contains(&nal.len()) => {
                    unit.sps = nal;
                    unit.video_bytes = remaining;
                }
                8 if !video_started && unit.pps.is_empty() && (2..=65_535).contains(&nal.len()) => {
                    unit.pps = nal;
                    unit.video_bytes = remaining;
                }
                1 | 5 => {
                    let is_idr = header & 0x1f == 5;
                    if saw_slice && saw_idr != is_idr {
                        return Err(StreamError::MalformedFrame);
                    }
                    saw_slice = true;
                    saw_idr = is_idr;
                    video_started = true;
                }
                6 | 9 | 12 => video_started = true,
                _ => return Err(StreamError::MalformedFrame),
            }
            pending = remaining;
        }

        if !saw_slice
            || saw_idr != (!unit.sps.is_empty() && !unit.pps.is_empty())
            || unit.sps.is_empty() != unit.pps.is_empty()
        {
            return Err(StreamError::MalformedFrame);
        }
        Ok(unit)
    }
}

pub struct Decoder(NonNull<c_void>);

// SAFETY: The decoder is uniquely owned and decoding is synchronous. Moving it
// between threads cannot overlap a native decode callback with another access.
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new() -> Result<Self, StreamError> {
        // SAFETY: Allocate a private, initially empty native decoder.
        NonNull::new(unsafe { ld_decoder_create() })
            .map(Self)
            .ok_or(StreamError::DecoderUnavailable)
    }

    pub fn decode(&mut self, bytes: &[u8]) -> Result<Option<DecodedFrame>, StreamError> {
        let unit = AccessUnit::parse(bytes)?;
        let mut output = ptr::null_mut();
        let started = monotonic_ns();
        // SAFETY: Each slice lives until the synchronous decoder returns after
        // draining callbacks. The handle is uniquely borrowed and output is writable.
        let status = unsafe {
            ld_decoder_decode(
                self.0.as_ptr(),
                unit.video_bytes.as_ptr(),
                unit.video_bytes.len(),
                unit.sps.as_ptr(),
                unit.sps.len(),
                unit.pps.as_ptr(),
                unit.pps.len(),
                &mut output,
            )
        };
        match status {
            0 if !output.is_null() => {
                // SAFETY: The native decoder transfers its retained pixel buffer to us.
                let pixel_buffer = unsafe { CVPixelBuffer::wrap_under_create_rule(output) };
                Ok(Some(DecodedFrame {
                    pixel_buffer,
                    decode_ns: monotonic_ns().saturating_sub(started),
                }))
            }
            0 | 1 => Ok(None),
            2 => Err(StreamError::DecoderUnavailable),
            3 => Err(StreamError::MalformedFrame),
            code => Err(StreamError::NativeCodec(code)),
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: Release the uniquely owned decoder after its synchronous operations.
        unsafe { ld_decoder_free(self.0.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access_unit(nals: &[&[u8]]) -> Vec<u8> {
        nals.iter()
            .flat_map(|nal| {
                let len = (nal.len() as u32).to_be_bytes();
                len.into_iter().chain(nal.iter().copied())
            })
            .collect()
    }

    #[test]
    fn rejects_truncated_nal_and_parameter_set_free_idr() {
        assert!(AccessUnit::parse(&[0, 0, 0, 8, 0x61]).is_err());
        assert!(AccessUnit::parse(&access_unit(&[&[0x65, 3]])).is_err());
        assert!(
            AccessUnit::parse(&access_unit(&[&[0x87, 1, 2, 3], &[0x68, 1], &[0x65, 3]])).is_err()
        );
    }

    #[test]
    fn extracts_idr_parameter_sets_and_leaves_avcc_slices() {
        let sps = &[0x67, 1, 2, 3];
        let pps = &[0x68, 4];
        let slice = &[0x65, 3];
        let bytes = access_unit(&[sps, pps, slice]);
        let unit = AccessUnit::parse(&bytes).unwrap();
        assert_eq!(unit.sps, sps);
        assert_eq!(unit.pps, pps);
        assert_eq!(unit.video_bytes, access_unit(&[slice]));
    }

    #[test]
    fn accepts_inter_frames_without_parameter_sets() {
        let bytes = access_unit(&[&[0x61, 3], &[0x61, 4]]);
        let unit = AccessUnit::parse(&bytes).unwrap();
        assert!(unit.sps.is_empty());
        assert!(unit.pps.is_empty());
        assert_eq!(unit.video_bytes, bytes);
    }
}
