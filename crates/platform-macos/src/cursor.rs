//! System cursor sampled in global Quartz display coordinates. The shape
//! read runs on AppKit's main queue and never blocks the media worker.
use std::{
    ffi::c_void,
    sync::mpsc::{self, Receiver, SyncSender},
};

type Callback = extern "C" fn(*mut c_void, u16, u16, *const f32, *const u8);
unsafe extern "C" {
    fn ld_cursor_location(display: u32, x: *mut u16, y: *mut u16) -> bool;
    fn ld_request_cursor_shape(
        display: u32,
        require_inside: bool,
        context: *mut c_void,
        callback: Callback,
    );
}

#[derive(Debug, PartialEq)]
pub struct Image {
    pub width: u16,
    pub height: u16,
    pub geometry: [f32; 4],
    pub rgba: Vec<u8>,
}

pub fn location(display: u32) -> Option<(u16, u16)> {
    let (mut x, mut y) = (0, 0);
    // SAFETY: only writes the two output values in this call.
    unsafe { ld_cursor_location(display, &mut x, &mut y) }.then_some((x, y))
}

pub fn request_shape(display: u32, require_inside: bool) -> Receiver<Option<Image>> {
    let (tx, rx) = mpsc::sync_channel(1);
    let context = Box::into_raw(Box::new(tx)).cast();
    // SAFETY: the main-queue block calls complete exactly once, also on error.
    unsafe { ld_request_cursor_shape(display, require_inside, context, complete) };
    rx
}

extern "C" fn complete(
    context: *mut c_void,
    w: u16,
    h: u16,
    geometry: *const f32,
    pixels: *const u8,
) {
    // SAFETY: context is the unique Box allocated by request_shape.
    let sender = unsafe { Box::from_raw(context.cast::<SyncSender<Option<Image>>>()) };
    let image = if (1..=128).contains(&w)
        && (1..=128).contains(&h)
        && !geometry.is_null()
        && !pixels.is_null()
    {
        // SAFETY: the native bitmap and four geometry values are live for this callback.
        Some(unsafe {
            Image {
                width: w,
                height: h,
                geometry: *geometry.cast::<[f32; 4]>(),
                rgba: std::slice::from_raw_parts(pixels, usize::from(w) * usize::from(h) * 4)
                    .to_vec(),
            }
        })
    } else {
        None
    };
    let _ = sender.try_send(image);
}
