//! Bounded framing for H.264 access units on an authenticated QUIC media stream.
//!
//! The capture timestamp belongs to the sender's monotonic clock. It may only be
//! compared with receiver timestamps when both endpoints share that clock.

use std::{io, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
const HEADER_BYTES: usize = 29;

#[derive(Debug, Eq, PartialEq)]
pub struct VideoFrame {
    pub keyframe: bool,
    pub captured_ns: u64,
    pub capture_delay_ns: u64,
    pub encode_ns: u64,
    pub bytes: Vec<u8>,
}

/// On error or cancellation, discard the stream rather than resuming mid-frame.
pub async fn read_frame(reader: &mut (impl AsyncRead + Unpin)) -> io::Result<VideoFrame> {
    let mut header = [0; HEADER_BYTES];
    header[0] = reader.read_u8().await?;
    tokio::time::timeout(Duration::from_secs(3), read_partial_frame(reader, header)).await?
}

async fn read_partial_frame(
    reader: &mut (impl AsyncRead + Unpin),
    mut header: [u8; HEADER_BYTES],
) -> io::Result<VideoFrame> {
    reader.read_exact(&mut header[1..]).await?;
    let [len0, len1, len2, len3, flags, rest @ ..] = header;
    let length = u32::from_be_bytes([len0, len1, len2, len3]) as usize;
    if !(1..=MAX_FRAME_BYTES).contains(&length) || flags > 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid video frame header",
        ));
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).await?;
    Ok(VideoFrame {
        keyframe: flags == 1,
        captured_ns: u64::from_be_bytes(rest[..8].try_into().expect("fixed header")),
        capture_delay_ns: u64::from_be_bytes(rest[8..16].try_into().expect("fixed header")),
        encode_ns: u64::from_be_bytes(rest[16..24].try_into().expect("fixed header")),
        bytes,
    })
}

/// The caller owns the deadline and must discard the stream after a partial write.
pub async fn write_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &VideoFrame,
) -> io::Result<()> {
    writer.write_all(&frame_header(frame)?).await?;
    writer.write_all(&frame.bytes).await
}

#[derive(Default, Debug)]
pub struct FrameWriteProgress {
    pub header_bytes: usize,
    pub payload_bytes: usize,
}

/// Diagnostic variant that makes bytes accepted before cancellation available to the caller.
pub async fn write_frame_with_progress(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &VideoFrame,
    progress: &mut FrameWriteProgress,
) -> io::Result<()> {
    *progress = FrameWriteProgress::default();
    write_counted(writer, &frame_header(frame)?, &mut progress.header_bytes).await?;
    write_counted(writer, &frame.bytes, &mut progress.payload_bytes).await
}

async fn write_counted(
    writer: &mut (impl AsyncWrite + Unpin),
    mut bytes: &[u8],
    accepted: &mut usize,
) -> io::Result<()> {
    while !bytes.is_empty() {
        let count = writer.write(bytes).await?;
        if count == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        *accepted += count;
        bytes = &bytes[count..];
    }
    Ok(())
}

fn frame_header(frame: &VideoFrame) -> io::Result<[u8; HEADER_BYTES]> {
    if !(1..=MAX_FRAME_BYTES).contains(&frame.bytes.len()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid video frame length",
        ));
    }
    let mut header = [0; HEADER_BYTES];
    header[..4].copy_from_slice(&(frame.bytes.len() as u32).to_be_bytes());
    header[4] = u8::from(frame.keyframe);
    header[5..13].copy_from_slice(&frame.captured_ns.to_be_bytes());
    header[13..21].copy_from_slice(&frame.capture_delay_ns.to_be_bytes());
    header[21..29].copy_from_slice(&frame.encode_ns.to_be_bytes());
    Ok(header)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[tokio::test]
    async fn rejects_bad_length_and_flags_before_allocating_payload() {
        for (length, flags) in [(0u32, 0), (MAX_FRAME_BYTES as u32 + 1, 0), (1, 2)] {
            let mut header = [0; HEADER_BYTES];
            header[..4].copy_from_slice(&length.to_be_bytes());
            header[4] = flags;
            let result = read_frame(&mut Cursor::new(header)).await;
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
    }

    #[tokio::test]
    async fn rejects_truncated_access_unit() {
        let mut header = [0; HEADER_BYTES];
        header[..4].copy_from_slice(&1u32.to_be_bytes());
        let result = read_frame(&mut Cursor::new(header)).await;
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }

    #[tokio::test]
    async fn diagnostic_write_retains_progress_if_cancelled_inside_a_frame() {
        let frame = VideoFrame {
            keyframe: false,
            captured_ns: 42,
            capture_delay_ns: 7,
            encode_ns: 3,
            bytes: vec![2; 16],
        };
        for (capacity, header, payload) in [(5, 5, 0), (HEADER_BYTES + 4, HEADER_BYTES, 4)] {
            let (mut out, _unread) = tokio::io::duplex(capacity);
            let mut progress = FrameWriteProgress::default();
            {
                let mut writing =
                    std::pin::pin!(write_frame_with_progress(&mut out, &frame, &mut progress));
                std::future::poll_fn(|cx| {
                    assert!(std::future::Future::poll(writing.as_mut(), cx).is_pending());
                    std::task::Poll::Ready(())
                })
                .await;
            }
            assert_eq!(
                (progress.header_bytes, progress.payload_bytes),
                (header, payload)
            );
        }
    }
}
