use std::{mem::size_of, sync::OnceLock};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{
            BLACK_BRUSH, GetMonitorInfoW, GetStockObject, HBRUSH, MONITOR_DEFAULTTONEAREST,
            MONITORINFO, MonitorFromWindow,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                SetThreadDpiAwarenessContext,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{Error, PCWSTR, Result, w},
};

const WINDOW_CLASS: PCWSTR = w!("LocalDisplayReceiverWindow");
static REGISTERED: OnceLock<Result<()>> = OnceLock::new();

pub(super) struct NativeWindow {
    hwnd: HWND,
    placement: Option<WINDOWPLACEMENT>,
    _dpi: ThreadDpi,
}

struct ThreadDpi(DPI_AWARENESS_CONTEXT);

impl Drop for ThreadDpi {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Restore the previous DPI context on the owning thread.
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}

impl NativeWindow {
    pub fn new(width: u32, height: u32) -> Result<Self> {
        // SAFETY: The context applies to windows this thread creates. It is restored on drop.
        let dpi = ThreadDpi(unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
        });
        // SAFETY: A null module name returns the current executable module.
        let module = unsafe { GetModuleHandleW(PCWSTR::null())? };
        let instance = HINSTANCE(module.0);
        REGISTERED
            .get_or_init(|| {
                // SAFETY: Class name and procedure are process-lifetime values. The stock brush
                // and cursor are system-owned, and RegisterClassW copies the description.
                unsafe {
                    let class = WNDCLASSW {
                        lpfnWndProc: Some(window_proc),
                        hInstance: instance,
                        hCursor: LoadCursorW(None, IDC_ARROW)?,
                        hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
                        lpszClassName: WINDOW_CLASS,
                        ..Default::default()
                    };
                    if RegisterClassW(&class) == 0 {
                        return Err(Error::from_win32());
                    }
                    Ok(())
                }
            })
            .clone()?;
        let initial_width = width.min(960);
        let initial_height = (initial_width * height / width).min(720);
        // SAFETY: All class strings live for the process. This window belongs to this thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                WINDOW_CLASS,
                w!("Local Display Receiver"),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                initial_width as i32,
                initial_height as i32,
                None,
                None,
                Some(instance),
                None,
            )?
        };
        Ok(Self {
            hwnd,
            placement: None,
            _dpi: dpi,
        })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn show(&self) {
        // SAFETY: The caller owns the window and runs on its creation thread.
        let _ = unsafe { ShowWindow(self.hwnd, SW_SHOW) };
    }

    pub fn client_size(&self) -> Result<Option<(u32, u32)>> {
        let mut area = RECT::default();
        // SAFETY: GetClientRect writes to a valid out pointer on the window thread.
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                return Ok(None);
            }
            GetClientRect(self.hwnd, &mut area)?;
        }
        Ok((area.right > 0 && area.bottom > 0).then_some((area.right as u32, area.bottom as u32)))
    }

    pub fn pump_events(&mut self) -> Result<bool> {
        const ENTER: usize = 0x0d;
        const ESC: usize = 0x1b;
        const PREVIOUS_KEY_STATE: isize = 1 << 30;
        let mut message = MSG::default();
        // SAFETY: The window and each retrieved message belong to this thread. Filter window
        // messages and handle WM_QUIT defensively without posting it ourselves.
        unsafe {
            for _ in 0..64 {
                if !IsWindow(Some(self.hwnd)).as_bool() {
                    return Ok(false);
                }
                if !PeekMessageW(&mut message, Some(self.hwnd), 0, 0, PM_REMOVE).as_bool() {
                    break;
                }
                if message.message == WM_QUIT {
                    return Ok(false);
                }
                if message.message == WM_SYSKEYDOWN && message.wParam.0 == ENTER {
                    if message.lParam.0 & PREVIOUS_KEY_STATE == 0 {
                        self.toggle_fullscreen()?;
                    }
                } else if message.message == WM_KEYDOWN
                    && message.wParam.0 == ESC
                    && self.placement.is_some()
                {
                    self.toggle_fullscreen()?;
                } else {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }
        // SAFETY: The final dispatched message may have destroyed the HWND.
        Ok(unsafe { IsWindow(Some(self.hwnd)).as_bool() })
    }

    fn toggle_fullscreen(&mut self) -> Result<()> {
        // SAFETY: The HWND belongs to this thread. Placement and monitor info have valid
        // storage and size fields. The borderless window remains owned by the same thread.
        unsafe {
            if let Some(placement) = self.placement.take() {
                SetWindowLongPtrW(
                    self.hwnd,
                    GWL_STYLE,
                    (WS_OVERLAPPEDWINDOW | WS_VISIBLE).0 as isize,
                );
                SetWindowPlacement(self.hwnd, &placement)?;
                SetWindowPos(
                    self.hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
                )?;
                return Ok(());
            }
            let mut placement = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            GetWindowPlacement(self.hwnd, &mut placement)?;
            let monitor = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(monitor, &mut info).as_bool() {
                return Err(Error::from_win32());
            }
            self.placement = Some(placement);
            SetWindowLongPtrW(self.hwnd, GWL_STYLE, (WS_POPUP | WS_VISIBLE).0 as isize);
            let area = info.rcMonitor;
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOP),
                area.left,
                area.top,
                area.right - area.left,
                area.bottom - area.top,
                SWP_FRAMECHANGED | SWP_SHOWWINDOW,
            )?;
            Ok(())
        }
    }
}

impl Drop for NativeWindow {
    fn drop(&mut self) {
        // SAFETY: Only the owning thread destroys its live HWND.
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_CLOSE => {
            // SAFETY: This procedure is called on the owner thread of a live HWND.
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DPICHANGED if lparam.0 != 0 => {
            // SAFETY: Win32 supplies an aligned window rectangle for the duration of the call.
            let area = unsafe { &*(lparam.0 as *const RECT) };
            let _ = unsafe {
                SetWindowPos(
                    hwnd,
                    None,
                    area.left,
                    area.top,
                    area.right - area.left,
                    area.bottom - area.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
            LRESULT(0)
        }
        // SAFETY: Parameters came from the system for this window procedure.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an interactive Windows desktop"]
    fn closing_receiver_does_not_stop_the_next_window() {
        let mut first = NativeWindow::new(1280, 720).unwrap();
        first.show();
        // SAFETY: The test posts WM_CLOSE to its own live window.
        unsafe { PostMessageW(Some(first.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap() };
        assert!(!first.pump_events().unwrap());
        drop(first);

        let mut next = NativeWindow::new(1280, 720).unwrap();
        next.show();
        assert!(next.pump_events().unwrap());
    }
}
