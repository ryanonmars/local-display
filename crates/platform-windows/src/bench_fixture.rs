//! Offline Annex B fixtures generated with an access-unit delimiter per frame.

use crate::h264::to_annex_b;
use std::io;

pub(crate) const MAX_FIXTURE_BYTES: usize = 64 * 1024 * 1024;
const MAX_ACCESS_UNITS: usize = 10_800;
const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

pub(crate) struct AccessUnit {
    pub avcc: Vec<u8>,
    pub keyframe: bool,
}

/// Require AUD boundaries and an independent initial picture so repeating the
/// fixture always begins a fresh group of pictures.
pub(crate) fn parse(bytes: &[u8]) -> io::Result<Vec<AccessUnit>> {
    if bytes.is_empty() || bytes.len() > MAX_FIXTURE_BYTES {
        return Err(invalid("fixture must contain at most 64 MiB of H.264"));
    }
    let mut markers = bytes
        .windows(3)
        .enumerate()
        .filter(|(_, window)| *window == [0, 0, 1])
        .map(|(index, _)| index + 3)
        .peekable();
    let mut units = Vec::new();
    let mut avcc = Vec::new();
    let mut keyframe = false;
    let mut validation = Vec::new();
    while let Some(start) = markers.next() {
        let end = markers.peek().map_or(bytes.len(), |next| *next - 3);
        let mut nal = &bytes[start..end];
        while nal.last() == Some(&0) {
            nal = &nal[..nal.len() - 1];
        }
        let kind = nal.first().ok_or_else(|| invalid("empty H.264 NAL unit"))? & 0x1f;
        if kind == 9 && !avcc.is_empty() {
            finish_unit(
                &mut units,
                std::mem::take(&mut avcc),
                keyframe,
                &mut validation,
            )?;
            keyframe = false;
        }
        if avcc.is_empty() && kind != 9 {
            return Err(invalid("use an access unit delimiter before each frame"));
        }
        if avcc.len() + 4 + nal.len() > MAX_FRAME_BYTES {
            return Err(invalid(
                "fixture frame exceeds the receiver transport limit",
            ));
        }
        keyframe |= kind == 5;
        avcc.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        avcc.extend_from_slice(nal);
    }
    finish_unit(&mut units, avcc, keyframe, &mut validation)?;
    Ok(units)
}

fn finish_unit(
    units: &mut Vec<AccessUnit>,
    avcc: Vec<u8>,
    keyframe: bool,
    validation: &mut Vec<u8>,
) -> io::Result<()> {
    if units.len() == MAX_ACCESS_UNITS {
        return Err(invalid("fixture contains more than 10,800 frames"));
    }
    validation.clear();
    validation.extend_from_slice(&avcc);
    if to_annex_b(validation, keyframe).is_none() || (units.is_empty() && !keyframe) {
        return Err(invalid(
            "fixture must start with an independent IDR and have one picture per AUD",
        ));
    }
    units.push(AccessUnit { avcc, keyframe });
    Ok(())
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &[u8] = &[
        0, 0, 0, 1, 0x09, 0xf0, 0, 0, 0, 1, 0x67, 0x80, 0, 0, 0, 1, 0x68, 0x80, 0, 0, 1, 0x65,
        0x80, 0, 0, 0, 1, 0x09, 0xf0, 0, 0, 1, 0x61, 0x80,
    ];

    #[test]
    fn converts_aud_delimited_annex_b_to_transport_access_units() {
        let units = parse(FIXTURE).unwrap();
        assert_eq!(units.len(), 2);
        assert!(units[0].keyframe);
        assert!(!units[1].keyframe);
        assert_eq!(
            units[1].avcc,
            [0, 0, 0, 2, 0x09, 0xf0, 0, 0, 0, 2, 0x61, 0x80]
        );
    }

    #[test]
    fn requires_first_idr_and_aud_boundaries() {
        assert!(parse(&FIXTURE[6..]).is_err());
        assert!(parse(&FIXTURE[23..]).is_err());
        assert!(parse(&[]).is_err());
    }
}
