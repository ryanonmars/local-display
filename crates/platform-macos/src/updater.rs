//! AppKit-thread access to the embedded Sparkle controller.

unsafe extern "C" {
    fn ld_update_version(output: *mut std::ffi::c_char, capacity: usize);
    fn ld_update_start();
    fn ld_update_status() -> u32;
    fn ld_update_check();
    fn ld_update_set_optional(automatic: bool);
    fn ld_update_set_preview(preview: bool);
    fn ld_update_display_busy(busy: bool);
}

pub fn installed_version() -> Option<String> {
    let mut output = [0; 96];
    // SAFETY: The destination is writable for its supplied capacity. The bridge
    // uses snprintf and leaves the zeroed buffer intact for unbundled launches.
    unsafe { ld_update_version(output.as_mut_ptr().cast(), output.len()) };
    let length = output.iter().position(|byte| *byte == 0)?;
    (length > 0).then(|| String::from_utf8_lossy(&output[..length]).into_owned())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub configured: bool,
    pub ready: bool,
    pub automatic: bool,
    pub preview: bool,
    pub waiting_for_session: bool,
    pub installing: bool,
}

pub fn start() {
    // SAFETY: Desktop calls the bridge on the AppKit thread. No pointers cross it.
    unsafe { ld_update_start() }
}

pub fn status() -> Status {
    // SAFETY: Matches the native scalar flags returned on the AppKit thread.
    let flags = unsafe { ld_update_status() };
    Status {
        configured: flags & 1 != 0,
        ready: flags & (1 << 1) != 0,
        automatic: flags & (1 << 2) != 0,
        preview: flags & (1 << 3) != 0,
        waiting_for_session: flags & (1 << 4) != 0,
        installing: flags & (1 << 5) != 0,
    }
}

pub fn check() {
    // SAFETY: AppKit thread, no foreign pointers.
    unsafe { ld_update_check() }
}

pub fn set_automatic(automatic: bool) {
    // SAFETY: AppKit thread, scalar argument.
    unsafe { ld_update_set_optional(automatic) }
}

pub fn set_preview(preview: bool) {
    // SAFETY: AppKit thread, scalar argument.
    unsafe { ld_update_set_preview(preview) }
}

pub fn set_display_busy(busy: bool) {
    // SAFETY: AppKit thread, scalar argument.
    unsafe { ld_update_display_busy(busy) }
}
