//! A process-owned macOS virtual display with one fixed mode.

use display_protocol::{REFRESH_RATES, STANDARD_RESOLUTIONS, TABLET_EXTENSIONS};
use std::{
    error::Error,
    ffi::{c_int, c_void},
    fmt,
    fs::{File, OpenOptions},
    os::unix::fs::OpenOptionsExt,
    ptr::{self, NonNull},
    sync::{Arc, Mutex, Weak},
};

static PROCESS_LEASE: Mutex<Weak<File>> = Mutex::new(Weak::new());
const ACTIVATION_TIMEOUT: c_int = 5;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DisplayObservation {
    display_id: u32,
    /// Backing pixels reported by the current Quartz mode.
    pub width: u32,
    pub height: u32,
    /// Global desktop bounds in logical points.
    pub logical_width: u32,
    pub logical_height: u32,
    x: f64,
    y: f64,
    refresh_hz: f64,
}

unsafe extern "C" {
    fn display_virtual_create(
        width: u32,
        height: u32,
        refresh_hz: u32,
        scale: u32,
        base_serial: u32,
        serial_out: *mut u32,
        info: *mut DisplayObservation,
        owner_out: *mut *mut c_void,
    ) -> c_int;
    fn display_virtual_inspect(display_id: u32, info: *mut DisplayObservation) -> bool;
    fn display_virtual_release(owner: *mut c_void);
    fn display_virtual_wait_removed(display_id: u32) -> bool;
}

impl DisplayObservation {
    /// Read live display geometry, including fresh mode metadata when this
    /// process enumerated the display list before the lease was allocated.
    pub fn read(display_id: u32) -> Result<Self, VirtualDisplayError> {
        let mut info = Self::default();
        // SAFETY: The output is writable and the display ID is passed by value.
        if unsafe { display_virtual_inspect(display_id, &mut info) } {
            if info.width == 0 {
                let (width, height, rate) = crate::display_topology::current_mode(display_id)
                    .ok_or(VirtualDisplayError::InvalidTopology)?;
                info.width = width;
                info.height = height;
                info.refresh_hz = f64::from(rate) / 1000.;
            }
            Ok(info)
        } else {
            Err(VirtualDisplayError::InvalidTopology)
        }
    }

    pub fn origin(self) -> (f64, f64) {
        (self.x, self.y)
    }

    pub fn refresh_hz(self) -> Option<f64> {
        (self.refresh_hz > 0.0).then_some(self.refresh_hz)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DisplayMode {
    width: u32,
    height: u32,
    refresh_hz: u32,
}

impl DisplayMode {
    // macOS persists an ICC profile per identity. Reserve 12 bits for each
    // dimension and one for the rate. Keep every original serial. WindowServer
    // can restore the previous 1x mode over a newly requested 2x mode, so the
    // alternate workspace gets one deterministic variant (bit 25).
    fn serial(self, scale: u32) -> u32 {
        let variant = u32::from(scale != self.legacy_scale());
        0x4c00_0000
            | variant << 25
            | self.width << 13
            | self.height << 1
            | u32::from(self.refresh_hz == 60)
    }

    fn legacy_scale(self) -> u32 {
        if matches!(self.width, 2732 | 3840) {
            2
        } else {
            1
        }
    }

    pub fn new(width: u32, height: u32, refresh_hz: u32) -> Result<Self, VirtualDisplayError> {
        if !STANDARD_RESOLUTIONS
            .into_iter()
            .chain(TABLET_EXTENSIONS)
            .any(|(w, h)| (width, height) == (u32::from(w), u32::from(h)))
            || !REFRESH_RATES.contains(&refresh_hz.saturating_mul(1000))
        {
            return Err(VirtualDisplayError::UnsupportedMode);
        }
        Ok(Self {
            width,
            height,
            refresh_hz,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VirtualDisplayError {
    UnsupportedMode,
    LeaseActive,
    Unavailable,
    CreationFailed,
    ActivationTimeout,
    InvalidTopology,
    CleanupTimeout,
}

impl fmt::Display for VirtualDisplayError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::UnsupportedMode => "unsupported virtual display mode",
            Self::LeaseActive => "another Local Display process is using the display lease",
            Self::Unavailable => "CoreGraphics virtual-display API is unavailable",
            Self::CreationFailed => "CoreGraphics could not create the virtual display",
            Self::ActivationTimeout => "CoreGraphics did not report an active virtual display",
            Self::InvalidTopology => {
                "macOS did not report the expected independent display and mode"
            }
            Self::CleanupTimeout => "macOS kept the virtual display online after release",
        })
    }
}

impl Error for VirtualDisplayError {}

/// An independent display registered with WindowServer for this process.
///
/// The creating thread owns the lease. Create and remove it away from the UI
/// thread when possible, since WindowServer activation and removal may block.
/// Stop capture before explicitly closing or dropping the lease.
#[derive(Debug)]
pub struct VirtualDisplay {
    // Keep the cross-process lease until after verified native removal.
    _lease: Arc<File>,
    owner: Option<NonNull<c_void>>,
    info: DisplayObservation,
}

impl VirtualDisplay {
    /// Create a fresh, single-mode virtual display.
    pub fn create(width: u32, height: u32, refresh_hz: u32) -> Result<Self, VirtualDisplayError> {
        // Keep the established behavior of legacy callers and probes.
        let scale = DisplayMode::new(width, height, refresh_hz)?.legacy_scale();
        Self::create_scaled(width, height, refresh_hz, scale)
    }

    /// Request a single backing mode at an explicit number of pixels per point.
    /// A failed request never silently changes the workspace or video size.
    pub fn create_scaled(
        width: u32,
        height: u32,
        refresh_hz: u32,
        scale: u32,
    ) -> Result<Self, VirtualDisplayError> {
        let mode = DisplayMode::new(width, height, refresh_hz)?;
        if !matches!(scale, 1 | 2) || matches!((width, scale), (1280, 2) | (3840, 1)) {
            return Err(VirtualDisplayError::UnsupportedMode);
        }
        let lease = lock_display()?;
        crate::display_topology::create_lease(|| Self::create_locked(mode, scale, lease))
    }

    fn create_locked(
        mode: DisplayMode,
        scale: u32,
        lease: Arc<File>,
    ) -> Result<(u32, u32, Self), VirtualDisplayError> {
        let mut info = DisplayObservation::default();
        let mut owner = ptr::null_mut();
        let mut serial = 0;
        let mut create = || {
            // SAFETY: The output pointers are writable for the full call. The native
            // function returns one retained owner on success and null on failure.
            unsafe {
                display_virtual_create(
                    mode.width,
                    mode.height,
                    mode.refresh_hz,
                    scale,
                    mode.serial(scale),
                    &mut serial,
                    &mut info,
                    &mut owner,
                )
            }
        };
        let mut status = create();
        if status == ACTIVATION_TIMEOUT {
            // The native bridge has already released the first display and
            // confirmed it is offline. Keep the lease reserved across the retry.
            eprintln!("Retrying virtual display activation after confirmed cleanup.");
            status = create();
        }
        if let (0, Some(owner)) = (status, NonNull::new(owner)) {
            return Ok((
                info.display_id,
                serial,
                Self {
                    _lease: lease,
                    owner: Some(owner),
                    info,
                },
            ));
        }
        Err(match status {
            1 => VirtualDisplayError::Unavailable,
            3 => VirtualDisplayError::InvalidTopology,
            4 => VirtualDisplayError::CleanupTimeout,
            ACTIVATION_TIMEOUT => VirtualDisplayError::ActivationTimeout,
            _ => VirtualDisplayError::CreationFailed,
        })
    }

    /// Display ID to pass to ScreenCaptureKit.
    pub fn id(&self) -> u32 {
        self.info.display_id
    }

    /// Global Quartz top-left coordinates measured after the display became active.
    pub fn initial_origin(&self) -> (f64, f64) {
        self.info.origin()
    }

    /// Refresh rate reported by CoreGraphics after activation.
    pub fn refresh_hz(&self) -> Option<f64> {
        self.info.refresh_hz()
    }

    /// Release the owning process's native reference and verify removal.
    pub fn close(mut self) -> Result<(), VirtualDisplayError> {
        self.release()
    }

    fn release(&mut self) -> Result<(), VirtualDisplayError> {
        let Some(owner) = self.owner.take() else {
            return Ok(());
        };
        crate::display_topology::retire_lease(self.info.display_id, || {
            // SAFETY: Taking ownership consumes the native reference exactly once.
            unsafe { display_virtual_release(owner.as_ptr()) };
            // SAFETY: This function reads public WindowServer topology using a value ID.
            if unsafe { display_virtual_wait_removed(self.info.display_id) } {
                Ok(())
            } else {
                // Native creation excludes serials still registered with WindowServer.
                Err(VirtualDisplayError::CleanupTimeout)
            }
        })
    }
}

impl Drop for VirtualDisplay {
    fn drop(&mut self) {
        if let Err(error) = self.release() {
            eprintln!("Display {}: {error}", self.info.display_id);
        }
    }
}

// Per-user advisory lock across the app and native probes. Never truncate
// or unlink it. The kernel releases the lock even on abnormal exit.
fn lock_display() -> Result<Arc<File>, VirtualDisplayError> {
    let mut process = PROCESS_LEASE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(lease) = process.upgrade() {
        return Ok(lease);
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(std::env::temp_dir().join("local-display-virtual.lock"))
        .map_err(|_| VirtualDisplayError::Unavailable)?;
    file.try_lock().map_err(|e| match e {
        std::fs::TryLockError::WouldBlock => VirtualDisplayError::LeaseActive,
        std::fs::TryLockError::Error(_) => VirtualDisplayError::Unavailable,
    })?;
    let file = Arc::new(file);
    *process = Arc::downgrade(&file);
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_distinct_mode_identities() {
        let mut seen = std::collections::HashSet::new();
        for (width, height) in STANDARD_RESOLUTIONS.into_iter().chain(TABLET_EXTENSIONS) {
            let (w, h) = (u32::from(width), u32::from(height));
            for hz in [30, 60] {
                let mode = DisplayMode::new(w, h, hz).unwrap();
                let scale = mode.legacy_scale();
                assert!(seen.insert(mode.serial(scale)));
                assert!(seen.insert(mode.serial(3 - scale)));
                assert_eq!(mode.serial(scale) >> 25, 0x4c00_0000 >> 25);
                assert_eq!(mode.serial(scale) >> 13 & 4095, w);
                assert_eq!(mode.serial(scale) >> 1 & 4095, h);
                assert_eq!(mode.serial(scale) & 1, u32::from(hz == 60));
            }
        }
    }
}
