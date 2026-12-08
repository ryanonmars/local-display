use std::{ffi::OsString, io, path::PathBuf};
use tracing_subscriber::fmt::writer::MakeWriterExt;
use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE},
    System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
        STD_OUTPUT_HANDLE, SetStdHandle,
    },
    UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW},
};

#[derive(Clone)]
pub(crate) struct Startup {
    log_path: Option<PathBuf>,
    show_errors: bool,
}

impl Startup {
    pub(crate) fn init(args: &[OsString]) -> Self {
        let preview = matches!(args, [flag] if flag == "--design-preview");
        let gui = args.is_empty() || preview;
        if !gui {
            attach_parent_console();
        }
        // SAFETY: Reading a standard handle does not transfer ownership.
        let show_errors = gui || !valid_handle(unsafe { GetStdHandle(STD_ERROR_HANDLE) });
        let log_path = match (!preview).then(crate::local_diagnostics::open_log) {
            Some(Ok((path, file))) => {
                tracing_subscriber::fmt()
                    .with_env_filter(crate::desktop::tracing_filter())
                    .with_ansi(false)
                    .with_writer(file.and(io::stderr))
                    .init();
                Some(path)
            }
            log => {
                if let Some(Err(error)) = log {
                    eprintln!("Could not open the Local Display log: {error}");
                }
                tracing_subscriber::fmt()
                    .with_env_filter(crate::desktop::tracing_filter())
                    .with_writer(io::stderr)
                    .init();
                None
            }
        };
        let startup = Self {
            log_path,
            show_errors,
        };
        let panic_startup = startup.clone();
        let main_thread = std::thread::current().id();
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic| {
            tracing::error!(%panic, "Local Display panicked");
            default_hook(panic);
            if panic_startup.show_errors && std::thread::current().id() == main_thread {
                panic_startup.show_error(&panic.to_string());
            }
        }));
        startup
    }

    pub(crate) fn report_error(&self, message: &str) {
        tracing::error!("{message}");
        if self.show_errors {
            self.show_error(message);
        } else if !tracing::enabled!(tracing::Level::ERROR) {
            eprintln!("{message}");
        }
    }

    fn show_error(&self, message: &str) {
        let details = match &self.log_path {
            Some(path) => format!("{message}\n\nLog file:\n{}", path.display()),
            None => format!("{message}\n\nThe local log file could not be opened."),
        };
        let text: Vec<u16> = details
            .encode_utf16()
            .map(|unit| if unit == 0 { u16::from(b' ') } else { unit })
            .chain([0])
            .collect();
        let title: Vec<u16> = "Local Display".encode_utf16().chain([0]).collect();
        // SAFETY: Both UTF-16 buffers are NUL-terminated and live through the call.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                MB_ICONERROR,
            )
        };
    }
}

fn attach_parent_console() {
    let handles = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];
    // SAFETY: The handles are borrowed, and attachment only targets the launcher.
    unsafe {
        let inherited = handles.map(|handle| GetStdHandle(handle));
        if AttachConsole(ATTACH_PARENT_PROCESS) != 0 {
            for (handle, previous) in handles.into_iter().zip(inherited) {
                if valid_handle(previous) {
                    SetStdHandle(handle, previous);
                }
            }
        }
    }
}

fn valid_handle(handle: HANDLE) -> bool {
    !handle.is_null() && handle != INVALID_HANDLE_VALUE
}
