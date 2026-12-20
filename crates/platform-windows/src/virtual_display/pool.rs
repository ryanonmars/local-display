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
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_TIMEOUT},
        System::Threading::{CREATE_NO_WINDOW, CreateMutexW, WaitForSingleObject},
    },
    core::PCWSTR,
};

const MISSING: &str = "Run Install.cmd to set up the dedicated virtual display adapter.";
const FULL: &str =
    "No inactive virtual displays are available. Disconnect a display or check the driver setup.";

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
            .map_err(|_| {
                "Close running displays and check the virtual display installation.".to_owned()
            })?;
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
    Pool::open(false).is_ok_and(|pool| topology::pool_targets(&pool.instance).is_ok())
}

pub fn prepare() -> Result<(), String> {
    let pool = Pool::open(true)?;
    topology::prepare_pool(&pool.instance, pool.count)
}

fn reserve(target: Target) -> Option<OwnedHandle> {
    let [low, high, id] = target;
    let name: Vec<_> = format!("Local\\LocalDisplay.VDD.{high:08x}{low:08x}.{id}\0")
        .encode_utf16()
        .collect();
    // SAFETY: a terminated name. Object existence, not mutex ownership, is
    // the reservation. Closing the last handle also works on process death.
    unsafe {
        let handle = CreateMutexW(None, false, PCWSTR(name.as_ptr())).ok()?;
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        let lock = OwnedHandle::from_raw_handle(handle.0);
        (!exists).then_some(lock)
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
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    let mut token = [0u8; 4];
    input.read_exact(&mut token).map_err(|_| FULL)?;
    let serial = u32::from_le_bytes(token);
    if serial == 0 {
        return Err(FULL.into());
    }
    let pool = Pool::open(false)?;
    let targets = topology::pool_targets(&pool.instance)?;
    let (target, _reservation) = pool_protocol::preferred(targets, serial)
        .into_iter()
        .find_map(|target| {
            let handle = reserve(target)?;
            topology::pool_targets(&pool.instance)
                .ok()?
                .contains(&target)
                .then_some((target, handle))
        })
        .ok_or(FULL)?;
    for word in target {
        output.write_all(&word.to_le_bytes()).map_err(|_| FULL)?;
    }
    output.flush().map_err(|_| FULL)?;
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
        let child = Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
            .arg("--vdd-watch")
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        let mut guard = Self {
            child,
            instance: pool.instance,
            target: None,
        };
        let pipe = guard.child.stdin.as_mut().ok_or(FULL)?;
        pipe.write_all(&serial.to_le_bytes()).map_err(|_| FULL)?;
        let mut reply = guard.child.stdout.take().ok_or(FULL)?;
        let mut target = [0; 3];
        for word in &mut target {
            let mut bytes = [0; 4];
            reply.read_exact(&mut bytes).map_err(|_| FULL)?;
            *word = u32::from_le_bytes(bytes);
        }
        pipe.write_all(&[pool_protocol::ARM]).map_err(|_| FULL)?;
        match topology::attach_pool(serial, width, height, hz, target, &guard.instance) {
            Ok(monitor) => {
                guard.target = Some(target);
                Ok((guard, monitor))
            }
            Err(error) => {
                let _ = pipe.write_all(&[pool_protocol::CANCEL]);
                Err(error)
            }
        }
    }

    pub(super) fn check(&self) -> Result<(), String> {
        // SAFETY: child owns a valid process handle for this entire call.
        if unsafe { WaitForSingleObject(HANDLE(self.child.as_raw_handle()), 0) } != WAIT_TIMEOUT {
            return Err("The virtual display watcher exited.".into());
        }
        Ok(())
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        if !self.child.wait().is_ok_and(|status| status.success())
            && let Some(target) = self.target
            && let Some(_reservation) = reserve(target)
        {
            let _ = detach(&self.instance, target);
        }
    }
}
