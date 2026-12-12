use super::{Display, NativeDisplay, read_displays};
use std::{
    fmt,
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
};

// Keep the native owner on the creating thread. Serialize topology writes and
// final release here even if a drag or a saved placement is still in flight.
static LEASE: Mutex<Option<Lease>> = Mutex::new(None);
static LEASE_GENERATION: AtomicU64 = AtomicU64::new(0);

pub(super) struct Lease {
    id: u32,
    serial: u32,
    generation: u64,
    undo: Option<Undo>,
}

struct Undo {
    origin: (i32, i32),
    applied: Vec<Display>,
}

impl Lease {
    pub(super) fn editable_generation(&self, entry: &NativeDisplay) -> Option<u64> {
        (entry.id == self.id
            && entry.serial == self.serial
            && entry.vendor == 0xf405
            && entry.model == 1
            && !entry.built_in
            && !entry.main
            && entry.mirrors == 0)
            .then_some(self.generation)
    }
}

fn lease_lock() -> MutexGuard<'static, Option<Lease>> {
    LEASE.lock().unwrap_or_else(|error| error.into_inner())
}

pub(crate) fn register_lease(id: u32, serial: u32) {
    let mut lease = lease_lock();
    *lease = Some(Lease {
        id,
        serial,
        generation: LEASE_GENERATION.fetch_add(1, Ordering::Relaxed) + 1,
        undo: None,
    });
}

pub(crate) fn retire_lease(id: u32) {
    let mut lock = lease_lock();
    let Some(mut lease) = lock.take() else {
        return;
    };
    LEASE_GENERATION.fetch_add(1, Ordering::Relaxed);
    // Never undo an external change or move another monitor while releasing.
    // Release the virtual owner even if WindowServer rejects restoration.
    if lease.id == id
        && let Some(Undo { origin, applied }) = lease.undo.take()
        && let Err(error) = apply(&lease, &applied, origin)
    {
        eprintln!("Skipped restoring the temporary display position. {error}");
    }
}

unsafe extern "C" {
    fn ld_display_generation(value: *mut u64) -> bool;
}

/// Cheap change hint after the first call. Fall back to periodic reads when
/// registration fails or the application doesn't run an event loop.
pub fn generation() -> Option<u64> {
    let mut value = 0;
    // SAFETY: Native code writes one value. The process-lifetime callback
    // retains no Rust state or pointers.
    unsafe { ld_display_generation(&mut value) }
        .then(|| value.wrapping_add(LEASE_GENERATION.load(Ordering::Relaxed)))
}

/// Read on a worker to keep WindowServer calls off the UI thread.
pub fn snapshot() -> Option<Vec<Display>> {
    read_displays(lease_lock().as_ref())
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum MoveError {
    NotOwned,
    Changed,
    InvalidLayout,
    Helper,
    Rejected(i32),
    Unconfirmed,
}

impl fmt::Display for MoveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotOwned => "Only the active extended display can be moved.",
            Self::Changed => "The display layout changed. Please try again.",
            Self::InvalidLayout => "Keep displays touching along an edge without overlapping.",
            Self::Helper => "Couldn’t verify the display helper. Please try again.",
            Self::Rejected(code) => {
                return write!(f, "macOS rejected the display position (Quartz {code}).");
            }
            Self::Unconfirmed => {
                "macOS did not confirm the requested display position. Check Display Settings."
            }
        })
    }
}

impl std::error::Error for MoveError {}

/// Move only our own extension. Pass the full, unmodified pre-drag snapshot.
/// Receive the observed topology on success. Refresh from Quartz on any error.
pub fn move_extension(
    expected: &[Display],
    id: u32,
    x: i32,
    y: i32,
) -> Result<Vec<Display>, MoveError> {
    let mut lock = lease_lock();
    let lease = lock
        .as_mut()
        .filter(|l| l.id == id)
        .ok_or(MoveError::NotOwned)?;
    let index = expected
        .iter()
        .position(|d| d.id == id && d.lease_id == Some(lease.generation))
        .ok_or(MoveError::NotOwned)?;
    let placement = apply(lease, expected, (x, y))?;
    // On a user-initiated move after a change in System Settings the new
    // baseline is the external layout, never one from a previous topology.
    let origin = lease
        .undo
        .as_ref()
        .filter(|undo| undo.applied == expected)
        .map_or(
            (expected[index].x as i32, expected[index].y as i32),
            |undo| undo.origin,
        );
    lease.undo = (origin != (x, y)).then(|| Undo {
        origin,
        applied: placement.clone(),
    });
    Ok(placement)
}

fn apply(
    lease: &Lease,
    expected: &[Display],
    (x, y): (i32, i32),
) -> Result<Vec<Display>, MoveError> {
    let mut requested = read_displays(Some(lease)).ok_or(MoveError::Changed)?;
    if requested != expected {
        return Err(MoveError::Changed);
    }
    let moving = requested
        .iter_mut()
        .find(|d| d.id == lease.id && d.lease_id == Some(lease.generation))
        .ok_or(MoveError::NotOwned)?;
    if (moving.x, moving.y) == (x as f32, y as f32) {
        return Ok(requested);
    }
    (moving.x, moving.y) = (x as f32, y as f32);
    if !connected(&requested) {
        return Err(MoveError::InvalidLayout);
    }
    super::mover::request(lease.id, lease.serial, x, y, expected)?;
    // Quartz can silently normalize gaps and adjust unspecified origins.
    read_displays(Some(lease))
        .filter(|live| *live == requested)
        .ok_or(MoveError::Unconfirmed)
}

// Check every rectangle independently of UI hit testing or saved preferences.
// The first display in a native snapshot is the main display. One shared
// corner cannot pass a pointer, and moving a bridge must not isolate a screen.
pub(super) fn connected(displays: &[Display]) -> bool {
    if displays.is_empty() || displays.len() > 64 {
        return false;
    }
    let mut edges = [0u64; 64];
    for (i, a) in displays.iter().enumerate() {
        for (j, b) in displays.iter().enumerate().take(i) {
            let horizontal = (a.x + a.width).min(b.x + b.width) - a.x.max(b.x);
            let vertical = (a.y + a.height).min(b.y + b.height) - a.y.max(b.y);
            if horizontal > 0. && vertical > 0. {
                return false;
            }
            if (horizontal == 0. && vertical > 0.) || (vertical == 0. && horizontal > 0.) {
                edges[i] |= 1 << j;
                edges[j] |= 1 << i;
            }
        }
    }
    let mut reached = 0;
    let mut pending = 1u64;
    while pending != 0 {
        let next = pending.trailing_zeros() as usize;
        reached |= 1 << next;
        pending = (pending | edges[next]) & !reached;
    }
    reached.count_ones() as usize == displays.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display_topology::observations;

    #[test]
    fn bridge_display_cannot_overlap_leave_an_island_or_use_corner_contact() {
        let mut entries = [NativeDisplay::default(); 3];
        for (index, entry) in entries.iter_mut().enumerate() {
            entry.id = index as u32 + 1;
            entry.main = index == 0;
            entry.width = 1600.;
            entry.height = 900.;
            entry.x = 1600. * index as f32;
        }
        let mut displays = observations(&mut entries);
        for (x, y, valid) in [
            (1600., 0., true),
            (1600., -120., true),
            (1600., 900., false),
            (-1600., 0., false),
            (1601., 0., false),
            (0., 900., false),
        ] {
            displays[1].x = x;
            displays[1].y = y;
            assert_eq!(connected(&displays), valid, "bridge at {x}, {y}");
        }
    }

    #[test]
    fn ownership_requires_the_live_virtual_descriptor() {
        let lease = Lease {
            id: 17,
            serial: 45,
            generation: 3,
            undo: None,
        };
        let leased = NativeDisplay {
            id: 17,
            serial: 45,
            vendor: 0xf405,
            model: 1,
            independent: true,
            ..Default::default()
        };
        assert_eq!(lease.editable_generation(&leased), Some(3));
        for other in [
            NativeDisplay { id: 18, ..leased },
            NativeDisplay {
                vendor: 0,
                ..leased
            },
            NativeDisplay {
                serial: 1,
                ..leased
            },
            NativeDisplay {
                main: true,
                ..leased
            },
            NativeDisplay {
                mirrors: 2,
                ..leased
            },
            NativeDisplay {
                built_in: true,
                ..leased
            },
        ] {
            assert_eq!(lease.editable_generation(&other), None);
        }
    }
}
