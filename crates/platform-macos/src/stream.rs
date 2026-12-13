use core_foundation::{base::TCFType, data::CFData};
use core_video::pixel_buffer::{CVPixelBuffer, CVPixelBufferRef};
use display_protocol::h264::AccessUnit;
use std::{
    ffi::{c_int, c_void},
    fmt,
    ptr::{self, NonNull},
    time::Duration,
};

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
    pub separate_cursor: bool,
    pub extended_display: bool,
    /// Receiver acknowledged decoding and can explicitly request a sync sample.
    pub demand_refresh: bool,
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
    pub display_time_missing: u64,
    pub display_time_ahead: u64,
    pub display_time_at_or_before_callback: u64,
    pub force_keyframe_submissions: u64,
    pub output_queue_full_events: u64,
    pub output_dependency_skips: u64,
    pub raw_replaced: u64,
    pub recovery_replays: u64,
    /// Last sync sample's format description, zero before the first sync.
    pub encoded_width: u32,
    pub encoded_height: u32,
}

#[derive(Debug)]
pub struct EncodedFrame {
    /// A length-prefixed H.264 access unit. IDR units include SPS and PPS first.
    pub bytes: Vec<u8>,
    pub keyframe: bool,
    /// Local monotonic timestamp when ScreenCaptureKit delivered the pixel buffer.
    pub captured_ns: u64,
    /// ScreenCaptureKit presentation timestamp on the host.
    pub source_pts_ns: u64,
    /// Positive callback time minus ScreenCaptureKit display time.
    /// Zero also represents unavailable, equal, and ahead-of-callback timestamps.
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
    fn ld_measured_extended_encoder(width: u32, height: u32, millihertz: u32) -> bool;
    fn ld_request_capture_access() -> bool;
    fn ld_main_display_id() -> u32;
    fn ld_media_monotonic_ns() -> u64;
    fn ld_capture_start(
        config: *const CaptureConfig,
        output: *mut *mut c_void,
        settings: *mut NativeSettings,
    ) -> c_int;
    fn ld_capture_stop(handle: *mut c_void);
    fn ld_capture_read(handle: *mut c_void, wait_ms: u32, output: *mut NativeFrame) -> c_int;
    fn ld_capture_write_completed(handle: *mut c_void, keyframe: bool, request_sync: bool);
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
    source_pts_ns: u64,
    capture_delay_ns: u64,
    encode_ns: u64,
    keyframe: bool,
}

/// Preliminary scheduling eligibility only. The prepared encoder is checked again.
pub fn measured_extended_encoder(mode: display_protocol::DisplayMode) -> bool {
    // SAFETY: The backend only reads the supplied scalar mode and machine profile.
    unsafe {
        ld_measured_extended_encoder(
            mode.width.into(),
            mode.height.into(),
            mode.refresh_millihertz,
        )
    }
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

pub struct Capture(NonNull<c_void>, NativeSettings);

#[repr(C)]
#[derive(Default)]
struct NativeSettings {
    real_time: i64,
    reordering: i64,
    average_bps: i64,
    sync_frames: i64,
    sync_seconds: i64,
}

/// Prepared VideoToolbox property readbacks. Unsupported fields are absent.
#[derive(Debug)]
pub struct EncoderSettings {
    pub real_time: Option<bool>,
    pub reordering: Option<bool>,
    pub average_bps: Option<u64>,
    pub sync_frames: Option<u64>,
    pub sync_seconds: Option<u64>,
}

impl NativeSettings {
    fn settings(&self) -> EncoderSettings {
        let boolean = |value| match value {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        };
        EncoderSettings {
            real_time: boolean(self.real_time),
            reordering: boolean(self.reordering),
            average_bps: self.average_bps.try_into().ok(),
            sync_frames: self.sync_frames.try_into().ok(),
            sync_seconds: self.sync_seconds.try_into().ok(),
        }
    }
}

// SAFETY: Live capture methods coordinate through the native condition lock. Drop
// only starts teardown after callers stop holding references to this handle.
unsafe impl Send for Capture {}
// SAFETY: Reading, collecting metrics, and requesting keyframes lock native state.
unsafe impl Sync for Capture {}

impl Capture {
    /// Start capture from an active graphical session on a worker thread.
    pub fn start(config: CaptureConfig) -> Result<Self, StreamError> {
        let mut handle = ptr::null_mut();
        let mut settings = NativeSettings::default();
        // SAFETY: The native function copies config and initializes the out-pointer
        // to an owned retained capture object on success.
        let status = unsafe { ld_capture_start(&config, &mut handle, &mut settings) };
        if status == 0 {
            return NonNull::new(handle)
                .map(|ptr| Self(ptr, settings))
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

    pub fn initial_settings(&self) -> EncoderSettings {
        self.1.settings()
    }

    /// Wait for the next encoded frame on a worker thread. One reader per capture.
    pub fn next_frame(&self, timeout: Duration) -> Result<Option<EncodedFrame>, StreamError> {
        let mut output = NativeFrame {
            data: ptr::null_mut(),
            captured_ns: 0,
            source_pts_ns: 0,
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
                    source_pts_ns: output.source_pts_ns,
                    capture_delay_ns: output.capture_delay_ns,
                    encode_ns: output.encode_ns,
                }))
            }
            _ => Err(StreamError::CaptureStopped),
        }
    }

    /// Release the encoder admission slot after the complete media write.
    pub fn write_completed(&self, keyframe: bool, request_sync: bool) {
        // SAFETY: Capture is live and the reservation is updated under its native lock.
        unsafe { ld_capture_write_completed(self.0.as_ptr(), keyframe, request_sync) };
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
        let unit = AccessUnit::parse(bytes).map_err(|_| StreamError::MalformedFrame)?;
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
mod capture_time_tests {
    use super::{CaptureMetrics, NativeSettings};

    #[test]
    fn unknown_driver_properties_are_not_reported_as_false_or_zero() {
        let readback = NativeSettings {
            real_time: -1,
            reordering: 0,
            average_bps: -1,
            sync_frames: 60,
            sync_seconds: 0,
        }
        .settings();
        assert_eq!(readback.real_time, None);
        assert_eq!(readback.reordering, Some(false));
        assert_eq!(readback.average_bps, None);
        assert_eq!(readback.sync_frames, Some(60));
        assert_eq!(readback.sync_seconds, Some(0));
    }

    unsafe extern "C" {
        fn ld_capture_record_display_time(
            metrics: *mut CaptureMetrics,
            display_ns: u64,
            callback_ns: u64,
        ) -> u64;
    }

    #[test]
    fn counts_each_complete_timestamp_and_preserves_unsigned_wire_delays() {
        let mut metrics = CaptureMetrics::default();
        for (display, callback, expected_delay) in
            [(0, 10, 0), (10, 0, 0), (12, 10, 0), (10, 10, 0), (8, 10, 2)]
        {
            // SAFETY: The native accumulator writes only to this live metrics value.
            let delay = unsafe { ld_capture_record_display_time(&mut metrics, display, callback) };
            assert_eq!(delay, expected_delay);
        }
        assert_eq!(metrics.display_time_missing, 2);
        assert_eq!(metrics.display_time_ahead, 1);
        assert_eq!(metrics.display_time_at_or_before_callback, 2);
    }
}
