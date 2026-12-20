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

#[derive(Default)]
pub(crate) struct ParameterSets {
    sps: Vec<u8>,
    pps: Vec<u8>,
}

fn start_code(data: &[u8]) -> Option<usize> {
    data.windows(3).position(|bytes| bytes == [0, 0, 1])
}

fn append_nal(output: &mut Vec<u8>, nal: &[u8]) {
    output.extend_from_slice(&(nal.len() as u32).to_be_bytes());
    output.extend_from_slice(nal);
}

impl ParameterSets {
    /// Hardware encoders may return parameter sets in MF_MT_MPEG_SEQUENCE_HEADER
    /// or inline. Apple receivers expect exactly one pair before each IDR.
    pub(crate) fn convert(
        &mut self,
        bytes: &[u8],
    ) -> Result<Option<(Vec<u8>, bool)>, &'static str> {
        if bytes.len() > MAX_ACCESS_UNIT {
            return Err("Oversized encoder output");
        }
        let first = start_code(bytes).ok_or("Expected Annex B encoder output")?;
        if bytes[..first].iter().any(|&byte| byte != 0) {
            return Err("Invalid Annex B prefix");
        }
        let mut rest = &bytes[first + 3..];
        let mut payload = Vec::with_capacity(bytes.len());
        let mut idr = None;
        let mut remaining_units = MAX_NAL_UNITS;
        loop {
            let end = start_code(rest);
            let mut nal = &rest[..end.unwrap_or(rest.len())];
            while let Some(trimmed) = nal.strip_suffix(&[0]) {
                nal = trimmed;
            }
            let header = *nal.first().ok_or("Empty NAL")?;
            if remaining_units == 0 || header & 0x80 != 0 {
                return Err("Invalid H.264 encoder output");
            }
            remaining_units -= 1;
            match header & 31 {
                7 if (4..=65535).contains(&nal.len()) => self.sps = nal.to_vec(),
                8 if (2..=65535).contains(&nal.len()) => self.pps = nal.to_vec(),
                1 | 5 => {
                    let sync = header & 31 == 5;
                    if idr.is_some_and(|prior| prior != sync) {
                        return Err("Mixed slice types");
                    }
                    if idr.is_none() && sync {
                        if self.sps.is_empty() || self.pps.is_empty() {
                            return Err("Missing H.264 parameter sets");
                        }
                        append_nal(&mut payload, &self.sps);
                        append_nal(&mut payload, &self.pps);
                    }
                    idr = Some(sync);
                    append_nal(&mut payload, nal);
                }
                6 | 9 | 12 => {}
                _ => return Err("Unsupported H.264 NAL unit"),
            }
            let Some(end) = end else { break };
            rest = &rest[end + 3..];
        }
        if payload.len() > MAX_ACCESS_UNIT {
            return Err("Oversized H.264 frame");
        }
        Ok(idr.map(|keyframe| (payload, keyframe)))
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
    #[test]
    fn encoder_repeats_parameter_sets_only_on_keyframes() {
        let mut sets = ParameterSets::default();
        let headers = [0, 0, 0, 1, 0x67, 1, 2, 3, 0, 0, 1, 0x68, 4];
        assert!(sets.convert(&headers).unwrap().is_none());
        for kind in [5, 1, 5] {
            let (mut bytes, sync) = sets.convert(&[0, 0, 1, kind, 9]).unwrap().unwrap();
            assert_eq!(kind == 5, sync);
            assert_eq!(to_annex_b(&mut bytes, sync), Some(()));
        }
        assert!(sets.convert(&[0, 0, 1]).is_err());
    }
}
