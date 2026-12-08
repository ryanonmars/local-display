const MAX_ACCESS_UNIT: usize = 8 * 1024 * 1024;
const MAX_NAL_UNITS: usize = 256;

/// Convert an owned transport payload in place before copying it into an MF buffer.
/// Discard the buffer on error because a valid prefix may have been converted.
pub(super) fn to_annex_b(bytes: &mut [u8], keyframe: bool) -> Option<()> {
    if !(1..=MAX_ACCESS_UNIT).contains(&bytes.len()) {
        return None;
    }
    let mut remaining = bytes;
    let mut count = 0;
    let mut sps = false;
    let mut pps = false;
    let mut slice_type = None;
    while !remaining.is_empty() {
        count += 1;
        if count > MAX_NAL_UNITS {
            return None;
        }
        let (length, data) = remaining.split_first_chunk_mut::<4>()?;
        let (nal, rest) = data.split_at_mut_checked(u32::from_be_bytes(*length) as usize)?;
        let header = *nal.first()?;
        if header & 0x80 != 0 {
            return None;
        }
        match header & 0x1f {
            1 | 5 if slice_type.is_none_or(|kind| kind == header & 0x1f) => {
                slice_type = Some(header & 0x1f);
            }
            7 if keyframe && slice_type.is_none() => sps = true,
            8 if keyframe && slice_type.is_none() => pps = true,
            6 | 9 | 12 => {}
            _ => return None,
        }
        *length = [0, 0, 0, 1];
        remaining = rest;
    }
    match (keyframe, slice_type) {
        (true, Some(5)) if sps && pps => Some(()),
        (false, Some(1)) => Some(()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annex_b_preserves_parameter_sets_and_idr() {
        let mut avcc = [
            0, 0, 0, 2, 0x67, 1, 0, 0, 0, 2, 0x68, 1, 0, 0, 0, 2, 0x65, 1,
        ];
        let annex_b = [
            0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 1, 0, 0, 0, 1, 0x65, 1,
        ];
        assert_eq!(to_annex_b(&mut avcc, true), Some(()));
        assert_eq!(avcc, annex_b);
    }

    #[test]
    fn rejects_invalid_lengths_and_mismatched_keyframe_metadata() {
        assert!(to_annex_b(&mut [0, 0, 0, 2, 0x61], false).is_none());
        assert!(to_annex_b(&mut [0, 0, 0, 1, 0x65], false).is_none());
        assert!(to_annex_b(&mut [0, 0, 0, 1, 0x61], true).is_none());
        let mut access_unit = [0, 0, 0, 3, 0x61, 3, 4];
        assert!(to_annex_b(&mut access_unit, false).is_some());
        assert_eq!(access_unit, [0, 0, 0, 1, 0x61, 3, 4]);
    }
}
