//! Diagnostic intervention downstream of VideoToolbox. Vary either the burst
//! distribution or sustained H.264 filler load without changing coded pictures.
//! Excluded from release builds. Only the explicit signed trial CLI opts in.
use display_transport::video::{MAX_FRAME_BYTES, VideoFrame};

const SLOTS: usize = 60;
const PER_SLOT: usize = 6_000;
const PROBE_SLOT: usize = 30;

pub(super) struct BurstTrial {
    order: Option<[u8; 4]>,
    index: usize,
    load_start: Option<u64>,
    vary_load: bool,
}

impl BurstTrial {
    pub(super) fn from_environment() -> Self {
        let (order, vary_load) =
            if std::env::args_os().nth(1).as_deref() == Some("--trial-offer".as_ref()) {
                match std::env::var("LOCAL_DISPLAY_FILLER_ORDER").as_deref() {
                    Ok("ABBA") => (Some(*b"ABBA"), false),
                    Ok("BAAB") => (Some(*b"BAAB"), false),
                    Ok("load-ABBA") => (Some(*b"ABBA"), true),
                    Ok("load-BAAB") => (Some(*b"BAAB"), true),
                    _ => (None, false),
                }
            } else {
                (None, false)
            };
        Self {
            order,
            index: 0,
            load_start: None,
            vary_load,
        }
    }

    pub(super) fn apply(&mut self, mut frame: VideoFrame) -> std::io::Result<VideoFrame> {
        let Some(order) = self.order else {
            return Ok(frame);
        };
        if self.vary_load {
            // Equal time, not equal frame count. A blocked sender must not
            // prolong the intervention. Never catch up omitted padding.
            let start = *self.load_start.get_or_insert(frame.captured_ns);
            let block = frame.captured_ns.saturating_sub(start) / 5_000_000_000;
            let added = if order[(block % 4) as usize] == b'B' {
                32_000
            } else {
                0
            };
            Self::pad(&mut frame, added)?;
            tracing::trace!(frame_id = frame.captured_ns, block, added, "load trial");
            return Ok(frame);
        }
        let block = self.index / SLOTS;
        let slot = self.index % SLOTS;
        self.index += 1;
        let burst = order[block % order.len()] == b'B';
        let added = match (burst, slot) {
            (false, _) => PER_SLOT,
            (true, PROBE_SLOT) => PER_SLOT * SLOTS,
            _ => 0,
        };
        Self::pad(&mut frame, added)?;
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

    fn pad(frame: &mut VideoFrame, added: usize) -> std::io::Result<()> {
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
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_uses_elapsed_capture_time_without_backfilling_after_gaps() {
        let mut trial = BurstTrial {
            order: Some(*b"ABBA"),
            index: 0,
            load_start: None,
            vary_load: true,
        };
        for (seconds, added) in [(0, 0), (5, 32000), (14, 32000), (15, 0), (25, 32000)] {
            let input = [0, 0, 0, 2, 0x41, 0x80];
            let frame = trial
                .apply(VideoFrame {
                    captured_ns: 3_000_000_000 + seconds * 1_000_000_000,
                    capture_delay_ns: 0,
                    encode_ns: 0,
                    keyframe: false,
                    bytes: input.to_vec(),
                })
                .unwrap();
            assert!(frame.bytes.starts_with(&input));
            assert_eq!(frame.bytes.len(), input.len() + added);
        }
    }

    #[test]
    fn same_budget_unchanged_picture_and_one_burst_per_b_block() {
        let mut trial = BurstTrial {
            order: Some(*b"ABBA"),
            index: 0,
            load_start: None,
            vary_load: false,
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
