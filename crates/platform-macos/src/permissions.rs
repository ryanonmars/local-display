//! Native settings navigation and app-owned onboarding history. macOS remains
//! the source of truth for recording access.

unsafe extern "C" {
    #[cfg(debug_assertions)]
    fn ld_presence_diagnostic() -> i32;
    fn ld_open_screen_recording_settings() -> bool;
    fn ld_load_host_onboarding() -> u32;
    fn ld_save_host_onboarding(bits: u32) -> bool;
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
