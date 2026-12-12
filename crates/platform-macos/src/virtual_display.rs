//! A process-owned macOS virtual display with one fixed mode.

use std::{
    error::Error,
    ffi::{c_int, c_void},
    fmt,
    ptr::{self, NonNull},
    sync::atomic::{AtomicBool, Ordering},
};

static LEASE_ACTIVE: AtomicBool = AtomicBool::new(false);
const ACTIVATION_TIMEOUT: c_int = 5;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DisplayObservation {
    display_id: u32,
    pub width: u32,
    pub height: u32,
    x: f64,
    y: f64,
    refresh_hz: f64,
}

unsafe extern "C" {
    fn display_virtual_create(
        width: u32,
        height: u32,
        refresh_hz: u32,
        info: *mut DisplayObservation,
        owner_out: *mut *mut c_void,
    ) -> c_int;
    fn display_virtual_inspect(display_id: u32, info: *mut DisplayObservation) -> bool;
    fn display_virtual_release(owner: *mut c_void);
    fn display_virtual_wait_removed(display_id: u32) -> bool;
}

impl DisplayObservation {
    /// Read live display geometry. Query a fresh process for refresh rate when
    /// this process has previously enumerated displays and sees cached modes.
    pub fn read(display_id: u32) -> Result<Self, VirtualDisplayError> {
        let mut info = Self::default();
        // SAFETY: The output is writable and the display ID is passed by value.
        if unsafe { display_virtual_inspect(display_id, &mut info) } {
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
    pub fn new(width: u32, height: u32, refresh_hz: u32) -> Result<Self, VirtualDisplayError> {
        if !matches!(
            (width, height),
            (1280, 720)
                | (1920, 1080)
                | (2560, 1440)
                | (3840, 2160)
                | (1600, 1200)
                | (2048, 1536)
                | (2732, 2048)
        ) || !matches!(refresh_hz, 30 | 60)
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
            Self::LeaseActive => "this process already owns a display lease",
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
    owner: Option<NonNull<c_void>>,
    info: DisplayObservation,
}

impl VirtualDisplay {
    /// Create a fresh, single-mode virtual display.
    pub fn create(width: u32, height: u32, refresh_hz: u32) -> Result<Self, VirtualDisplayError> {
        let mode = DisplayMode::new(width, height, refresh_hz)?;
        if LEASE_ACTIVE.swap(true, Ordering::AcqRel) {
            return Err(VirtualDisplayError::LeaseActive);
        }
        let mut info = DisplayObservation::default();
        let mut owner = ptr::null_mut();
        let mut create = || {
            // SAFETY: The output pointers are writable for the full call. The native
            // function returns one retained owner on success and null on failure.
            unsafe {
                display_virtual_create(
                    mode.width,
                    mode.height,
                    mode.refresh_hz,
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
            return Ok(Self {
                owner: Some(owner),
                info,
            });
        }
        if status != 4 {
            LEASE_ACTIVE.store(false, Ordering::Release);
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
        // SAFETY: Taking ownership consumes the native reference exactly once.
        unsafe { display_virtual_release(owner.as_ptr()) };
        // SAFETY: This function reads public WindowServer topology using a value ID.
        if unsafe { display_virtual_wait_removed(self.info.display_id) } {
            LEASE_ACTIVE.store(false, Ordering::Release);
            return Ok(());
        }
        // Keep the lease reserved after a timeout. Starting another display in
        // this process could reuse the same native display identity.
        Err(VirtualDisplayError::CleanupTimeout)
    }
}

impl Drop for VirtualDisplay {
    fn drop(&mut self) {
        if let Err(error) = self.release() {
            eprintln!("Display {}: {error}", self.info.display_id);
        }
    }
}
