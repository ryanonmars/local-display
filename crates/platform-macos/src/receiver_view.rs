use std::{ffi::c_void, ptr::NonNull};

unsafe extern "C" {
    fn ld_detach_receiver_view_on_close(view: *mut c_void) -> bool;
    fn ld_request_receiver_close(view: *mut c_void) -> bool;
}

/// On macOS, detach the receiver's AppKit view after its window closes so
/// the closed view releases its Metal backing layer.
///
/// # Safety
///
/// The pointer must be a live AppKit NSView. Call from the AppKit main thread.
pub unsafe fn detach_on_close(view: NonNull<c_void>) -> bool {
    // SAFETY: The caller provides a live AppKit view on its owning thread.
    unsafe { ld_detach_receiver_view_on_close(view.as_ptr()) }
}

/// Ask AppKit to close the receiver as if its close button was used.
/// Returns whether the view was attached to a window.
///
/// # Safety
///
/// The pointer must be a live AppKit NSView. Call from the AppKit main thread.
pub unsafe fn request_close(view: NonNull<c_void>) -> bool {
    // SAFETY: The caller provides a live AppKit view on its owning thread.
    unsafe { ld_request_receiver_close(view.as_ptr()) }
}
