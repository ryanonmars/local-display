//! Quartz display geometry and leased-display placement in desktop points.

mod mover;
mod placement;
use std::collections::BTreeMap;

pub(crate) use mover::current_mode;
pub use mover::run_move_helper;
pub use placement::{MoveError, generation, move_extension, snapshot};
pub(crate) use placement::{create_lease, retire_lease};

#[derive(Clone, Debug, PartialEq)]
pub struct Display {
    pub id: u32,
    /// Local preference key from the built-in flag and monitor descriptors.
    /// Serial-less external monitors have no safe key. Check for duplicates
    /// before persisting, and never treat this as a peer identity.
    pub stable_id: Option<u128>,
    /// Only editable for this generation of the current process's own lease.
    pub lease_id: Option<u64>,
    pub name: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Zero when Quartz has no usable current mode for this display.
    pub pixel_width: u32,
    pub pixel_height: u32,
    /// The current mode's nominal rate, when Quartz reports a fixed value.
    pub refresh_millihertz: Option<u32>,
    pub main: bool,
    pub mirrors: Option<u32>,
}

impl Display {
    pub fn is_built_in(&self) -> bool {
        self.stable_id.is_some_and(|id| id >> 96 == 1)
    }

    pub fn is_local_extension(&self) -> bool {
        self.stable_id
            .is_some_and(|id| id >> 32 == 0xf405_0000_0001)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NativeDisplay {
    id: u32,
    pixel_width: u32,
    pixel_height: u32,
    mirrors: u32,
    refresh_hz: f64,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    main: bool,
    built_in: bool,
    independent: bool,
    vendor: u32,
    model: u32,
    serial: u32,
}

unsafe extern "C" {
    fn ld_display_topology(entries: *mut NativeDisplay, capacity: u32) -> u32;
    fn ld_open_display_settings() -> bool;
}

/// Opens the Displays pane in the native macOS settings app.
pub fn open_display_settings() -> bool {
    // SAFETY: The native function takes no pointers and just dispatches a URL.
    unsafe { ld_open_display_settings() }
}

fn read_displays(leases: &BTreeMap<u32, placement::Lease>) -> Option<Vec<Display>> {
    let mut entries = [NativeDisplay::default(); 64];
    // SAFETY: The writable buffer holds the stated number of C-layout entries.
    let count = unsafe { ld_display_topology(entries.as_mut_ptr(), entries.len() as u32) };
    let entries = entries.get_mut(..count as usize)?;
    if entries.is_empty() {
        return None;
    }
    let mut displays = observations(entries);
    if !leases.is_empty() && entries.iter().all(|entry| entry.independent) {
        for (entry, display) in entries.iter().zip(&mut displays) {
            display.lease_id = leases
                .get(&entry.id)
                .and_then(|lease| lease.editable_generation(entry));
            if display.lease_id.is_some()
                && display.pixel_width == 0
                && let Some((width, height, rate)) = current_mode(display.id)
            {
                display.pixel_width = width;
                display.pixel_height = height;
                display.refresh_millihertz = Some(rate);
            }
        }
    }
    Some(displays)
}

fn observations(entries: &mut [NativeDisplay]) -> Vec<Display> {
    entries.sort_unstable_by_key(|entry| (!entry.main, entry.id));
    entries
        .iter()
        .enumerate()
        .map(|(index, entry)| Display {
            id: entry.id,
            stable_id: (entry.built_in || (entry.vendor != 0 && entry.serial != 0)).then_some(
                u128::from(entry.built_in) << 96
                    | u128::from(entry.vendor) << 64
                    | u128::from(entry.model) << 32
                    | u128::from(entry.serial),
            ),
            lease_id: None,
            // Quartz provides display geometry and built-in status without
            // synchronously enumerating NSScreen or using a private naming API.
            name: if entry.built_in {
                "Built-in display".into()
            } else {
                format!("Display {}", index + 1)
            },
            x: entry.x,
            y: entry.y,
            width: entry.width,
            height: entry.height,
            pixel_width: entry.pixel_width,
            pixel_height: entry.pixel_height,
            refresh_millihertz: nominal_refresh_millihertz(entry.refresh_hz),
            main: entry.main,
            mirrors: (entry.mirrors != 0).then_some(entry.mirrors),
        })
        .collect()
}

fn nominal_refresh_millihertz(hertz: f64) -> Option<u32> {
    let millihertz = (hertz * 1000.).round();
    (1. ..=f64::from(u32::MAX))
        .contains(&millihertz)
        .then_some(millihertz as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_refresh_only_for_usable_nominal_modes() {
        let mut raw = [
            NativeDisplay {
                id: 1,
                refresh_hz: 59.94,
                ..Default::default()
            },
            NativeDisplay {
                id: 2,
                ..Default::default()
            },
            NativeDisplay {
                id: 3,
                refresh_hz: -1.,
                ..Default::default()
            },
            NativeDisplay {
                id: 4,
                refresh_hz: f64::NAN,
                ..Default::default()
            },
            NativeDisplay {
                id: 5,
                refresh_hz: f64::INFINITY,
                ..Default::default()
            },
            NativeDisplay {
                id: 6,
                refresh_hz: f64::from(u32::MAX),
                ..Default::default()
            },
        ];
        let rates = observations(&mut raw)
            .into_iter()
            .map(|display| display.refresh_millihertz)
            .collect::<Vec<_>>();

        assert_eq!(rates, [Some(59_940), None, None, None, None, None]);
    }

    #[test]
    fn layout_preserves_quartz_origins_and_keeps_pixels_separate() {
        let mut raw = [
            NativeDisplay {
                id: 8,
                x: -1920.,
                y: -120.,
                width: 1920.,
                height: 1080.,
                ..Default::default()
            },
            NativeDisplay {
                id: 2,
                width: 1800.,
                height: 1169.,
                pixel_width: 3600,
                pixel_height: 2338,
                main: true,
                built_in: true,
                ..Default::default()
            },
        ];
        let displays = observations(&mut raw);

        assert_eq!(displays[0].name, "Built-in display");
        assert!(displays[0].main);
        assert_eq!((displays[0].width, displays[0].pixel_width), (1800., 3600));
        assert_eq!((displays[1].x, displays[1].y), (-1920., -120.));
        assert_eq!((displays[1].pixel_width, displays[1].pixel_height), (0, 0));
    }

    #[test]
    fn hardware_mirror_secondary_keeps_its_source() {
        let mut raw = [
            NativeDisplay {
                id: 2,
                main: true,
                ..Default::default()
            },
            NativeDisplay {
                id: 3,
                mirrors: 2,
                ..Default::default()
            },
        ];
        let displays = observations(&mut raw);

        assert_eq!(displays[0].mirrors, None);
        assert_eq!(displays[1].mirrors, Some(2));
        assert_ne!(displays[0].name, displays[1].name);
    }

    #[test]
    fn persistence_keys_exclude_transient_display_ids_and_ambiguous_monitors() {
        let monitor = NativeDisplay {
            id: 4,
            model: 3,
            vendor: 5,
            serial: 27,
            ..Default::default()
        };
        let mut raw = [
            monitor,
            NativeDisplay { id: 7, ..monitor },
            NativeDisplay {
                id: 8,
                serial: 0,
                ..monitor
            },
            NativeDisplay {
                id: 9,
                built_in: true,
                serial: 0,
                ..monitor
            },
        ];
        let displays = observations(&mut raw);
        assert!(displays[0].stable_id.is_some());
        assert_eq!(displays[0].stable_id, displays[1].stable_id);
        assert_eq!(displays[2].stable_id, None);
        assert!(displays[3].stable_id.is_some());
        assert!(displays.iter().all(|d| d.lease_id.is_none()));
    }

    #[test]
    #[ignore = "requires a native macOS desktop"]
    fn reads_live_quartz_topology_off_the_ui_thread() {
        let displays = std::thread::spawn(snapshot)
            .join()
            .expect("snapshot worker panicked")
            .expect("Quartz topology unavailable");
        let main = displays.first().expect("main display missing");

        assert!(main.main);
        assert_eq!((main.x, main.y), (0., 0.));
        assert!(displays.iter().all(|d| d.width > 0. && d.height > 0.));
        assert!(displays.iter().all(|d| d.mirrors.is_none_or(|source| {
            source != d.id && displays.iter().any(|other| other.id == source)
        })));
        for display in displays {
            println!(
                "{} at ({}, {}), {} × {} points, {} × {} pixels",
                display.name,
                display.x,
                display.y,
                display.width,
                display.height,
                display.pixel_width,
                display.pixel_height
            );
        }
    }
}
