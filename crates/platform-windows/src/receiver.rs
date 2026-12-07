//! Hardware H.264 decode and a D3D11 receiver window for Windows x64.
//!
//! Construct, poll and drop the receiver on the same dedicated OS thread. Poll window
//! messages and decoder output while waiting for packets. Window closure is a local stop.

mod decoder;
mod renderer;
mod window;

use decoder::{Decoder, Frame, MediaRuntime};
use renderer::Renderer;
use std::{fmt, marker::PhantomData, rc::Rc, time::Instant};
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
    /// Number of successful DXGI Present submissions.
    pub presented: u32,
    /// Decoded surfaces replaced before their first successful Present submission.
    pub dropped: u32,
    /// Total elapsed time from scheduling input to collecting decoded output.
    pub decode_ns: u64,
    /// Time spent issuing D3D rendering commands and submitting the presentation.
    pub render_ns: u64,
}

pub struct Receiver {
    last_frame: Option<Frame>,
    decoder: Decoder,
    renderer: Renderer,
    window: NativeWindow,
    _runtime: MediaRuntime,
    window_error: Option<windows::core::Error>,
    frame_pending: bool,
    refresh_pending: bool,
    _thread_bound: PhantomData<Rc<()>>,
}

impl Receiver {
    pub fn new(width: u32, height: u32, fps: u32) -> Result<Self, ReceiverError> {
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
        let decoder = Decoder::new(&renderer.device, renderer.adapter, width, height, fps)?;
        window.show();
        Ok(Self {
            last_frame: None,
            decoder,
            renderer,
            window,
            _runtime: runtime,
            window_error: None,
            frame_pending: false,
            refresh_pending: false,
            _thread_bound: PhantomData,
        })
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
        access_unit: &[u8],
        keyframe: bool,
    ) -> Result<FrameResult, ReceiverError> {
        self.decoder.send(access_unit, keyframe)?;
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
            result.decode_ns = result.decode_ns.saturating_add(frame.decode_ns);
            result.dropped += u32::from(self.frame_pending);
            self.last_frame = Some(frame);
            self.frame_pending = true;
        })?;
        if let (Some(size), Some(frame)) = (self.window.client_size()?, &self.last_frame)
            && (self.frame_pending || self.refresh_pending || self.renderer.needs_resize(size))
        {
            let render_start = Instant::now();
            let presented = self.renderer.present(frame, size)?;
            self.refresh_pending = !presented;
            if presented {
                self.frame_pending = false;
                result.presented = 1;
                result.render_ns = render_start.elapsed().as_nanos() as u64;
            }
        }
        Ok(result)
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
