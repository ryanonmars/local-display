//! Diagnostic intervention downstream of VideoToolbox. Move the same amount
//! of H.264 filler data between slots without altering any coded pictures.
//! Excluded from release builds. Only the explicit signed trial CLI opts in.
use display_transport::video::{MAX_FRAME_BYTES, VideoFrame};

const SLOTS: usize = 60;
const PER_SLOT: usize = 6_000;
const PROBE_SLOT: usize = 30;

pub(super) struct BurstTrial {
    order: Option<[u8; 4]>,
    index: usize,
}

impl BurstTrial {
    pub(super) fn from_environment() -> Self {
        let order = if std::env::args_os().nth(1).as_deref() == Some("--trial-offer".as_ref()) {
            match std::env::var("LOCAL_DISPLAY_FILLER_ORDER").as_deref() {
                Ok("ABBA") => Some(*b"ABBA"),
                Ok("BAAB") => Some(*b"BAAB"),
                _ => None,
            }
        } else {
            None
        };
        Self { order, index: 0 }
    }

    pub(super) fn apply(&mut self, mut frame: VideoFrame) -> std::io::Result<VideoFrame> {
        let Some(order) = self.order else {
            return Ok(frame);
        };
        let block = self.index / SLOTS;
        let slot = self.index % SLOTS;
        self.index += 1;
        let burst = order[block % order.len()] == b'B';
        let added = match (burst, slot) {
            (false, _) => PER_SLOT,
            (true, PROBE_SLOT) => PER_SLOT * SLOTS,
            _ => 0,
        };
        if added > 0 {
            let end = frame.bytes.len() + added;
            if end > MAX_FRAME_BYTES {
                return Err(std::io::Error::other(
                    "filler would exceed video frame limit",
                ));
            }
            // AVCC, NAL unit type 12, filler_ff_byte*, rbsp_trailing_bits.
            frame
                .bytes
                .extend_from_slice(&((added - 4) as u32).to_be_bytes());
            frame.bytes.push(0x0c);
            frame.bytes.resize(end - 1, 0xff);
            frame.bytes.push(0x80);
        }
        tracing::trace!(
            frame_id = frame.captured_ns,
            block,
            slot,
            burst,
            added,
            "filler trial"
        );
        Ok(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_budget_unchanged_picture_and_one_burst_per_b_block() {
        let mut trial = BurstTrial {
            order: Some(*b"ABBA"),
            index: 0,
        };
        let input = [0, 0, 0, 2, 0x41, 0x80];
        for expected_count in [60, 1, 1, 60, 60] {
            let (mut bytes, mut count) = (0, 0);
            for slot in 0..SLOTS {
                let frame = trial
                    .apply(VideoFrame {
                        keyframe: false,
                        captured_ns: slot as u64,
                        capture_delay_ns: 0,
                        encode_ns: 0,
                        bytes: input.to_vec(),
                    })
                    .unwrap();
                assert_eq!(frame.captured_ns, slot as u64);
                assert!(!frame.keyframe);
                let filler = frame.bytes.strip_prefix(&input).unwrap();
                if !filler.is_empty() {
                    assert!(expected_count == 60 || slot == PROBE_SLOT);
                    assert_eq!(&filler[..4], &((filler.len() - 4) as u32).to_be_bytes());
                    assert_eq!(filler[4], 12);
                    assert!(filler[5..filler.len() - 1].iter().all(|&b| b == 0xff));
                    assert_eq!(filler.last(), Some(&128));
                    bytes += filler.len();
                    count += 1;
                }
            }
            assert_eq!((bytes, count), (360_000, expected_count));
        }
    }
}
