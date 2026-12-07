//! Native settings navigation and app-owned onboarding history. macOS remains
//! the source of truth for recording access.

unsafe extern "C" {
    fn ld_open_screen_recording_settings() -> bool;
    fn ld_load_host_onboarding() -> u32;
    fn ld_save_host_onboarding(bits: u32) -> bool;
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
