//! Bounded, zero-copy AVCC validation shared by the Apple receivers.

const MAX_ACCESS_UNIT: usize = 8 * 1024 * 1024;
const MAX_NAL_UNITS: usize = 256;

#[derive(Debug, thiserror::Error)]
#[error("malformed H.264 access unit")]
pub struct MalformedAccessUnit;

pub struct AccessUnit<'a> {
    pub video_bytes: &'a [u8],
    pub sps: &'a [u8],
    pub pps: &'a [u8],
}

impl<'a> AccessUnit<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self, MalformedAccessUnit> {
        if bytes.is_empty() || bytes.len() > MAX_ACCESS_UNIT {
            return Err(MalformedAccessUnit);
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
                .ok_or(MalformedAccessUnit)?;
            let (nal, remaining) = rest
                .split_at_checked(u32::from_be_bytes(*length) as usize)
                .ok_or(MalformedAccessUnit)?;
            let (&header, _) = nal.split_first().ok_or(MalformedAccessUnit)?;
            count += 1;
            if count > MAX_NAL_UNITS || header & 0x80 != 0 {
                return Err(MalformedAccessUnit);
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
                        return Err(MalformedAccessUnit);
                    }
                    saw_slice = true;
                    saw_idr = is_idr;
                    video_started = true;
                }
                6 | 9 | 12 => video_started = true,
                _ => return Err(MalformedAccessUnit),
            }
            pending = remaining;
        }

        if !saw_slice
            || saw_idr != (!unit.sps.is_empty() && !unit.pps.is_empty())
            || unit.sps.is_empty() != unit.pps.is_empty()
        {
            return Err(MalformedAccessUnit);
        }
        Ok(unit)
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
