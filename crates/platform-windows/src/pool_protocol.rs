//! Only the watcher selects a target. The client can arm or cancel cleanup
//! over its inherited pipe, never specify a monitor for the watcher to remove.
use std::{collections::BTreeSet, io::Read};

pub type Target = [u32; 3];
pub const ARM: u8 = 1;
pub const CANCEL: u8 = 2;

pub(crate) struct Pool {
    pub reported: BTreeSet<Target>,
    pub recovered: BTreeSet<Target>,
    pub available: BTreeSet<Target>,
    pub enabled: BTreeSet<Target>,
}

impl Pool {
    // A target can have multiple candidate sources. One active path
    // excludes every alternative path for that connector.
    pub fn classify(
        paths: impl IntoIterator<Item = (Target, bool, bool)>,
        mut present: impl FnMut(Target) -> bool,
    ) -> Self {
        let mut reported = BTreeSet::new();
        let mut available = BTreeSet::new();
        let mut enabled = BTreeSet::new();
        for (id, connected, active) in paths {
            reported.insert(id);
            if connected {
                available.insert(id);
            }
            if active {
                enabled.insert(id);
            }
        }
        let recovered: BTreeSet<_> = reported
            .difference(&available)
            .copied()
            .filter(|id| !enabled.contains(id) && present(*id))
            .collect();
        available.extend(&recovered);
        Self {
            reported,
            recovered,
            available,
            enabled,
        }
    }

    pub fn inactive(&self) -> impl Iterator<Item = Target> {
        self.available.difference(&self.enabled).copied()
    }
}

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

// The three little-endian words are returned by our helper over stdout.
// EOF before a reply means the helper may instead have written to stderr.
pub fn read_target(input: &mut impl Read) -> Result<Target, String> {
    let mut data = [0u8; 12];
    let mut received = 0;
    while received < data.len() {
        match input.read(&mut data[received..]) {
            Ok(0) => {
                return Err(format!(
                    "Monitor watcher closed its reply pipe after {received} of 12 bytes."
                ));
            }
            Ok(n) => received += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(format!(
                    "Monitor watcher reply failed after {received} bytes: {e}"
                ));
            }
        }
    }
    Ok(std::array::from_fn(|i| {
        u32::from_le_bytes(data[4 * i..4 * i + 4].try_into().unwrap())
    }))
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
    fn four_slots_are_counted_once_and_only_confirmed_idle_monitors_can_be_leased() {
        let ids = [1, 4, 9, 15].map(|id| [7, 0, id]);
        let active = Pool::classify(ids.map(|id| (id, true, true)), |_| false);
        assert_eq!(active.enabled.len(), 4);
        assert_eq!(active.inactive().count(), 0);
        let idle = Pool::classify(ids.map(|id| (id, true, false)), |_| false);
        assert_eq!(idle.inactive().collect::<Vec<_>>(), ids);
        let mixed = Pool::classify(
            [
                (ids[0], true, true),
                (ids[0], true, false),
                (ids[1], false, false),
                (ids[2], false, false),
                (ids[3], true, false),
            ],
            |id| id == ids[2],
        );
        assert_eq!(mixed.reported.len(), 4);
        assert_eq!(mixed.available.len(), 3);
        assert_eq!(mixed.recovered, BTreeSet::from([ids[2]]));
        assert_eq!(mixed.inactive().collect::<Vec<_>>(), [ids[2], ids[3]]);
    }

    #[test]
    fn watcher_reply_distinguishes_missing_and_partial_ids() {
        let bytes: Vec<_> = [2u32, 0, 301]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        assert_eq!(read_target(&mut bytes.as_slice()).unwrap(), [2, 0, 301]);
        for n in 0..12 {
            assert!(
                read_target(&mut &bytes[..n])
                    .unwrap_err()
                    .contains(&format!("after {n} of 12"))
            );
        }
    }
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
