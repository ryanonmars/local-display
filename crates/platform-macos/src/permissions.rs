//! Native settings navigation and app-owned onboarding history. macOS remains
//! the source of truth for recording access.

use std::{ffi::c_void, ptr::NonNull};

unsafe extern "C" {
    fn ld_observe_browse_policy(
        context: *mut c_void,
        report: unsafe extern "C" fn(*mut c_void, i32, bool),
        woke: unsafe extern "C" fn(*mut c_void),
        release: unsafe extern "C" fn(*mut c_void),
    ) -> *mut c_void;
    fn ld_cancel_browse_policy(handle: *mut c_void);
    fn ld_open_network_settings() -> bool;
    #[cfg(debug_assertions)]
    fn ld_presence_diagnostic() -> i32;
    fn ld_open_screen_recording_settings() -> bool;
    fn ld_load_host_onboarding() -> u32;
    fn ld_save_host_onboarding(bits: u32) -> bool;
}

/// TN3179: only a policy error identifies a block. A ready browser does
/// not certify reachability, a raw UDP path, or a peer's identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowseEvent {
    Blocked,
    Ready,
    Stopped,
    Woke,
}

impl BrowseEvent {
    fn from_dns(code: i32, failed: bool) -> Option<Self> {
        match code {
            -65570 => Some(Self::Blocked), // kDNSServiceErr_PolicyDenied
            _ if failed => Some(Self::Stopped),
            0 => Some(Self::Ready),
            _ => None,
        }
    }
}

pub struct BrowseWatch(NonNull<c_void>);

impl BrowseWatch {
    pub fn start<F: Fn(BrowseEvent) + Send + Sync + 'static>(notify: F) -> Option<Self> {
        unsafe extern "C" fn report<F: Fn(BrowseEvent)>(ctx: *mut c_void, code: i32, failed: bool) {
            if let Some(event) = BrowseEvent::from_dns(code, failed) {
                // SAFETY: The retained native sink owns this Box for the callback.
                let notify = unsafe { &*ctx.cast::<F>() };
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| notify(event)));
            }
        }
        unsafe extern "C" fn woke<F: Fn(BrowseEvent)>(ctx: *mut c_void) {
            // SAFETY: The native notification closure retains the sink and its Box.
            let notify = unsafe { &*ctx.cast::<F>() };
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                notify(BrowseEvent::Woke)
            }));
        }
        unsafe extern "C" fn release<F>(ctx: *mut c_void) {
            // SAFETY: Called exactly once when the last reference to the sink goes away.
            unsafe { drop(Box::from_raw(ctx.cast::<F>())) };
        }
        let ctx = Box::into_raw(Box::new(notify)).cast();
        // SAFETY: Native code takes ownership even on browser creation failure.
        NonNull::new(unsafe { ld_observe_browse_policy(ctx, report::<F>, woke::<F>, release::<F>) })
            .map(Self)
    }
}

impl Drop for BrowseWatch {
    fn drop(&mut self) {
        // SAFETY: Consume the one retained native observer handle.
        unsafe { ld_cancel_browse_policy(self.0.as_ptr()) };
    }
}

pub fn open_network_settings() -> bool {
    // SAFETY: Opens a fixed OS preference pane without changing permissions.
    unsafe { ld_open_network_settings() }
}

/// Run only after a signed local trial's normal trusted discovery timed out.
/// Blocks the diagnostic caller for up to one second. Never infers consent
/// from silence or treats an advertisement as evidence of identity.
#[cfg(debug_assertions)]
pub fn presence_diagnostic() -> &'static str {
    // SAFETY: Native code keeps the browse handle and callback data local.
    match unsafe { ld_presence_diagnostic() } {
        -1 => "macOS denied Bonjour by policy. Check Privacy & Security → Local Network.",
        1 => "Bonjour reported a service event. No trusted route was established.",
        _ => "No conclusive Bonjour result. Check local network access and receiver availability.",
    }
}

/// Request that System Settings show the recording controls.
pub fn open_screen_recording_settings() -> bool {
    // SAFETY: This takes no foreign memory and is called on the desktop thread.
    unsafe { ld_open_screen_recording_settings() }
}

pub fn load_host_onboarding() -> u32 {
    // SAFETY: CFPreferences returns an owned scalar.
    unsafe { ld_load_host_onboarding() }
}

pub fn save_host_onboarding(bits: u32) -> bool {
    // SAFETY: The platform stores the integer in this app's preferences.
    unsafe { ld_save_host_onboarding(bits) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_policy_requires_explicit_bonjour_evidence() {
        assert_eq!(
            BrowseEvent::from_dns(-65570, false),
            Some(BrowseEvent::Blocked)
        );
        assert_eq!(
            BrowseEvent::from_dns(-65570, true),
            Some(BrowseEvent::Blocked)
        );
        assert_eq!(BrowseEvent::from_dns(0, false), Some(BrowseEvent::Ready));
        assert_eq!(BrowseEvent::from_dns(0, true), Some(BrowseEvent::Stopped));
        // Timeout, no such name, generic failure and a POSIX "no route".
        for error in [-65568, -65538, -65537, 65] {
            assert_eq!(BrowseEvent::from_dns(error, false), None);
            assert_eq!(
                BrowseEvent::from_dns(error, true),
                Some(BrowseEvent::Stopped)
            );
        }
    }
}
