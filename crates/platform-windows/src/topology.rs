//! Use Windows desktop pixels for topology (including on mixed-DPI desktops).
//! DPI affects the size of content on the monitor, not its desktop bounds.
mod pool;
mod trace;
pub(crate) use pool::pool_targets;
pub use pool::{attach_pool, await_pool, detach_pool, prepare_pool};

use std::{
    collections::BTreeMap,
    sync::Mutex,
    time::{Duration, Instant},
};
use windows::Win32::{
    Devices::Display::*,
    Foundation::{ERROR_INSUFFICIENT_BUFFER, POINT, POINTL},
    Graphics::Gdi::{
        DISPLAYCONFIG_PATH_ACTIVE, DISPLAYCONFIG_PATH_MODE_IDX_INVALID,
        DISPLAYCONFIG_PATH_SUPPORT_VIRTUAL_MODE, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONULL,
        MONITORINFOEXW, MonitorFromPoint,
    },
    UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
};

pub struct Display {
    pub id: u32,
    pub name: String,
    pub lease_id: Option<u64>,
    pub main: bool,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub refresh_millihertz: Option<u32>,
    pub dpi: u32,
}

type Path = DISPLAYCONFIG_PATH_INFO;
type Mode = DISPLAYCONFIG_MODE_INFO;
struct Config {
    paths: Vec<Path>,
    modes: Vec<Mode>,
}

type Target = [u32; 3];
struct Lease {
    target: Target,
    generation: u64,
    monitor: isize,
    dimensions: (u32, u32, u32),
}

// Serialize local read/modify/write operations. Do not hold this lock while
// waiting for a monitor to arrive or for another Windows topology change.
static OWNED: Mutex<BTreeMap<u32, Lease>> = Mutex::new(BTreeMap::new());
const CHANGED: &str = "The Windows display layout changed. Reconnect the display.";

fn text(wide: &[u16]) -> String {
    String::from_utf16_lossy(wide.split(|&v| v == 0).next().unwrap_or_default())
}

fn target(path: &Path) -> Target {
    let t = path.targetInfo;
    [t.adapterId.LowPart, t.adapterId.HighPart as u32, t.id]
}

const NO_MODE: u32 = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
const NO_PACKED_INDEX: u32 = u16::MAX as u32;

struct PathModes {
    source: u32,
    target: u32,
    desktop: u32,
}

impl PathModes {
    fn read(path: &Path) -> Self {
        // SAFETY: Both layouts initialize the full 32-bit index words.
        let (source, target) = unsafe {
            (
                path.sourceInfo.Anonymous.modeInfoIdx,
                path.targetInfo.Anonymous.modeInfoIdx,
            )
        };
        let unpack = |index| {
            if index == NO_PACKED_INDEX {
                NO_MODE
            } else {
                index
            }
        };
        if path.flags & DISPLAYCONFIG_PATH_SUPPORT_VIRTUAL_MODE != 0 {
            Self {
                source: unpack(source >> 16),
                target: unpack(target >> 16),
                desktop: unpack(target & NO_PACKED_INDEX),
            }
        } else {
            Self {
                source,
                target,
                desktop: NO_MODE,
            }
        }
    }

    fn write(self, path: &mut Path) -> Result<(), String> {
        let pack = |index| match index {
            NO_MODE => Ok(NO_PACKED_INDEX),
            n if n < NO_PACKED_INDEX => Ok(n),
            _ => Err(CHANGED),
        };
        if path.flags & DISPLAYCONFIG_PATH_SUPPORT_VIRTUAL_MODE != 0 {
            // SAFETY: The low word is the original clone group from CCD.
            let clone_group = unsafe { path.sourceInfo.Anonymous.modeInfoIdx } & NO_PACKED_INDEX;
            path.sourceInfo.Anonymous.modeInfoIdx = (pack(self.source)? << 16) | clone_group;
            path.targetInfo.Anonymous.modeInfoIdx =
                (pack(self.target)? << 16) | pack(self.desktop)?;
        } else {
            path.sourceInfo.Anonymous.modeInfoIdx = self.source;
            path.targetInfo.Anonymous.modeInfoIdx = self.target;
        }
        Ok(())
    }
}

fn reset_path_modes(path: &mut Path) {
    // All ones indicates untouched mode selection in either layout and no clone group.
    path.sourceInfo.Anonymous.modeInfoIdx = NO_MODE;
    path.targetInfo.Anonymous.modeInfoIdx = NO_MODE;
}

fn active(path: &Path) -> bool {
    path.flags & DISPLAYCONFIG_PATH_ACTIVE != 0
}
fn same_source(a: &Path, b: &Path) -> bool {
    a.sourceInfo.adapterId == b.sourceInfo.adapterId && a.sourceInfo.id == b.sourceInfo.id
}

impl Config {
    fn query(flags: QUERY_DISPLAY_CONFIG_FLAGS) -> Result<Self, String> {
        // Legacy CCD can represent virtual monitors as clone targets on a
        // physical adapter, hiding their actual identity and active state.
        let flags = flags | QDC_VIRTUAL_MODE_AWARE;
        for _ in 0..3 {
            let (mut n, mut m) = (0, 0);
            // SAFETY: The counts give allocated capacities on input. A racing
            // display hotplug can require larger buffers, in which case retry.
            unsafe {
                GetDisplayConfigBufferSizes(flags, &mut n, &mut m)
                    .ok()
                    .map_err(|e| e.to_string())?;
                let mut paths = vec![Path::default(); n as usize];
                let mut modes = vec![Mode::default(); m as usize];
                let result = QueryDisplayConfig(
                    flags,
                    &mut n,
                    paths.as_mut_ptr(),
                    &mut m,
                    modes.as_mut_ptr(),
                    None,
                );
                if result == ERROR_INSUFFICIENT_BUFFER {
                    continue;
                }
                result.ok().map_err(|e| e.to_string())?;
                paths.truncate(n as usize);
                modes.truncate(m as usize);
                return Ok(Self { paths, modes });
            }
        }
        Err(CHANGED.into())
    }

    fn source(&self, path: &Path) -> Option<DISPLAYCONFIG_SOURCE_MODE> {
        let mode = self.modes.get(PathModes::read(path).source as usize)?;
        if mode.infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE
            || mode.adapterId != path.sourceInfo.adapterId
            || mode.id != path.sourceInfo.id
        {
            return None;
        }
        // SAFETY: The checked mode type selects the sourceMode union member.
        Some(unsafe { mode.Anonymous.sourceMode })
    }

    fn independent(&self, id: Target) -> Option<&Path> {
        let mut candidates = self.paths.iter().filter(|p| active(p) && target(p) == id);
        let path = candidates.next()?;
        let source = self.source(path);
        if candidates.next().is_some()
            || self.paths.iter().any(|other| {
                active(other)
                    && !std::ptr::eq(path, other)
                    && (same_source(path, other)
                        // Windows can clone across adapters with distinct source IDs.
                        || source.zip(self.source(other)).is_some_and(|(a, b)| a.position == b.position))
            })
        {
            return None;
        }
        Some(path)
    }

    fn monitor(&self, path: &Path) -> Option<HMONITOR> {
        let source = self.source(path)?;
        let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            },
            ..Default::default()
        };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: Both packets begin with the Windows header and carry the
        // full structure size. Never fall back to the primary display.
        unsafe {
            let monitor = MonitorFromPoint(
                POINT {
                    x: source.position.x,
                    y: source.position.y,
                },
                MONITOR_DEFAULTTONULL,
            );
            if monitor.is_invalid()
                || !GetMonitorInfoW(monitor, &mut info.monitorInfo).as_bool()
                || DisplayConfigGetDeviceInfo(&mut name.header) != 0
                || !text(&name.viewGdiDeviceName).eq_ignore_ascii_case(&text(&info.szDevice))
            {
                return None;
            }
            Some(monitor)
        }
    }

    fn resolve(&self, id: Target, (w, h, hz): (u32, u32, u32)) -> Option<isize> {
        let path = self.independent(id)?;
        let source = self.source(path)?;
        if (source.width, source.height) != (w, h) || rate(path)?.abs_diff(hz * 1000) > 100 {
            return None;
        }
        Some(self.monitor(path)?.0 as isize)
    }

    // Validate the representation before calling Windows. Existing clones
    // may share a source only when they reference the same source mode.
    fn check_submission(&self) -> Result<(), String> {
        let mut keys = std::collections::BTreeSet::new();
        for (i, mode) in self.modes.iter().enumerate() {
            let key = (
                mode.infoType.0,
                mode.adapterId.LowPart,
                mode.adapterId.HighPart,
                mode.id,
            );
            if !keys.insert(key) {
                return Err(format!("Duplicate display mode identity at index {i}."));
            }
        }
        let mut sources = BTreeMap::new();
        let mut targets = std::collections::BTreeSet::new();
        for (i, path) in self.paths.iter().enumerate() {
            if !active(path) || !targets.insert(target(path)) {
                return Err(format!("Inactive or duplicate target path {i}."));
            }
            let s = path.sourceInfo;
            let t = path.targetInfo;
            let PathModes {
                source: si,
                target: ti,
                desktop,
            } = PathModes::read(path);
            let key = (s.adapterId.LowPart, s.adapterId.HighPart, s.id);
            if sources.insert(key, si).is_some_and(|old| old != si) {
                return Err(format!("Conflicting source mode indices on path {i}."));
            }
            if si == NO_MODE {
                if ti != NO_MODE || desktop != NO_MODE {
                    return Err(format!("Target mode without a source mode on path {i}."));
                }
            } else if self.source(path).is_none() {
                return Err(format!("Invalid source mode {si} on path {i}."));
            }
            for (index, kind) in [
                (ti, DISPLAYCONFIG_MODE_INFO_TYPE_TARGET),
                (desktop, DISPLAYCONFIG_MODE_INFO_TYPE_DESKTOP_IMAGE),
            ] {
                if index != NO_MODE
                    && !self.modes.get(index as usize).is_some_and(|m| {
                        m.infoType == kind && m.adapterId == t.adapterId && m.id == t.id
                    })
                {
                    return Err(format!(
                        "Invalid display mode {index} of type {} on path {i}.",
                        kind.0
                    ));
                }
            }
        }
        Ok(())
    }

    fn apply(&self) -> Result<(), String> {
        self.submit("layout", false)
    }

    fn submit(&self, stage: &str, save: bool) -> Result<(), String> {
        if let Err(reason) = self.check_submission() {
            self.trace(
                &format!("{stage} blocked before validation"),
                SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_VIRTUAL_MODE_AWARE | SDC_VALIDATE,
            );
            return Err(format!("{stage}: {reason}"));
        }
        let apply = if save {
            SDC_APPLY | SDC_SAVE_TO_DATABASE
        } else {
            SDC_APPLY
        };
        for (action, operation) in [("validate", SDC_VALIDATE), ("apply", apply)] {
            let flags = SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_VIRTUAL_MODE_AWARE | operation;
            self.trace(&format!("{stage} {action}"), flags);
            // SAFETY: the windows crate supplies lengths from the two live slices.
            let status = unsafe { SetDisplayConfig(Some(&self.paths), Some(&self.modes), flags) };
            crate::extend_log(format!(
                "SetDisplayConfig {stage} {action} returned {status} ({status:#010x})"
            ));
            if status != 0 {
                return Err(format!(
                    "SetDisplayConfig {stage} {action} failed: {}",
                    std::io::Error::from_raw_os_error(status)
                ));
            }
        }
        Ok(())
    }

    fn extended(self, id: Target, (width, height, hz): (u32, u32, u32)) -> Result<Self, String> {
        // Find an unused source for this target. Never steal a source that
        // drives a physical display or another receiver.
        let matches = |p: &Path| p.targetInfo.targetAvailable.as_bool() && target(p) == id;
        let path = self
            .paths
            .iter()
            .find(|p| {
                matches(p)
                    && !self
                        .paths
                        .iter()
                        .any(|q| active(q) && !matches(q) && same_source(p, q))
            })
            .copied()
            .ok_or(CHANGED)?;
        self.excluding(&std::collections::BTreeSet::from([id]))?
            .append_source(path, (width, height, hz))
    }

    fn append_source(
        mut self,
        mut path: Path,
        (width, height, hz): (u32, u32, u32),
    ) -> Result<Self, String> {
        let right = self
            .paths
            .iter()
            .map(|p| self.source(p).map(|s| s.position.x + s.width as i32))
            .collect::<Option<Vec<_>>>()
            .ok_or(CHANGED)?;
        let edge = right
            .into_iter()
            .enumerate()
            .max_by_key(|&(_, x)| x)
            .ok_or(CHANGED)?;
        let position = POINTL {
            x: edge.1,
            y: self.source(&self.paths[edge.0]).ok_or(CHANGED)?.position.y,
        };
        path.flags |= DISPLAYCONFIG_PATH_ACTIVE;
        let source = Mode {
            infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
            id: path.sourceInfo.id,
            adapterId: path.sourceInfo.adapterId,
            Anonymous: DISPLAYCONFIG_MODE_INFO_0 {
                sourceMode: DISPLAYCONFIG_SOURCE_MODE {
                    width,
                    height,
                    pixelFormat: DISPLAYCONFIG_PIXELFORMAT_32BPP,
                    position,
                },
            },
        };
        // CCD permits a single source-mode entry for each (adapter, source)
        // pair, including when the previous mode was the wrong resolution.
        let slot = self.modes.iter().position(|m| {
            m.infoType == source.infoType && m.adapterId == source.adapterId && m.id == source.id
        });
        let source_index = if let Some(index) = slot {
            self.modes[index] = source;
            index as u32
        } else {
            self.modes.push(source);
            (self.modes.len() - 1) as u32
        };
        reset_path_modes(&mut path);
        PathModes {
            source: source_index,
            target: NO_MODE,
            desktop: NO_MODE,
        }
        .write(&mut path)?;
        path.targetInfo.rotation = DISPLAYCONFIG_ROTATION_IDENTITY;
        path.targetInfo.scaling = DISPLAYCONFIG_SCALING_IDENTITY;
        if hz == 0 {
            path.targetInfo.refreshRate = DISPLAYCONFIG_RATIONAL::default();
            path.targetInfo.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_UNSPECIFIED;
        } else {
            path.targetInfo.refreshRate = DISPLAYCONFIG_RATIONAL {
                Numerator: hz,
                Denominator: 1,
            };
            path.targetInfo.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE;
        }
        self.paths.push(path);
        Ok(self)
    }
}

fn rate(path: &Path) -> Option<u32> {
    let r = path.targetInfo.refreshRate;
    ((r.Numerator as u64) * 1000)
        .checked_div(r.Denominator as u64)
        .map(|v| v as u32)
}

fn next_generation() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub fn activate(
    id: u32,
    width: u32,
    height: u32,
    hz: u32,
    target: Target,
) -> Result<isize, String> {
    let dimensions = (width, height, hz);
    let start = Instant::now();
    let mut configured = false;
    let mut error = "Windows did not activate an independent Local Display monitor.".to_owned();
    while start.elapsed() < Duration::from_secs(6) {
        {
            let mut owned = OWNED.lock().unwrap();
            if let Ok(config) = Config::query(QDC_ONLY_ACTIVE_PATHS)
                && let Some(monitor) = config.resolve(target, dimensions)
            {
                owned.insert(
                    id,
                    Lease {
                        generation: next_generation(),
                        target,
                        monitor,
                        dimensions,
                    },
                );
                return Ok(monitor);
            }
            if !configured
                && start.elapsed() > Duration::from_millis(800)
                && let Ok(_guard) = pool::topology_lock()
                && let Ok(config) = Config::query(QDC_ALL_PATHS)
            {
                match config.extended(target, dimensions) {
                    Ok(layout) => {
                        layout.apply()?;
                        configured = true;
                    }
                    Err(e) => error = e,
                }
            }
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    Err(error)
}

pub fn release(id: u32) {
    OWNED.lock().unwrap().remove(&id);
}

pub fn verify(id: u32, monitor: isize) -> Result<(), String> {
    let owned = OWNED.lock().unwrap();
    let lease = owned.get(&id).ok_or(CHANGED)?;
    if lease.monitor != monitor
        || Config::query(QDC_ONLY_ACTIVE_PATHS)?.resolve(lease.target, lease.dimensions)
            != Some(monitor)
    {
        return Err(CHANGED.into());
    }
    Ok(())
}

pub fn move_display(id: u32, generation: u64, x: i32, y: i32) -> Result<(), String> {
    let owned = OWNED.lock().unwrap();
    let lease = owned
        .get(&id)
        .filter(|l| l.generation == generation)
        .ok_or(CHANGED)?;
    let _guard = pool::topology_lock()?;
    let mut config = Config::query(QDC_ONLY_ACTIVE_PATHS)?;
    if config.resolve(lease.target, lease.dimensions) != Some(lease.monitor) {
        return Err(CHANGED.into());
    }
    let path = config.independent(lease.target).ok_or(CHANGED)?;
    let source = config.source(path).ok_or(CHANGED)?;
    if source.position == POINTL::default() {
        return Err(CHANGED.into());
    }
    let index = PathModes::read(path).source as usize;
    config.modes[index].Anonymous.sourceMode = DISPLAYCONFIG_SOURCE_MODE {
        position: POINTL { x, y },
        ..source
    };
    config.apply()
}

pub fn displays() -> Vec<Display> {
    let owned = OWNED.lock().unwrap();
    let Ok(config) = Config::query(QDC_ONLY_ACTIVE_PATHS) else {
        return Vec::new();
    };
    config
        .paths
        .iter()
        .enumerate()
        .filter_map(|(index, p)| {
            let s = config.source(p)?;
            let lease = owned
                .iter()
                .find(|(_, l)| {
                    l.target == target(p)
                        && config.resolve(l.target, l.dimensions) == Some(l.monitor)
                })
                .map(|(&id, l)| (id, l.generation));
            let mut dpi = 96;
            if let Some(monitor) = config.monitor(p) {
                let mut vertical = 96;
                // SAFETY: Read only effective DPI for this active display.
                let _ = unsafe {
                    GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut vertical)
                };
            }
            let number = index as u32 + 1;
            Some(Display {
                id: lease.map_or_else(
                    || {
                        (1..=u32::MAX)
                            .filter(|i| !owned.contains_key(i))
                            .nth(index)
                            .unwrap()
                    },
                    |l| l.0,
                ),
                lease_id: lease.map(|l| l.1),
                name: if lease.is_some() {
                    format!("Local Display {number}")
                } else {
                    format!("Display {number}")
                },
                main: s.position == POINTL::default(),
                x: s.position.x,
                y: s.position.y,
                width: s.width,
                height: s.height,
                refresh_millihertz: rate(p),
                dpi,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clone_is_never_captured_or_moved_and_a_free_source_can_extend_it() {
        let mut physical = Path {
            flags: DISPLAYCONFIG_PATH_ACTIVE,
            ..Default::default()
        };
        physical.sourceInfo.Anonymous.modeInfoIdx = 0;
        physical.targetInfo.Anonymous.modeInfoIdx = NO_MODE;
        physical.targetInfo.targetAvailable = true.into();
        let mut clone = physical;
        clone.targetInfo.id = 7;
        let mut spare = clone;
        spare.flags = 0;
        spare.sourceInfo.id = 3;
        let mut config = Config {
            paths: vec![physical, clone],
            modes: vec![Mode {
                infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
                Anonymous: DISPLAYCONFIG_MODE_INFO_0 {
                    sourceMode: DISPLAYCONFIG_SOURCE_MODE {
                        width: 2560,
                        height: 1440,
                        ..Default::default()
                    },
                },
                ..Default::default()
            }],
        };
        let id = [0, 0, 7];
        assert!(config.independent(id).is_none());
        config.paths.push(spare);
        let next = config.extended(id, (1920, 1080, 60)).unwrap();
        assert_eq!(next.paths.len(), 2);
        let display = next.independent(id).unwrap();
        assert_eq!(display.sourceInfo.id, 3);
        let mode = next.source(display).unwrap();
        assert_eq!(
            (mode.position.x, mode.width, mode.height),
            (2560, 1920, 1080)
        );
        assert_eq!(rate(display), Some(60000));
        assert_eq!(next.source(&physical).unwrap().position, POINTL::default());
        assert!(next.independent([1, 0, 7]).is_none());
    }
}
