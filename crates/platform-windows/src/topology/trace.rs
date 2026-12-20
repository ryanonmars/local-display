//! Trace the actual CCD array order, including shared indices and rational rates.
use super::*;
use std::{fmt::Write, mem::offset_of};
use windows::Win32::{Foundation::LUID, Graphics::Gdi::DISPLAYCONFIG_PATH_SUPPORT_VIRTUAL_MODE};

// x64 wingdi.h layout. The anonymous index unions each occupy one DWORD.
const _: () = {
    assert!(size_of::<LUID>() == 8);
    assert!(size_of::<DISPLAYCONFIG_PATH_SOURCE_INFO>() == 20);
    assert!(offset_of!(DISPLAYCONFIG_PATH_SOURCE_INFO, Anonymous) == 12);
    assert!(size_of::<DISPLAYCONFIG_PATH_TARGET_INFO>() == 48);
    assert!(offset_of!(DISPLAYCONFIG_PATH_TARGET_INFO, Anonymous) == 12);
    assert!(offset_of!(DISPLAYCONFIG_PATH_TARGET_INFO, refreshRate) == 28);
    assert!(offset_of!(DISPLAYCONFIG_PATH_TARGET_INFO, statusFlags) == 44);
    assert!(size_of::<Path>() == 72 && align_of::<Path>() == 4);
    assert!(offset_of!(Path, targetInfo) == 20 && offset_of!(Path, flags) == 68);
    assert!(size_of::<DISPLAYCONFIG_SOURCE_MODE>() == 20);
    assert!(offset_of!(DISPLAYCONFIG_SOURCE_MODE, position) == 12);
    assert!(size_of::<DISPLAYCONFIG_VIDEO_SIGNAL_INFO>() == 48);
    assert!(offset_of!(DISPLAYCONFIG_VIDEO_SIGNAL_INFO, Anonymous) == 40);
    assert!(size_of::<Mode>() == 64 && align_of::<Mode>() == 8);
    assert!(offset_of!(Mode, adapterId) == 8 && offset_of!(Mode, Anonymous) == 16);
};

fn luid(id: LUID) -> u64 {
    (u64::from(id.HighPart as u32) << 32) | u64::from(id.LowPart)
}

impl Config {
    pub(super) fn trace(&self, stage: &str, flags: SET_DISPLAY_CONFIG_FLAGS) {
        let mut log = format!(
            "SetDisplayConfig {stage} flags={:#010x} paths={} modes={}",
            flags.0,
            self.paths.len(),
            self.modes.len()
        );
        for (i, path) in self.paths.iter().enumerate() {
            let s = path.sourceInfo;
            let t = path.targetInfo;
            // SAFETY: Both views of each index union initialize all 32 bits.
            let (si, ti) = unsafe { (s.Anonymous.modeInfoIdx, t.Anonymous.modeInfoIdx) };
            let _ = write!(
                log,
                "\n  path[{i}] flags={:#x} active={} source(luid={:#018x} id={} index={si:#010x} status={:#x}) target(luid={:#018x} id={} index={ti:#010x} status={:#x} available={} technology={} rotation={} scaling={} refresh={}/{} scan={})",
                path.flags,
                active(path),
                luid(s.adapterId),
                s.id,
                s.statusFlags,
                luid(t.adapterId),
                t.id,
                t.statusFlags,
                t.targetAvailable.0,
                t.outputTechnology.0,
                t.rotation.0,
                t.scaling.0,
                t.refreshRate.Numerator,
                t.refreshRate.Denominator,
                t.scanLineOrdering.0
            );
            if path.flags & DISPLAYCONFIG_PATH_SUPPORT_VIRTUAL_MODE != 0 {
                let _ = write!(
                    log,
                    " cloneGroup={} sourceMode={} desktopMode={} targetMode={}",
                    si & 0xffff,
                    si >> 16,
                    ti & 0xffff,
                    ti >> 16
                );
            }
        }
        for (i, mode) in self.modes.iter().enumerate() {
            let _ = write!(
                log,
                "\n  mode[{i}] type={} luid={:#018x} id={}",
                mode.infoType.0,
                luid(mode.adapterId),
                mode.id
            );
            // SAFETY: QueryDisplayConfig and our constructors initialize only
            // the member selected by infoType. Never dump the union as bytes.
            match mode.infoType {
                DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE => {
                    let s = unsafe { mode.Anonymous.sourceMode };
                    let _ = write!(
                        log,
                        " source={}x{} format={} position=({},{})",
                        s.width, s.height, s.pixelFormat.0, s.position.x, s.position.y
                    );
                }
                DISPLAYCONFIG_MODE_INFO_TYPE_TARGET => {
                    let t = unsafe { mode.Anonymous.targetMode.targetVideoSignalInfo };
                    // SAFETY: videoStandard also covers the full additional-signal bitfield.
                    let standard = unsafe { t.Anonymous.videoStandard };
                    let _ = write!(
                        log,
                        " target pixelRate={} hSync={}/{} vSync={}/{} active={}x{} total={}x{} videoStandard={standard:#010x} scan={}",
                        t.pixelRate,
                        t.hSyncFreq.Numerator,
                        t.hSyncFreq.Denominator,
                        t.vSyncFreq.Numerator,
                        t.vSyncFreq.Denominator,
                        t.activeSize.cx,
                        t.activeSize.cy,
                        t.totalSize.cx,
                        t.totalSize.cy,
                        t.scanLineOrdering.0
                    );
                }
                DISPLAYCONFIG_MODE_INFO_TYPE_DESKTOP_IMAGE => {
                    let image = unsafe { mode.Anonymous.desktopImageInfo };
                    let _ = write!(log, " desktop={image:?}");
                }
                _ => {}
            }
        }
        crate::extend_log(log);
    }
}
