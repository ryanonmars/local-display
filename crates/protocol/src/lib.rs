//! Versioned, bounded control messages. GPU surfaces and video payloads stay off this channel.

use serde::{Deserialize, Serialize};
use std::io;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub mod h264;
mod statistics;
pub use statistics::{
    HostStatistics, PathStatistics, Presentation, ReceiverStatistics, SessionStatistics,
};

pub const DISPLAY_PORT: u16 = 45820;
pub const VERSION: u16 = 1;
pub const MAX_CONTROL_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    Extend,
    Mirror,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Codec {
    H264,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayMode {
    pub width: u16,
    pub height: u16,
    pub refresh_millihertz: u32,
}

/// Common offers. Desktop receivers support the full standard list; mobile
/// receivers support its first three entries. These are encoded pixels, never
/// the logical size of the desktop or a request to change a physical monitor.
pub const STANDARD_RESOLUTIONS: [(u16, u16); 4] =
    [(1280, 720), (1920, 1080), (2560, 1440), (3840, 2160)];
pub const TABLET_EXTENSIONS: [(u16, u16); 3] = [(1600, 1200), (2048, 1536), (2732, 2048)];
pub const TELEVISION_RESOLUTIONS: [(u16, u16); 2] = [(1280, 720), (1920, 1080)];
pub const REFRESH_RATES: [u32; 2] = [30_000, 60_000];

impl DisplayMode {
    /// Match a local preset list that supports every combination of dimensions
    /// and refresh rates. A backend cannot override the wire allocation limits.
    pub fn matches_presets(self, sizes: &[(u16, u16)], rates_millihertz: &[u32]) -> bool {
        self.validate().is_ok()
            && sizes.contains(&(self.width, self.height))
            && rates_millihertz.contains(&self.refresh_millihertz)
    }

    /// Allocation limits for this protocol version, independent of hardware support.
    pub fn validate(self) -> Result<(), ProtocolError> {
        if !(320..=4096).contains(&self.width)
            || !(200..=4096).contains(&self.height)
            || !self.width.is_multiple_of(2)
            || !self.height.is_multiple_of(2)
            || u32::from(self.width) * u32::from(self.height) > 4096 * 2160
            || !(24_000..=60_000).contains(&self.refresh_millihertz)
        {
            return Err(ProtocolError::Mode(self));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Control {
    QueryCapabilities {},
    Capabilities {
        extend: bool,
        mirror: bool,
        h264_encode: bool,
        h264_decode: bool,
    },
    Start {
        kind: SessionKind,
        mode: DisplayMode,
        codec: Codec,
    },
    Started {
        mode: DisplayMode,
    },
    StartedWithCursor {
        mode: DisplayMode,
    },
    SetMode {
        mode: DisplayMode,
    },
    RequestKeyframe {},
    HostStatistics {
        statistics: HostStatistics,
    },
    ReceiverStatistics {
        statistics: ReceiverStatistics,
    },
    Stop {},
    Stopped {},
    Rejected {
        reason: RejectReason,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectReason {
    Unsupported,
    Busy,
    CaptureUnavailable,
    PlatformFailure,
}

impl Control {
    fn validate(&self) -> Result<(), ProtocolError> {
        match self {
            Self::Start { mode, .. }
            | Self::Started { mode }
            | Self::StartedWithCursor { mode }
            | Self::SetMode { mode } => mode.validate(),
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("invalid control frame length {0}")]
    Length(usize),
    #[error("unsupported protocol version {0}")]
    Version(u16),
    #[error("display mode outside protocol bounds: {0:?}")]
    Mode(DisplayMode),
    #[error("invalid control JSON")]
    Json(#[from] serde_json::Error),
    #[error("control channel I/O failed")]
    Io(#[from] io::Error),
}

#[derive(Serialize)]
struct Outgoing<'a> {
    version: u16,
    message: &'a Control,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Incoming<'a> {
    version: u16,
    #[serde(borrow)]
    message: &'a serde_json::value::RawValue,
}

/// Read one big-endian length-prefixed frame. The caller owns stream deadlines.
/// Discard the stream on error or cancellation during a read.
pub async fn read_control(reader: &mut (impl AsyncRead + Unpin)) -> Result<Control, ProtocolError> {
    let length = reader.read_u32().await? as usize;
    if !(1..=MAX_CONTROL_BYTES).contains(&length) {
        return Err(ProtocolError::Length(length));
    }
    let mut bytes = [0; MAX_CONTROL_BYTES];
    reader.read_exact(&mut bytes[..length]).await?;
    let frame: Incoming<'_> = serde_json::from_slice(&bytes[..length])?;
    if frame.version != VERSION {
        return Err(ProtocolError::Version(frame.version));
    }
    let message: Control = serde_json::from_str(frame.message.get())?;
    message.validate()?;
    Ok(message)
}

/// Write one frame. A partial write requires closing the stream.
pub async fn write_control(
    writer: &mut (impl AsyncWrite + Unpin),
    message: &Control,
) -> Result<(), ProtocolError> {
    writer.write_all(&encode_control(message)?).await?;
    Ok(())
}

/// Encode one bounded control frame, including its length prefix.
pub fn encode_control(message: &Control) -> Result<Vec<u8>, ProtocolError> {
    message.validate()?;
    let mut bytes = vec![0; 4];
    serde_json::to_writer(
        &mut bytes,
        &Outgoing {
            version: VERSION,
            message,
        },
    )?;
    let length = bytes.len() - 4;
    if length > MAX_CONTROL_BYTES {
        return Err(ProtocolError::Length(length));
    }
    bytes[..4].copy_from_slice(&(length as u32).to_be_bytes());
    Ok(bytes)
}

#[cfg(test)]
mod tests;
