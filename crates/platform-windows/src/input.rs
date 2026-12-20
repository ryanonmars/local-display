//! Map only onto the active virtual monitor. Keep physical cursor coordinates
//! throughout, applying DPI scaling only to logical trackpad deltas.
pub enum Position {
    Current,
    Absolute(f32, f32),
    Relative(f32, f32),
}

type Point = (i32, i32);

struct Bounds {
    origin: Point,
    size: Point,
    dpi: u32,
}

impl Bounds {
    fn target(&self, position: Position, cursor: Point) -> Option<Point> {
        let (left, top) = self.origin;
        let (w, h) = self.size;
        if w <= 0 || h <= 0 || self.dpi == 0 {
            return None;
        }
        let inside = (left..left.checked_add(w)?).contains(&cursor.0)
            && (top..top.checked_add(h)?).contains(&cursor.1);
        let (x, y) = match position {
            Position::Absolute(x, y) if (0.0..=1.).contains(&x) && (0.0..=1.).contains(&y) => {
                (x * w as f32, y * h as f32)
            }
            Position::Relative(x, y) if x.is_finite() && y.is_finite() => {
                let (cx, cy) = if inside {
                    (cursor.0 - left, cursor.1 - top)
                } else {
                    (w / 2, h / 2)
                };
                let scale = self.dpi as f32 / 96.;
                (cx as f32 + x * scale, cy as f32 + y * scale)
            }
            Position::Current if inside => return Some(cursor),
            _ => return None,
        };
        Some((
            left + (x.round() as i32).clamp(0, w - 1),
            top + (y.round() as i32).clamp(0, h - 1),
        ))
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
pub use native::Pointer;

#[cfg(all(windows, target_arch = "x86_64"))]
mod native {
    use super::{Bounds, Position};
    use crate::topology;
    use std::sync::Mutex;
    use windows::Win32::{
        Foundation::POINT,
        Graphics::Gdi::{
            GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint,
        },
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
                SetThreadDpiAwarenessContext,
            },
            Input::KeyboardAndMouse::*,
            WindowsAndMessaging::{GetPhysicalCursorPos, SetPhysicalCursorPos},
        },
    };

    // Windows shares one physical pointer across the desktop. Serialize even
    // independent moves, and reserve the pointer until a matching mouse-up.
    static DRAG: Mutex<Option<(u32, bool)>> = Mutex::new(None);

    fn mouse(flags: MOUSE_EVENT_FLAGS, delta: i32) -> bool {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: flags,
                    mouseData: delta as u32,
                    ..Default::default()
                },
            },
        };
        // SAFETY: One initialized mouse record. UIPI still applies.
        unsafe { SendInput(&[input], size_of::<INPUT>() as i32) == 1 }
    }

    fn button_flag(right: bool, down: bool) -> MOUSE_EVENT_FLAGS {
        match (right, down) {
            (true, true) => MOUSEEVENTF_RIGHTDOWN,
            (true, false) => MOUSEEVENTF_RIGHTUP,
            (false, true) => MOUSEEVENTF_LEFTDOWN,
            (false, false) => MOUSEEVENTF_LEFTUP,
        }
    }

    pub struct Pointer {
        serial: u32,
        monitor: isize,
        dpi_ready: bool,
    }

    impl Pointer {
        pub fn new(serial: u32, monitor: isize) -> Self {
            // SAFETY: This is a dedicated input thread. Windows discards its
            // awareness context on exit. Never change process-wide awareness.
            let previous =
                unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
            Self {
                serial,
                monitor,
                dpi_ready: !previous.0.is_null(),
            }
        }

        fn place(&self, position: Position) -> Option<()> {
            if !self.dpi_ready {
                return None;
            }
            topology::verify(self.serial, self.monitor).ok()?;
            let monitor = HMONITOR(self.monitor as _);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let mut cursor = POINT::default();
            let (mut dpi, mut vertical) = (0, 0);
            // SAFETY: Handle just verified against the live lease, all
            // output structures are writable through each synchronous call.
            unsafe {
                GetMonitorInfoW(monitor, &mut info).ok().ok()?;
                GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut vertical).ok()?;
                GetPhysicalCursorPos(&mut cursor).ok()?;
                let r = info.rcMonitor;
                let (x, y) = Bounds {
                    origin: (r.left, r.top),
                    size: (r.right - r.left, r.bottom - r.top),
                    dpi,
                }
                .target(position, (cursor.x, cursor.y))?;
                if MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) != monitor {
                    return None;
                }
                if (x, y) != (cursor.x, cursor.y) {
                    SetPhysicalCursorPos(x, y).ok()?;
                }
                // ClipCursor, display removal or a local move can redirect
                // the pointer. Do not inject a click at a redirected point.
                GetPhysicalCursorPos(&mut cursor).ok()?;
                ((cursor.x, cursor.y) == (x, y)
                    && MonitorFromPoint(cursor, MONITOR_DEFAULTTONULL) == monitor)
                    .then_some(())
            }
        }

        fn dispatch(
            &self,
            position: Position,
            action: impl FnOnce(&mut Option<(u32, bool)>) -> bool,
        ) -> bool {
            let mut drag = DRAG.lock().unwrap_or_else(|e| e.into_inner());
            if drag.is_some_and(|(id, _)| id != self.serial) {
                return false;
            }
            // SAFETY: Read only the current button states. Local drags take priority.
            if drag.is_none()
                && [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2]
                    .iter()
                    .any(|key| unsafe { GetAsyncKeyState(key.0.into()) < 0 })
            {
                return false;
            }
            self.place(position).is_some() && action(&mut drag)
        }

        pub fn move_to(&self, position: Position) -> bool {
            self.dispatch(position, |_| true)
        }

        pub fn button(&self, position: Position, right: bool, down: bool) -> bool {
            self.dispatch(position, |drag| {
                let held = Some((self.serial, right));
                if *drag != if down { None } else { held } || !mouse(button_flag(right, down), 0) {
                    return false;
                }
                *drag = if down { held } else { None };
                true
            })
        }

        pub fn scroll(&self, x: f32, y: f32) -> bool {
            self.dispatch(Position::Current, |drag| {
                // High-resolution wheels can send fractions of a detent.
                let dx = (-x * 3.).round() as i32;
                let dy = (y * 3.).round() as i32;
                drag.is_none()
                    && (dx == 0 || mouse(MOUSEEVENTF_HWHEEL, dx))
                    && (dy == 0 || mouse(MOUSEEVENTF_WHEEL, dy))
            })
        }

        pub fn release(&self) {
            let mut drag = DRAG.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((owner, right)) = *drag
                && owner == self.serial
            {
                // Never warp during cleanup, including after monitor removal.
                mouse(button_flag(right, false), 0);
                *drag = None;
            }
        }
    }

    impl Drop for Pointer {
        fn drop(&mut self) {
            self.release();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn negative_origin_high_dpi_and_seams() {
        let b = Bounds {
            origin: (-1920, -80),
            size: (1920, 1080),
            dpi: 144,
        };
        assert_eq!(
            b.target(Position::Absolute(1., 1.), (0, 0)),
            Some((-1, 999))
        );
        assert_eq!(b.target(Position::Current, (0, 0)), None);
        assert_eq!(
            b.target(Position::Relative(2., -2.), (0, 0)),
            Some((-957, 457))
        );
        assert_eq!(
            b.target(Position::Relative(-3000., 3000.), (-100, 100)),
            Some((-1920, 999))
        );
        assert_eq!(b.target(Position::Absolute(f32::NAN, 0.), (0, 0)), None);
    }
}
