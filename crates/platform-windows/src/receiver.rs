//! Hardware H.264 decode and a D3D11 receiver window for Windows x64.
//!
//! Construct, poll and drop the receiver on the same dedicated OS thread. Poll window
//! messages and decoder output while waiting for packets. Window closure is a local stop.

pub mod benchmark;
mod cursor;
mod decoder;
mod diagnostics;
mod renderer;
mod window;

pub use decoder::{CodecLowLatency, CodecLowLatencyValue};
use decoder::{Decoder, Frame, MediaRuntime};
pub use diagnostics::{DecoderReport, PresentationReport, ProcessReport, TimingSummary};
use diagnostics::{ProcessUsage, Timing};
use renderer::Renderer;
use std::{
    fmt,
    marker::PhantomData,
    rc::Rc,
    time::{Duration, Instant},
};
use window::NativeWindow;

#[derive(Debug)]
pub enum ReceiverError {
    InvalidMode,
    GraphicsUnavailable,
    DecoderUnavailable,
    DecoderBackpressure,
    MalformedFrame,
    UnexpectedSurface,
    Native(windows::core::Error),
}

impl fmt::Display for ReceiverError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMode => {
                formatter.write_str("the requested Windows receiver mode is invalid")
            }
            Self::GraphicsUnavailable => {
                formatter.write_str("hardware D3D11 graphics are unavailable")
            }
            Self::DecoderUnavailable => formatter.write_str(
                "no suitable Media Foundation hardware H.264 decoder on the D3D11 adapter",
            ),
            Self::DecoderBackpressure => {
                formatter.write_str("the hardware decoder stopped accepting frames")
            }
            Self::MalformedFrame => formatter.write_str("invalid H.264 video access unit"),
            Self::UnexpectedSurface => {
                formatter.write_str("the decoder returned an incompatible video texture")
            }
            Self::Native(error) => write!(formatter, "Windows receiver: {error}"),
        }
    }
}

impl std::error::Error for ReceiverError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Native(error) => Some(error),
            _ => None,
        }
    }
}

impl From<windows::core::Error> for ReceiverError {
    fn from(error: windows::core::Error) -> Self {
        Self::Native(error)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FrameResult {
    pub decoded: u32,
    /// New decoded frames accepted by DXGI Present. Excludes resize redraws.
    pub presented: u32,
    /// Decoded surfaces replaced before their first successful Present submission.
    pub dropped: u32,
    /// Total elapsed time from scheduling input to collecting decoded output.
    pub decode_ns: u64,
    pub decode_samples: u32,
    /// Time spent issuing D3D rendering commands and submitting the presentation.
    pub render_ns: u64,
    pub presentation: Option<PresentationTrace>,
}

#[derive(Clone, Copy, Debug)]
pub struct PresentationTrace {
    /// The host clock value identifies the frame. Do not subtract it from a receiver clock.
    pub captured_ns: u64,
    pub decode_elapsed: Option<Duration>,
    pub decode_to_submit: Duration,
}

pub struct Receiver {
    last_frame: Option<Frame>,
    decoder: Decoder,
    cursor: Option<cursor::Cursor>,
    renderer: Renderer,
    window: NativeWindow,
    _runtime: MediaRuntime,
    window_error: Option<windows::core::Error>,
    frame_pending: bool,
    frame_render_elapsed: Duration,
    refresh_pending: bool,
    decode_to_present: Timing,
    process_usage: ProcessUsage,
    detailed_timing: bool,
    _thread_bound: PhantomData<Rc<()>>,
}

impl Receiver {
    pub fn new(width: u32, height: u32, fps: u32) -> Result<Self, ReceiverError> {
        let enabled = |key| std::env::var_os(key).as_deref() == Some(std::ffi::OsStr::new("1"));
        Self::with_options(
            width,
            height,
            fps,
            !enabled("LOCAL_DISPLAY_WINDOWS_BASIC_TIMING"),
            enabled("LOCAL_DISPLAY_WINDOWS_CODEC_LOW_LATENCY"),
        )
    }

    fn with_options(
        width: u32,
        height: u32,
        fps: u32,
        detailed: bool,
        codec_low_latency: bool,
    ) -> Result<Self, ReceiverError> {
        if !(2..=4096).contains(&width)
            || !(2..=4096).contains(&height)
            || !width.is_multiple_of(2)
            || !height.is_multiple_of(2)
            || !(1..=120).contains(&fps)
        {
            return Err(ReceiverError::InvalidMode);
        }
        let runtime = MediaRuntime::new()?;
        let window = NativeWindow::new(width, height)?;
        let size = window
            .client_size()?
            .ok_or(ReceiverError::GraphicsUnavailable)?;
        let renderer = Renderer::new(window.hwnd(), size, (width, height), fps)?;
        let decoder = Decoder::new(
            &renderer.device,
            renderer.adapter,
            width,
            height,
            fps,
            codec_low_latency,
        )?;
        window.show();
        let mut receiver = Self {
            last_frame: None,
            decoder,
            cursor: None,
            renderer,
            window,
            _runtime: runtime,
            window_error: None,
            frame_pending: false,
            frame_render_elapsed: Duration::ZERO,
            refresh_pending: false,
            decode_to_present: Timing::default(),
            process_usage: ProcessUsage::new(),
            detailed_timing: true,
            _thread_bound: PhantomData,
        };
        receiver.set_detailed_timing(detailed);
        Ok(receiver)
    }

    fn set_detailed_timing(&mut self, enabled: bool) {
        self.detailed_timing = enabled;
        self.decoder.set_detailed_timing(enabled);
        self.renderer.set_detailed_timing(enabled);
    }

    /// A premultiplied RGBA image with logical size and hotspot in display fractions.
    pub fn set_cursor_shape(
        &mut self,
        size: (u16, u16),
        geometry: [f32; 4],
        rgba: Vec<u8>,
    ) -> Result<(), ReceiverError> {
        if self.cursor.is_none() {
            self.cursor = Some(cursor::Cursor::new(
                self.window.hwnd(),
                &self.renderer.device,
            )?);
        }
        if let Some(cursor) = &mut self.cursor {
            cursor.upload(&self.renderer.device, size, geometry, rgba)?;
        }
        Ok(())
    }

    /// Normalized hotspot in 0..=65535, or None to hide the remote cursor.
    pub fn place_cursor(&mut self, position: Option<(u16, u16)>) -> Result<(), ReceiverError> {
        if let Some(cursor) = &mut self.cursor {
            cursor.place(self.renderer.video_rect(), position)?;
        }
        Ok(())
    }

    /// Dispatch native messages and return false after the receiver window closes.
    pub fn pump_events(&mut self) -> bool {
        match self.window.pump_events() {
            Ok(open) => open,
            Err(error) => {
                self.window_error = Some(error);
                true
            }
        }
    }

    /// Send one complete 4-byte big-endian length-prefixed H.264 access unit.
    pub fn decode_and_present(
        &mut self,
        access_unit: &mut [u8],
        keyframe: bool,
        captured_ns: u64,
    ) -> Result<FrameResult, ReceiverError> {
        self.decoder.send(access_unit, keyframe, captured_ns)?;
        self.poll_frames()
    }

    /// Collect completed video output even when no new network packets arrive.
    pub fn poll_frames(&mut self) -> Result<FrameResult, ReceiverError> {
        if let Some(error) = self.window_error.take() {
            return Err(error.into());
        }
        let mut result = FrameResult::default();
        self.decoder.poll(|frame| {
            result.decoded += 1;
            if let Some(elapsed) = frame.decode_elapsed {
                result.decode_ns = result.decode_ns.saturating_add(elapsed.as_nanos() as u64);
                result.decode_samples += 1;
            }
            result.dropped += u32::from(self.frame_pending);
            self.last_frame = Some(frame);
            self.frame_pending = true;
            self.frame_render_elapsed = Duration::ZERO;
        })?;
        if let (Some(size), Some(frame)) = (self.window.client_size()?, &self.last_frame) {
            if self.frame_pending || self.refresh_pending || self.renderer.needs_resize(size) {
                let render_start = Instant::now();
                let presented = self.renderer.present(frame, size)?;
                self.refresh_pending = !presented;
                if self.frame_pending {
                    self.frame_render_elapsed += render_start.elapsed();
                    if presented {
                        let decode_to_submit = frame.decoded_at.elapsed();
                        if self.detailed_timing {
                            self.decode_to_present.note(decode_to_submit);
                        }
                        self.frame_pending = false;
                        result.presented = 1;
                        result.render_ns = self.frame_render_elapsed.as_nanos() as u64;
                        result.presentation =
                            frame.captured_ns.map(|captured_ns| PresentationTrace {
                                captured_ns,
                                decode_elapsed: frame.decode_elapsed,
                                decode_to_submit,
                            });
                    }
                }
            }
            self.renderer.sample_display();
        }
        Ok(result)
    }

    pub fn gpu_name(&self) -> &str {
        &self.renderer.adapter_name
    }

    pub fn decoder_name(&self) -> Option<&str> {
        self.decoder.name.as_deref()
    }

    pub fn decoder_is_asynchronous(&self) -> bool {
        self.decoder.is_asynchronous()
    }

    pub fn codec_low_latency(&self) -> Option<CodecLowLatency> {
        self.decoder.codec_low_latency
    }

    pub fn decoder_low_latency_requested(&self) -> bool {
        self.decoder.low_latency_requested
    }

    pub fn take_diagnostics(&mut self) -> (DecoderReport, PresentationReport, ProcessReport) {
        (
            self.decoder.take_diagnostics(),
            self.renderer
                .take_diagnostics(self.decode_to_present.finish()),
            self.process_usage.sample(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::Receiver;

    #[test]
    #[ignore = "requires an interactive Windows desktop and D3D11 H.264 hardware"]
    fn initializes_hardware_receiver_in_each_extended_desktop_mode() {
        for (width, height) in [(1280, 720), (1920, 1080), (2560, 1440)] {
            let _receiver = Receiver::new(width, height, 60).unwrap_or_else(|error| {
                panic!("could not initialize {width}x{height}/60: {error}");
            });
        }
    }
}
