//! Read the native desktop in physical pixels so differently scaled displays
//! share one coordinate system. Mirroring does not add a desktop surface.
use windows::{
    Win32::Graphics::Gdi::{
        DEVMODEW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICE_PRIMARY_DEVICE,
        DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS, EnumDisplayDevicesW, EnumDisplaySettingsW,
    },
    core::PCWSTR,
};

pub struct Display {
    pub id: u32,
    pub main: bool,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub refresh_millihertz: Option<u32>,
}

pub fn displays() -> Vec<Display> {
    let mut displays = Vec::new();
    for index in 0.. {
        let mut device = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        // SAFETY: Both output structures have the size required by GDI.
        // The adapter name remains live through the settings call.
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), index, &mut device, 0) }.as_bool() {
            break;
        }
        if !device
            .StateFlags
            .contains(DISPLAY_DEVICE_ATTACHED_TO_DESKTOP)
        {
            continue;
        }
        let mut mode = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let name = PCWSTR(device.DeviceName.as_ptr());
        if !unsafe { EnumDisplaySettingsW(name, ENUM_CURRENT_SETTINGS, &mut mode) }.as_bool() {
            continue;
        }
        // For display devices DEVMODE contains a display position, not printer settings.
        let position = unsafe { mode.Anonymous1.Anonymous2.dmPosition };
        displays.push(Display {
            id: index + 1,
            main: device.StateFlags.contains(DISPLAY_DEVICE_PRIMARY_DEVICE),
            x: position.x,
            y: position.y,
            width: mode.dmPelsWidth,
            height: mode.dmPelsHeight,
            refresh_millihertz: (mode.dmDisplayFrequency > 1)
                .then(|| mode.dmDisplayFrequency.saturating_mul(1000)),
        });
    }
    displays
}
