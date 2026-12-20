//! A preinstalled fixed monitor pool. Only the install step persists a
//! topology. Each stream temporarily activates one exact adapter target.
use super::*;
use crate::pool_protocol::Pool;
use std::collections::BTreeSet;
use windows::{
    Win32::{
        Devices::DeviceAndDriverInstallation::{
            CM_DRP_HARDWAREID, CM_Get_DevNode_Registry_PropertyW, CM_LOCATE_DEVNODE_NORMAL,
            CM_Locate_DevNodeW, CR_SUCCESS,
        },
        Foundation::{CloseHandle, HANDLE, LUID, WAIT_ABANDONED, WAIT_OBJECT_0},
        System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject},
    },
    core::{PCWSTR, w},
};

// The monitor watchdog runs in a separate process. Serialize every CCD
// transaction, including cleanup after an abandoned mutex. Always take this
// after OWNED and re-query the current paths inside the lock.
pub(super) struct Guard(HANDLE);
impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: The same thread acquired this non-inheritable mutex.
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

pub(super) fn topology_lock() -> Result<Guard, String> {
    // SAFETY: No inherited handles, bounded wait and balanced closure.
    unsafe {
        let handle = CreateMutexW(None, false, w!("Local\\LocalDisplay.Topology.v1"))
            .map_err(|e| e.to_string())?;
        match WaitForSingleObject(handle, 5000) {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Guard(handle)),
            _ => {
                let _ = CloseHandle(handle);
                Err("Another Windows display change is still in progress.".into())
            }
        }
    }
}

fn check_hardware(instance: &str) -> Result<(), String> {
    let device: Vec<u16> = instance.encode_utf16().chain([0]).collect();
    let mut node = 0;
    let mut ids = [0u16; 1024];
    let mut bytes = size_of_val(&ids) as u32;
    let mut kind = 0;
    // SAFETY: Device ID is NUL-terminated. The property buffer is measured
    // in bytes and its type and length are checked before parsing MULTI_SZ.
    unsafe {
        if CM_Locate_DevNodeW(&mut node, PCWSTR(device.as_ptr()), CM_LOCATE_DEVNODE_NORMAL)
            != CR_SUCCESS
            || CM_Get_DevNode_Registry_PropertyW(
                node,
                CM_DRP_HARDWAREID,
                Some(&mut kind),
                Some(ids.as_mut_ptr().cast()),
                &mut bytes,
                0,
            ) != CR_SUCCESS
            || kind != 7
            || !bytes.is_multiple_of(2)
            || bytes as usize > size_of_val(&ids)
        {
            return Err(MISSING.into());
        }
    }
    let ids = &ids[..bytes as usize / 2];
    if !ids.ends_with(&[0, 0])
        || !ids
            .split(|c| *c == 0)
            .take_while(|id| !id.is_empty())
            .any(|id| text(id).eq_ignore_ascii_case(r"Root\MttVDD"))
    {
        return Err(MISSING.into());
    }
    Ok(())
}

const MISSING: &str = "The dedicated virtual display adapter is unavailable.";
const PRIMARY: &str =
    "Select a physical monitor as your main Windows display before disconnecting virtual displays.";

// The driver package and instance are verified at installation. Match the
// entire device instance, never a friendly name, adapter ordinal or prefix.
fn matches_instance(interface: &str, instance: &str) -> bool {
    let Some(path) = interface
        .strip_prefix(r"\\?\")
        .or_else(|| interface.strip_prefix(r"\??\"))
    else {
        return false;
    };
    let Some((device, guid)) = path.split_once("#{") else {
        return false;
    };
    guid.ends_with('}')
        && !guid.contains('#')
        && device.replace('#', "\\").eq_ignore_ascii_case(instance)
}

fn adapter_path(luid: LUID) -> Option<String> {
    let mut name = DISPLAYCONFIG_ADAPTER_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME,
            size: size_of::<DISPLAYCONFIG_ADAPTER_NAME>() as u32,
            adapterId: luid,
            id: 0,
        },
        ..Default::default()
    };
    // SAFETY: The header begins this writable packet of the indicated size.
    (unsafe { DisplayConfigGetDeviceInfo(&mut name.header) } == 0)
        .then(|| text(&name.adapterDevicePath))
}

// Inactive CCD paths may carry default target fields. A monitor interface
// returned for the exact adapter and target is independent evidence of arrival.
fn has_monitor(target: Target) -> bool {
    let [low, high, id] = target;
    let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
            adapterId: LUID {
                LowPart: low,
                HighPart: high as i32,
            },
            id,
        },
        ..Default::default()
    };
    // SAFETY: The header is the first field of the full writable packet.
    (unsafe { DisplayConfigGetDeviceInfo(&mut name.header) } == 0) && name.monitorDevicePath[0] != 0
}

impl Config {
    fn dedicated_pool(&self, instance: &str) -> Result<Pool, String> {
        check_hardware(instance)?;
        self.pool(instance, adapter_path, has_monitor)
    }

    fn pool(
        &self,
        instance: &str,
        mut lookup: impl FnMut(LUID) -> Option<String>,
        present: impl FnMut(Target) -> bool,
    ) -> Result<Pool, String> {
        let normalized = instance.to_ascii_uppercase();
        let suffix = normalized.strip_prefix(r"ROOT\DISPLAY\").ok_or(MISSING)?;
        if suffix.len() != 4 || !suffix.bytes().all(|c| c.is_ascii_digit()) {
            return Err(MISSING.into());
        }
        let mut visited = BTreeSet::new();
        let mut adapter = None;
        for path in &self.paths {
            let luid = path.targetInfo.adapterId;
            if visited.insert((luid.LowPart, luid.HighPart))
                && lookup(luid).is_some_and(|name| matches_instance(&name, instance))
                && adapter.replace(luid).is_some()
            {
                return Err("The virtual display adapter identity is ambiguous.".into());
            }
        }
        let adapter = adapter.ok_or(MISSING)?;
        let paths = self
            .paths
            .iter()
            .filter(|p| p.targetInfo.adapterId == adapter)
            .map(|path| {
                (
                    target(path),
                    path.targetInfo.targetAvailable.as_bool(),
                    active(path),
                )
            });
        Ok(Pool::classify(paths, present))
    }

    pub(super) fn excluding(mut self, removed: &BTreeSet<Target>) -> Result<Self, String> {
        self.paths
            .retain(|p| active(p) && !removed.contains(&target(p)));
        // Reject last-display removal and independent primary removal. A
        // cloned primary is safe if its original desktop source remains.
        if !self.paths.iter().any(|p| {
            self.source(p)
                .is_some_and(|s| s.position == POINTL::default())
        }) {
            return Err(PRIMARY.into());
        }
        // Reindex retained modes, preserving shared clone sources exactly.
        let mut indices = BTreeMap::new();
        let mut modes = Vec::new();
        let mut remap = |index: u32| -> Result<u32, String> {
            if index == NO_MODE {
                return Ok(index);
            }
            let mode = self.modes.get(index as usize).ok_or(CHANGED)?;
            Ok(*indices.entry(index).or_insert_with(|| {
                modes.push(*mode);
                (modes.len() - 1) as u32
            }))
        };
        for p in &mut self.paths {
            let indices = PathModes::read(p);
            PathModes {
                source: remap(indices.source)?,
                target: remap(indices.target)?,
                desktop: remap(indices.desktop)?,
            }
            .write(p)?;
        }
        self.modes = modes;
        Ok(self)
    }
}

pub(crate) struct Inventory {
    pub inactive: Vec<Target>,
    pub active: usize,
    pub summary: String,
}

impl Pool {
    fn summary(&self, count: usize) -> String {
        let ids = |set: &BTreeSet<Target>| set.iter().map(|id| id[2]).collect::<Vec<_>>();
        format!(
            "configured={count}, CCD targets={:?}, present={:?}, active={:?}, identified by monitor path={:?}",
            ids(&self.reported),
            ids(&self.available),
            ids(&self.enabled),
            ids(&self.recovered)
        )
    }
}

pub(crate) fn pool_targets(instance: &str, count: usize) -> Result<Inventory, String> {
    let owned = OWNED.lock().unwrap();
    let pool = Config::query(QDC_ALL_PATHS)?.dedicated_pool(instance)?;
    let inactive = pool
        .inactive()
        .filter(|t| !owned.values().any(|lease| lease.target == *t))
        .collect();
    Ok(Inventory {
        inactive,
        active: pool.enabled.len(),
        summary: pool.summary(count),
    })
}

pub fn prepare_pool(instance: &str, count: usize) -> Result<(), String> {
    if count == 0 {
        return Err(MISSING.into());
    }
    let mut last = String::new();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(20) {
        {
            let owned = OWNED.lock().unwrap();
            if !owned.is_empty() {
                return Err("Disconnect active displays before setup.".into());
            }
            let _guard = topology_lock()?;
            let config = Config::query(QDC_ALL_PATHS)?;
            match config.dedicated_pool(instance) {
                Ok(pool)
                    if pool.available.len() == count && pool.enabled.is_subset(&pool.available) =>
                {
                    crate::extend_log(format!("Before preparation: {}", pool.summary(count)));
                    Config::query(QDC_ONLY_ACTIVE_PATHS)?
                        .excluding(&pool.enabled)?
                        .submit("prepare", true)?;
                    let check = Config::query(QDC_ALL_PATHS)?.dedicated_pool(instance)?;
                    let report = check.summary(count);
                    crate::extend_log(format!("After preparation: {report}"));
                    if !check.enabled.is_empty() || check.available != pool.available {
                        return Err(format!(
                            "Preparation did not leave all monitors inactive. {report}"
                        ));
                    }
                    println!("Verified inactive monitors: {report}");
                    return Ok(());
                }
                Ok(pool) => last = pool.summary(count),
                Err(reason) => last = reason,
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err(format!(
        "Windows did not report exactly {count} virtual display targets for this adapter. {last}"
    ))
}

pub fn attach_pool(
    id: u32,
    width: u32,
    height: u32,
    hz: u32,
    target: Target,
    instance: &str,
) -> Result<(), String> {
    let owned = OWNED.lock().unwrap();
    let _guard = topology_lock()?;
    if owned.contains_key(&id) || owned.values().any(|l| l.target == target) {
        return Err("The display or receiver is already in use.".into());
    }
    let config = Config::query(QDC_ALL_PATHS)?;
    let pool = config.dedicated_pool(instance)?;
    if !pool.available.contains(&target) || pool.enabled.contains(&target) {
        return Err("Reserved virtual monitor is no longer inactive and available.".into());
    }
    // Only borrow a route from ALL_PATHS. Existing paths and mode indices
    // must come from a single current active snapshot.
    let current = Config::query(QDC_ONLY_ACTIVE_PATHS)?;
    let route = current.unused_route(&config, target, pool.recovered.contains(&target))?;
    let t = route.targetInfo;
    let mut preferred = DISPLAYCONFIG_TARGET_PREFERRED_MODE {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_PREFERRED_MODE,
            size: size_of::<DISPLAYCONFIG_TARGET_PREFERRED_MODE>() as u32,
            adapterId: t.adapterId,
            id: t.id,
        },
        ..Default::default()
    };
    // SAFETY: header is the first field of this full sized output packet.
    let rc = unsafe { DisplayConfigGetDeviceInfo(&mut preferred.header) };
    crate::extend_log(format!(
        "Target {target:?} preferred mode query returned {rc}, {}x{}. Requested {width}x{height} {hz} Hz.",
        preferred.width, preferred.height
    ));
    let size = (rc == 0 && preferred.width > 0 && preferred.height > 0)
        .then_some((preferred.width, preferred.height));
    current
        .activation(route, size)?
        .submit("activate monitor", false)
}

impl Config {
    fn unused_route(&self, all: &Self, id: Target, recovered: bool) -> Result<Path, String> {
        if self.paths.iter().any(|p| target(p) == id) {
            return Err("Reserved target became active before configuration.".into());
        }
        all.paths
            .iter()
            .find(|p| {
                !active(p)
                    && target(p) == id
                    && (p.targetInfo.targetAvailable.as_bool() || recovered)
                    && !self.paths.iter().any(|other| same_source(p, other))
            })
            .copied()
            .ok_or_else(|| "No inactive route with an unused Windows display source.".into())
    }

    fn activation(self, mut route: Path, preferred: Option<(u32, u32)>) -> Result<Self, String> {
        let mut current = self.excluding(&BTreeSet::new())?;
        if let Some((width, height)) = preferred {
            // Supply the monitor's preferred size and let CCD select its timing.
            return current.append_source(route, (width, height, 0));
        }
        // No preferred mode exposed. Request Windows best-mode selection
        // for this route alone, without trying an invalid mode first.
        route.flags |= DISPLAYCONFIG_PATH_ACTIVE;
        reset_path_modes(&mut route);
        route.targetInfo.rotation = DISPLAYCONFIG_ROTATION_IDENTITY;
        route.targetInfo.scaling = DISPLAYCONFIG_SCALING_PREFERRED;
        route.targetInfo.refreshRate = DISPLAYCONFIG_RATIONAL::default();
        route.targetInfo.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_UNSPECIFIED;
        current.paths.push(route);
        Ok(current)
    }

    fn requested_mode(self, id: Target, dimensions: (u32, u32, u32)) -> Result<Self, String> {
        let route = *self.independent(id).ok_or(CHANGED)?;
        // Drop only our old source and timing. Reindex retained modes (including
        // shared clone sources) before appending the replacement source.
        self.excluding(&BTreeSet::from([id]))?
            .append_source(route, dimensions)
    }

    fn pool_monitor(&self, target: Target, (w, h, hz): (u32, u32, u32)) -> Result<isize, String> {
        let path = self
            .independent(target)
            .ok_or("Target has no independent active Windows display path.")?;
        let source = self
            .source(path)
            .ok_or("Windows has not published the source mode.")?;
        let actual = rate(path);
        if (source.width, source.height) != (w, h)
            || actual.is_none_or(|r| r.abs_diff(hz * 1000) > 100)
        {
            let refresh = path.targetInfo.refreshRate;
            return Err(format!(
                "Requested {w}x{h} {hz} Hz, Windows source {} reported {}x{} {}/{} Hz.",
                path.sourceInfo.id,
                source.width,
                source.height,
                refresh.Numerator,
                refresh.Denominator
            ));
        }
        self.monitor(path).map(|m| m.0 as isize).ok_or_else(|| {
            format!(
                "GDI monitor does not yet match Windows source {} at ({}, {}).",
                path.sourceInfo.id, source.position.x, source.position.y
            )
        })
    }
}

// SetDisplayConfig can return before the active paths, mode and GDI
// HMONITOR agree. Observe without reapplying the layout. The watcher holds
// the reservation over the entire wait and rolls back on failure.
pub fn await_pool(
    id: u32,
    dimensions: (u32, u32, u32),
    target: Target,
    instance: &str,
) -> Result<isize, String> {
    let start = Instant::now();
    let mut previous = String::new();
    let mut configured = false;
    loop {
        let result = {
            let mut owned = OWNED.lock().unwrap();
            if owned.contains_key(&id) || owned.values().any(|l| l.target == target) {
                return Err("The display or receiver is already in use.".into());
            }
            let _guard = topology_lock()?;
            let config = Config::query(QDC_ONLY_ACTIVE_PATHS)?;
            let ready = config
                .independent(target)
                .and_then(|path| Some((config.source(path)?, rate(path)?)));
            let current = if let Some((source, refresh)) = ready {
                if !config.dedicated_pool(instance)?.enabled.contains(&target) {
                    return Err("Active target is not on the dedicated adapter.".into());
                }
                if !configured {
                    crate::extend_log(format!(
                        "Independent monitor active: {}x{} at {refresh} mHz, position ({}, {})",
                        source.width, source.height, source.position.x, source.position.y
                    ));
                }
                if !configured
                    && ((source.width, source.height) != (dimensions.0, dimensions.1)
                        || refresh.abs_diff(dimensions.2 * 1000) > 100)
                {
                    // Failure is terminal. Never replay a rejected configuration.
                    config
                        .requested_mode(target, dimensions)?
                        .submit("requested mode", false)?;
                    configured = true;
                    Err("Waiting for the requested monitor mode.".to_owned())
                } else {
                    configured = true;
                    config.pool_monitor(target, dimensions)
                }
            } else {
                Err("Windows has not published an independent active mode.".to_owned())
            };
            if let Ok(monitor) = current {
                owned.insert(
                    id,
                    Lease {
                        generation: next_generation(),
                        target,
                        monitor,
                        dimensions,
                    },
                );
            }
            current
        };
        let elapsed = start.elapsed();
        match result {
            Ok(monitor) => {
                crate::extend_log(format!(
                    "Target {target:?} independent mode and GDI monitor ready after {} ms",
                    elapsed.as_millis()
                ));
                return Ok(monitor);
            }
            Err(reason) => {
                if previous != reason {
                    crate::extend_log(format!("Waiting for target {target:?}: {reason}"));
                    previous = reason;
                }
                if elapsed >= Duration::from_millis(2500) {
                    return Err(format!("Monitor activation timed out. {previous}"));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(80));
    }
}

pub fn detach_pool(target: Target, instance: &str) -> Result<(), String> {
    let _owned = OWNED.lock().unwrap();
    let _guard = topology_lock()?;
    deactivate(target, instance)
}

fn deactivate(target: Target, instance: &str) -> Result<(), String> {
    let config = Config::query(QDC_ALL_PATHS)?;
    let pool = config.dedicated_pool(instance)?;
    if !pool.enabled.contains(&target) {
        return if pool.available.contains(&target) {
            Ok(())
        } else {
            Err(MISSING.into())
        };
    }
    Config::query(QDC_ONLY_ACTIVE_PATHS)?
        .excluding(&BTreeSet::from([target]))?
        .submit("disconnect", false)?;
    // Wait for readback only. Never repeat a rejected SetDisplayConfig.
    let start = Instant::now();
    loop {
        let current = Config::query(QDC_ONLY_ACTIVE_PATHS)?;
        if !current.paths.iter().any(|p| super::target(p) == target) {
            return Ok(());
        }
        if start.elapsed() >= Duration::from_millis(600) {
            return Err(CHANGED.into());
        }
        std::thread::sleep(Duration::from_millis(80));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const INSTANCE: &str = r"ROOT\DISPLAY\0001";
    fn config() -> Config {
        let mut config = Config {
            paths: Vec::new(),
            modes: Vec::new(),
        };
        for (adapter, id, x) in [(1, 0, 0), (2, 0, 1920), (2, 1, 3840)] {
            let luid = LUID {
                LowPart: adapter,
                HighPart: 0,
            };
            let mut path = Path {
                flags: DISPLAYCONFIG_PATH_ACTIVE,
                ..Default::default()
            };
            path.sourceInfo.adapterId = luid;
            path.targetInfo.adapterId = luid;
            path.targetInfo.targetAvailable = true.into();
            path.sourceInfo.id = id;
            path.targetInfo.id = id;
            path.sourceInfo.Anonymous.modeInfoIdx = config.modes.len() as u32;
            path.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
            config.paths.push(path);
            config.modes.push(Mode {
                infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
                adapterId: luid,
                id,
                Anonymous: DISPLAYCONFIG_MODE_INFO_0 {
                    sourceMode: DISPLAYCONFIG_SOURCE_MODE {
                        position: POINTL { x, y: 0 },
                        width: 1920,
                        height: 1080,
                        ..Default::default()
                    },
                },
            });
        }
        config
    }

    #[test]
    fn activate_only_the_spare_route_then_replace_only_its_mode() {
        let id = [2, 0, 7];
        let mut all = config();
        let mut busy = all.paths[1];
        busy.flags = 0;
        busy.targetInfo.id = id[2];
        busy.sourceInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
        all.paths.push(busy);
        assert!(config().unused_route(&all, id, false).is_err());
        let mut spare = busy;
        spare.sourceInfo.id = 9;
        all.paths.push(spare);
        let route = config().unused_route(&all, id, false).unwrap();
        assert_eq!(route.sourceInfo.id, 9);
        let automatic = config().activation(route, None).unwrap();
        automatic.check_submission().unwrap();
        assert_eq!(automatic.modes.len(), 3);
        assert!(
            automatic
                .source(automatic.independent(id).unwrap())
                .is_none()
        );
        let mut preferred = config().activation(route, Some((1280, 720))).unwrap();
        preferred.check_submission().unwrap();
        let first = preferred.independent(id).unwrap();
        assert_eq!(rate(first), None);
        assert_eq!(
            first.targetInfo.scanLineOrdering,
            DISPLAYCONFIG_SCANLINE_ORDERING_UNSPECIFIED
        );
        assert_eq!(preferred.source(first).unwrap().width, 1280);
        // Simulate Windows returning a target timing for the first mode.
        preferred.paths[3].targetInfo.Anonymous.modeInfoIdx = 4;
        preferred.modes.push(Mode {
            infoType: DISPLAYCONFIG_MODE_INFO_TYPE_TARGET,
            id: id[2],
            adapterId: route.targetInfo.adapterId,
            ..Default::default()
        });
        preferred.check_submission().unwrap();
        let requested = preferred.requested_mode(id, (1920, 1080, 60)).unwrap();
        requested.check_submission().unwrap();
        assert_eq!((requested.paths.len(), requested.modes.len()), (4, 4));
        let changed = requested.independent(id).unwrap();
        assert_eq!(rate(changed), Some(60_000));
        assert_eq!(requested.source(changed).unwrap().width, 1920);
        for old in config().paths {
            let kept = requested.independent(target(&old)).unwrap();
            assert!(same_source(&old, kept));
            assert_eq!(config().source(&old), requested.source(kept));
        }
    }

    #[test]
    fn rejects_invalid_indices_and_bad_adapter_or_mode_references() {
        let mut layout = config();
        layout.check_submission().unwrap();
        layout.paths[1].sourceInfo.Anonymous.modeInfoIdx = 0;
        assert!(layout.check_submission().is_err());
        let mut layout = config();
        layout.paths[1].targetInfo.Anonymous.modeInfoIdx = 1;
        assert!(layout.check_submission().is_err());
        let mut layout = config();
        layout.paths[1].flags |= DISPLAYCONFIG_PATH_SUPPORT_VIRTUAL_MODE;
        assert!(layout.check_submission().is_err());
        let mut layout = config();
        layout.modes.push(layout.modes[1]);
        assert!(layout.check_submission().is_err());
        let mut layout = config();
        layout.paths[2].sourceInfo = layout.paths[1].sourceInfo;
        layout.modes.pop();
        layout.check_submission().unwrap();
        layout.paths[2].sourceInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
        assert!(layout.check_submission().is_err());
    }

    #[test]
    fn exact_adapter_only_and_duplicate_routes_do_not_free_an_active_target() {
        let mut config = config();
        config.paths[2].flags = 0;
        let mut alternate = config.paths[1];
        alternate.flags = 0;
        alternate.sourceInfo.id = 1;
        config.paths.push(alternate);
        let pool = config
            .pool(
                INSTANCE,
                |luid| {
                    Some(if luid.LowPart == 2 {
                        r"\\?\root#display#0001#{guid}".into()
                    } else {
                        r"\\?\ROOT#DISPLAY#00010#{guid}".into()
                    })
                },
                |_| false,
            )
            .unwrap();
        assert_eq!(pool.available, BTreeSet::from([[2, 0, 0], [2, 0, 1]]));
        assert_eq!(pool.enabled, BTreeSet::from([[2, 0, 0]]));
        assert!(
            config
                .pool(
                    INSTANCE,
                    |_| Some(r"\\?\ROOT#DISPLAY#0001#{guid}".into()),
                    |_| false
                )
                .is_err()
        );
    }

    #[test]
    fn missing_availability_requires_a_confirmed_inactive_monitor_on_the_kit_adapter() {
        let mut config = config();
        for path in &mut config.paths {
            path.targetInfo.targetAvailable = false.into();
        }
        config.paths[2].flags = 0;
        let query = |present| {
            config
                .pool(
                    INSTANCE,
                    |luid| (luid.LowPart == 2).then(|| r"\\?\ROOT#DISPLAY#0001#{guid}".into()),
                    |id| {
                        assert_eq!(id, [2, 0, 1]);
                        present
                    },
                )
                .unwrap()
        };
        assert!(query(false).available.is_empty());
        assert_eq!(query(true).recovered, BTreeSet::from([[2, 0, 1]]));
    }

    #[test]
    fn inactive_and_wrong_mode_are_distinguished_before_gdi_lookup() {
        let mut config = config();
        let target = [2, 0, 1];
        let mode = (1920, 1080, 60);
        assert!(
            config
                .pool_monitor(target, mode)
                .unwrap_err()
                .contains("reported")
        );
        config.paths[2].flags = 0;
        assert!(
            config
                .pool_monitor(target, mode)
                .unwrap_err()
                .contains("independent")
        );
    }

    #[test]
    fn removing_one_virtual_target_preserves_others_and_refuses_primary_removal() {
        let remaining = config().excluding(&BTreeSet::from([[2, 0, 0]])).unwrap();
        assert_eq!(remaining.paths.len(), 2);
        assert_eq!(
            remaining
                .source(remaining.independent([2, 0, 1]).unwrap())
                .unwrap()
                .position
                .x,
            3840
        );
        assert!(remaining.independent([1, 0, 0]).is_some());
        assert!(config().excluding(&BTreeSet::from([[1, 0, 0]])).is_err());
        assert!(
            config()
                .excluding(&BTreeSet::from([[1, 0, 0], [2, 0, 0], [2, 0, 1]]))
                .is_err()
        );
    }

    #[test]
    fn removes_one_virtual_path_without_losing_the_remaining_desktop_image() {
        let mut config = config();
        let kept = &mut config.paths[2];
        kept.flags |= windows::Win32::Graphics::Gdi::DISPLAYCONFIG_PATH_SUPPORT_VIRTUAL_MODE;
        kept.sourceInfo.Anonymous.modeInfoIdx = (2 << 16) | 0xffff;
        kept.targetInfo.Anonymous.modeInfoIdx = (3 << 16) | 4;
        for info_type in [
            DISPLAYCONFIG_MODE_INFO_TYPE_TARGET,
            DISPLAYCONFIG_MODE_INFO_TYPE_DESKTOP_IMAGE,
        ] {
            config.modes.push(Mode {
                infoType: info_type,
                adapterId: kept.targetInfo.adapterId,
                id: kept.targetInfo.id,
                ..Default::default()
            });
        }
        let layout = config.excluding(&BTreeSet::from([[2, 0, 0]])).unwrap();
        layout.check_submission().unwrap();
        let kept = layout.independent([2, 0, 1]).unwrap();
        assert_eq!(layout.source(kept).unwrap().position.x, 3840);
        assert_eq!(
            unsafe { kept.sourceInfo.Anonymous.modeInfoIdx },
            0x0001_ffff
        );
        assert_eq!(
            unsafe { kept.targetInfo.Anonymous.modeInfoIdx },
            0x0002_0003
        );
        assert_eq!(
            layout.modes[3].infoType,
            DISPLAYCONFIG_MODE_INFO_TYPE_DESKTOP_IMAGE
        );
    }

    #[test]
    fn distinct_adapter_sources_at_the_same_position_are_not_independent() {
        let mut config = config();
        let path = &mut config.paths[1];
        path.flags |= DISPLAYCONFIG_PATH_SUPPORT_VIRTUAL_MODE;
        path.sourceInfo.Anonymous.modeInfoIdx = (1 << 16) | 0xffff;
        config.modes[1].Anonymous.sourceMode = DISPLAYCONFIG_SOURCE_MODE {
            position: POINTL::default(),
            width: 1920,
            height: 1080,
            ..Default::default()
        };
        assert!(!same_source(&config.paths[0], &config.paths[1]));
        assert!(config.independent([2, 0, 0]).is_none());
        assert!(config.independent([2, 0, 1]).is_some());
    }
}
