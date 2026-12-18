//! C ABI owned by a foreground iOS or iPadOS receiver.
mod mobile;
mod video;

use display_receiver::SessionResult;
use serde::Serialize;
use std::{
    ffi::{CStr, c_char, c_void},
    path::PathBuf,
    thread,
};
use tokio::{
    runtime::Builder,
    sync::{mpsc, watch},
};
use video::VideoStatistics;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Callbacks {
    context: *mut c_void,
    event: extern "C" fn(*mut c_void, *const u8, usize),
    start_video: extern "C" fn(*mut c_void, u16, u16) -> bool,
    decode: extern "C" fn(
        *mut c_void,
        *const u8,
        usize,
        *const u8,
        usize,
        *const u8,
        usize,
        u64,
        u64,
        u64,
    ) -> bool,
    stats: extern "C" fn(*mut c_void, bool, *mut VideoStatistics),
    finish_video: extern "C" fn(*mut c_void),
    release: extern "C" fn(*mut c_void),
    cursor_shape: Option<extern "C" fn(*mut c_void, u32, u16, u16, *const f32, *const u8, usize)>,
    cursor_position: Option<extern "C" fn(*mut c_void, u32, u16, u16, bool)>,
}

// SAFETY: The foreign caller transfers this owned context to one worker. All
// callbacks, including release, are serialized before joining the worker.
unsafe impl Send for Callbacks {}

impl Callbacks {
    fn emit(&self, event: impl Serialize) {
        if let Ok(bytes) = serde_json::to_vec(&event) {
            (self.event)(self.context, bytes.as_ptr(), bytes.len());
        }
    }
}

pub struct LDReceiver {
    commands: mpsc::Sender<mobile::Command>,
    shutdown: watch::Sender<bool>,
    worker: thread::JoinHandle<()>,
    pointer: display_transport::input::Source,
}

/// # Safety
/// Strings must be valid NUL-terminated UTF-8. Callbacks must satisfy the header's
/// ownership contract and remain valid until release.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ld_receiver_create(
    path: *const c_char,
    name: *const c_char,
    ipad: bool,
    auto_accept: bool,
    hardware_available: bool,
    callbacks: Callbacks,
) -> *mut LDReceiver {
    if path.is_null() || name.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: Both pointers are NUL-terminated by the caller for this call.
    let (path, name) = unsafe { (CStr::from_ptr(path).to_str(), CStr::from_ptr(name).to_str()) };
    let (Ok(path), Ok(name)) = (path, name) else {
        return std::ptr::null_mut();
    };
    let path = PathBuf::from(path);
    let name = name.trim();
    if !path.is_absolute() || !valid_name(name) {
        return std::ptr::null_mut();
    }
    let config = mobile::Config {
        path,
        name: name.to_owned(),
        platform: if ipad {
            display_transport::presence::MachinePlatform::IpadOs
        } else {
            display_transport::presence::MachinePlatform::Ios
        },
        auto_accept,
        hardware_available,
    };
    let (commands, input) = mpsc::channel(12);
    let (shutdown, close) = watch::channel(false);
    let pointer = display_transport::input::Source::default();
    let source = pointer.clone();
    let Ok(worker) = thread::Builder::new()
        .name("local-display-receiver".into())
        .spawn(move || run_worker(config, callbacks, input, close, source))
    else {
        return std::ptr::null_mut();
    };
    Box::into_raw(Box::new(LDReceiver {
        commands,
        shutdown,
        worker,
        pointer,
    }))
}

fn run_worker(
    config: mobile::Config,
    callbacks: Callbacks,
    input: mpsc::Receiver<mobile::Command>,
    close: watch::Receiver<bool>,
    pointer: display_transport::input::Source,
) {
    struct OwnedCallbacks(Callbacks);

    impl Drop for OwnedCallbacks {
        fn drop(&mut self) {
            (self.0.release)(self.0.context);
        }
    }

    let callbacks = OwnedCallbacks(callbacks);
    let run = || -> SessionResult {
        let runtime = Builder::new_current_thread().enable_all().build()?;
        tokio::task::LocalSet::new().block_on(
            &runtime,
            mobile::run(config, callbacks.0, input, close, pointer),
        )
    };
    if let Err(error) = run() {
        callbacks.0.emit(serde_json::json!({
            "kind": "error",
            "message": error.to_string(),
        }));
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 63 && !name.chars().any(char::is_control)
}

/// # Safety
/// A live handle and readable buffer for count bytes are required.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ld_receiver_command(
    receiver: *mut LDReceiver,
    bytes: *const u8,
    count: usize,
) -> bool {
    if receiver.is_null() || bytes.is_null() || !(1..=1024).contains(&count) {
        return false;
    }
    // SAFETY: The caller owns each pointer for the length of this call.
    let (receiver, bytes) = unsafe { (&*receiver, std::slice::from_raw_parts(bytes, count)) };
    serde_json::from_slice(bytes).is_ok_and(|command| receiver.commands.try_send(command).is_ok())
}

/// # Safety
/// A live, uniquely owned handle is required. No call may use it concurrently.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ld_receiver_destroy(receiver: *mut LDReceiver) {
    if receiver.is_null() {
        return;
    }
    // SAFETY: This consumes the allocation once; the caller relinquishes it.
    let receiver = unsafe { Box::from_raw(receiver) };
    receiver.shutdown.send_replace(true);
    let _ = receiver.worker.join();
}

/// # Safety
/// The receiver handle must remain alive for the duration of this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ld_mobile_input(
    receiver: *mut LDReceiver,
    id: u64,
    kind: u8,
    position: u8,
    x: f32,
    y: f32,
    clicks: u8,
) {
    // SAFETY: the UI serializes handle use with teardown.
    if let Some(receiver) = unsafe { receiver.as_ref() } {
        let event = display_protocol::input::Event::parse(kind, position, x, y, clicks)
            .unwrap_or(display_protocol::input::Event::Reset);
        receiver.pointer.submit(id, event);
    }
}
