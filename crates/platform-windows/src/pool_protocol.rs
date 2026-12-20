//! Only the watcher selects a target. The client can arm or cancel cleanup
//! over its inherited pipe, never specify a monitor for the watcher to remove.
use std::io::Read;

pub type Target = [u32; 3];
pub const ARM: u8 = 1;
pub const CANCEL: u8 = 2;

pub fn parse(data: &str) -> Option<(String, usize)> {
    let mut lines = data.lines();
    let instance = lines.next()?;
    let upper = instance.to_ascii_uppercase();
    let number = upper.strip_prefix(r"ROOT\DISPLAY\")?;
    let count = lines.next()?.parse().ok()?;
    (number.len() == 4
        && number.bytes().all(|b| b.is_ascii_digit())
        && (1..=16).contains(&count)
        && lines.next().is_none())
    .then(|| (instance.to_owned(), count))
}

// Rendezvous selection keeps a peer on the same target whenever it remains
// available, independent of enumeration order or other occupied connectors.
pub fn preferred(mut targets: Vec<Target>, serial: u32) -> Vec<Target> {
    targets.sort_by_key(|&[_, _, id]| {
        let mut x = ((serial as u64) << 32) | u64::from(id);
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
        x ^ (x >> 31)
    });
    targets
}

pub fn cleanup_required(input: &mut impl Read) -> bool {
    let mut byte = [0];
    if input.read_exact(&mut byte).is_err() || byte != [ARM] {
        return false;
    }
    // A failed attach rolls back its own change. Normal closure and a crash
    // both close the pipe, so neither requires a final successful write.
    input.read_exact(&mut byte).is_err() || byte != [CANCEL]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cleanup_needs_armed_lease_and_handles_broken_parent() {
        for (bytes, expected) in [
            (&[][..], false),
            (&[ARM][..], true),
            (&[ARM, CANCEL][..], false),
            (&[CANCEL][..], false),
        ] {
            assert_eq!(cleanup_required(&mut &bytes[..]), expected);
        }
    }
    #[test]
    fn exact_installer_record_only() {
        assert_eq!(
            parse("ROOT\\DISPLAY\\0005\r\n4\r\n"),
            Some((r"ROOT\DISPLAY\0005".into(), 4))
        );
        for invalid in [
            "ROOT\\DISPLAY\\0005\n0",
            "ROOT\\DISPLAY\\0005\n4\nextra",
            "PCI\\DISPLAY\\0005\n4",
            "ROOT\\DISPLAY\\0\n4",
        ] {
            assert!(parse(invalid).is_none());
        }
    }
    #[test]
    fn unrelated_occupancy_does_not_move_the_preferred_connector() {
        let slots = vec![[1, 0, 7], [1, 0, 191], [1, 0, 42]];
        let mut selected = preferred(slots.clone(), 193);
        assert_eq!(selected, preferred(slots.into_iter().rev().collect(), 193));
        selected.remove(1);
        assert_eq!(preferred(selected.clone(), 193), selected);
    }
}
