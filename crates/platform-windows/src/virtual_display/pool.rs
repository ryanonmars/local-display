//! VirtualDrivers 26.12.3 restarts the entire adapter on SETDISPLAYCOUNT.
//! Reserve one inactive target instead. A separate, unelevated copy of this
//! executable holds the reservation and disconnects it on capture pipe EOF,
//! even if the main app crashes between activation and the first video frame.
use crate::{
    pool_protocol::{self, Target},
    topology,
};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::{
            ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError, HANDLE, SetLastError, WAIT_TIMEOUT,
        },
        System::Threading::{CREATE_NO_WINDOW, CreateMutexW, WaitForSingleObject},
    },
    core::PCWSTR,
};

const MISSING: &str = "Run Install.cmd to set up the dedicated virtual display adapter.";
struct Pool {
    instance: String,
    count: usize,
    _file: File,
}

impl Pool {
    fn open(exclusive: bool) -> Result<Self, String> {
        let root = std::env::var_os("ProgramFiles").ok_or(MISSING)?;
        let path = PathBuf::from(root)
            .join("Local Display VDD")
            .join("pool.txt");
        // Keep setup and removal mutually exclusive with all watcher sessions.
        let mut file = OpenOptions::new()
            .read(true)
            .share_mode(if exclusive { 0 } else { 1 })
            .open(path)
            .map_err(|e| format!("Cannot open virtual monitor pool record: {e}"))?;
        let mut data = String::new();
        (&mut file)
            .take(513)
            .read_to_string(&mut data)
            .map_err(|_| MISSING)?;
        let (instance, count) = pool_protocol::parse(&data).ok_or(MISSING)?;
        Ok(Self {
            instance,
            count,
            _file: file,
        })
    }
}

pub(super) fn installed() -> bool {
    Pool::open(false).is_ok_and(|pool| topology::pool_targets(&pool.instance, pool.count).is_ok())
}

pub fn prepare() -> Result<(), String> {
    let pool = Pool::open(true)?;
    topology::prepare_pool(&pool.instance, pool.count)
}

fn reserve(target: Target) -> Result<Option<OwnedHandle>, String> {
    let [low, high, id] = target;
    let name: Vec<_> = format!("Local\\LocalDisplay.VDD.{high:08x}{low:08x}.{id}\0")
        .encode_utf16()
        .collect();
    // SAFETY: a terminated name. Object existence, not mutex ownership, is
    // the reservation. Closing the last handle also works on process death.
    unsafe {
        SetLastError(ERROR_SUCCESS);
        let handle = CreateMutexW(None, false, PCWSTR(name.as_ptr()))
            .map_err(|e| format!("Cannot lock monitor {}: {e}", target[2]))?;
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        let lock = OwnedHandle::from_raw_handle(handle.0);
        Ok((!exists).then_some(lock))
    }
}

fn detach(instance: &str, target: Target) -> Result<(), String> {
    for _ in 0..3 {
        if topology::detach_pool(target, instance).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    topology::detach_pool(target, instance)
}

pub fn watch() -> Result<(), String> {
    run_watcher().inspect_err(|error| eprintln!("{error}"))
}

fn run_watcher() -> Result<(), String> {
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    let mut token = [0u8; 4];
    input
        .read_exact(&mut token)
        .map_err(|e| format!("Watcher could not read the reservation request: {e}"))?;
    let serial = u32::from_le_bytes(token);
    if serial == 0 {
        return Err("Invalid monitor reservation token.".into());
    }
    let pool = Pool::open(false)?;
    let inventory = topology::pool_targets(&pool.instance, pool.count)?;
    if inventory.inactive.is_empty() {
        let reason = if inventory.active == pool.count {
            "All configured virtual monitors are active. If idle, use Settings → Diagnostics → Prepare displays."
        } else {
            "Windows reports no usable inactive monitor on the dedicated adapter."
        };
        return Err(format!("{reason} {}", inventory.summary));
    }
    let mut busy = Vec::new();
    let mut changed = Vec::new();
    let mut reservation = None;
    for target in pool_protocol::preferred(inventory.inactive, serial) {
        let Some(handle) = reserve(target)? else {
            busy.push(target[2]);
            continue;
        };
        if topology::pool_targets(&pool.instance, pool.count)?
            .inactive
            .contains(&target)
        {
            reservation = Some((target, handle));
            break;
        }
        changed.push(target[2]);
    }
    let (target, _reservation) = reservation.ok_or_else(|| {
        format!(
            "Monitor reservation conflict. Locked IDs {busy:?}, changed IDs {changed:?}. {}",
            inventory.summary
        )
    })?;
    for word in target {
        output
            .write_all(&word.to_le_bytes())
            .map_err(|e| format!("Watcher could not send monitor ID: {e}"))?;
    }
    output
        .flush()
        .map_err(|e| format!("Watcher could not flush monitor ID: {e}"))?;
    if !pool_protocol::cleanup_required(&mut input) {
        return Ok(());
    }
    detach(&pool.instance, target)
}

pub(super) struct Guard {
    child: Child,
    instance: String,
    target: Option<Target>,
}

impl Guard {
    pub(super) fn attach(
        serial: u32,
        width: u32,
        height: u32,
        hz: u32,
    ) -> Result<(Self, isize), String> {
        let pool = Pool::open(false)?;
        crate::extend_log(format!(
            "Monitor allocation: {} configured slots, requesting {width}x{height} {hz} Hz",
            pool.count
        ));
        let inventory = topology::pool_targets(&pool.instance, pool.count)?;
        crate::extend_log(format!(
            "Monitor inventory: {}, inactive={:?}",
            inventory.summary, inventory.inactive
        ));
        let child = Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
            .arg("--vdd-watch")
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Cannot start monitor watcher: {e}"))?;
        let mut guard = Self {
            child,
            instance: pool.instance,
            target: None,
        };
        let pipe = guard
            .child
            .stdin
            .as_mut()
            .ok_or("Missing watcher input pipe.")?;
        pipe.write_all(&serial.to_le_bytes())
            .map_err(|e| format!("Cannot request a monitor from the watcher: {e}"))?;
        let mut reply = guard
            .child
            .stdout
            .take()
            .ok_or("Missing watcher reply pipe.")?;
        let target = match pool_protocol::read_target(&mut reply) {
            Ok(target) => target,
            Err(error) => {
                drop(guard.child.stdin.take());
                let reason = watcher_error(&mut guard.child);
                crate::extend_log(format!("Watcher reply: {error}. {reason}"));
                return Err(if reason.is_empty() { error } else { reason });
            }
        };
        pipe.write_all(&[pool_protocol::ARM])
            .map_err(|e| format!("Cannot arm monitor cleanup: {e}"))?;
        crate::extend_log(format!("Monitor allocation: reserved target {target:?}"));
        if let Err(error) =
            topology::attach_pool(serial, width, height, hz, target, &guard.instance)
        {
            let _ = pipe.write_all(&[pool_protocol::CANCEL]);
            return Err(format!("Display topology update failed: {error}"));
        }
        // Once Windows accepts the layout, even a failed monitor lookup must
        // leave the watcher armed for cleanup.
        guard.target = Some(target);
        let monitor = topology::await_pool(serial, (width, height, hz), target, &guard.instance)?;
        Ok((guard, monitor))
    }

    pub(super) fn check(&self) -> Result<(), String> {
        // SAFETY: child owns a valid process handle for this entire call.
        if unsafe { WaitForSingleObject(HANDLE(self.child.as_raw_handle()), 0) } != WAIT_TIMEOUT {
            return Err("The virtual display watcher exited.".into());
        }
        Ok(())
    }
}

fn watcher_error(child: &mut Child) -> String {
    let mut reason = String::new();
    if let Some(pipe) = child.stderr.take() {
        let _ = pipe.take(2048).read_to_string(&mut reason);
    }
    reason.trim().to_owned()
}

impl Drop for Guard {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let status = self.child.wait();
        let Some(target) = self.target else { return };
        if status.is_ok_and(|status| status.success()) {
            crate::extend_log(format!("Monitor cleanup: released {target:?}"));
        } else {
            let reason = watcher_error(&mut self.child);
            crate::extend_log(format!(
                "Monitor cleanup: watcher failed for {target:?}: {reason}"
            ));
            if let Ok(Some(_reservation)) = reserve(target) {
                let retry = detach(&self.instance, target);
                crate::extend_log(format!("Monitor cleanup: retry for {target:?}: {retry:?}"));
            }
        }
    }
}
