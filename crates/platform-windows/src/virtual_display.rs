//! The native backend owns an IddCx monitor with a device handle. The
//! signed VirtualDrivers backend leases an inactive Windows display path.
mod pool;
use crate::topology;
pub use pool::{prepare, watch};
use std::{
    os::windows::io::{FromRawHandle, OwnedHandle},
    path::PathBuf,
};
use windows::{
    Win32::{
        Devices::DeviceAndDriverInstallation::*,
        Foundation::GENERIC_WRITE,
        Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
            SECURITY_IMPERSONATION, SECURITY_SQOS_PRESENT,
        },
        System::IO::DeviceIoControl,
    },
    core::{GUID, PCWSTR},
};

const INTERFACE: GUID = GUID::from_u128(0xe843d633_74da_41d6_8636_262e76caac21);
const CREATE_MONITOR: u32 = (0x22 << 16) | (2 << 14) | (0x801 << 2);

fn interface() -> Option<Vec<u16>> {
    let mut count = 0;
    let flags = CM_GET_DEVICE_INTERFACE_LIST_PRESENT;
    // SAFETY: Configuration Manager measures in UTF-16 code units. A PnP
    // change during enumeration fails closed until the next attempt.
    unsafe {
        if CM_Get_Device_Interface_List_SizeW(&mut count, &INTERFACE, PCWSTR::null(), flags)
            != CR_SUCCESS
            || !(3..=65536).contains(&count)
        {
            return None;
        }
        let mut paths = vec![0; count as usize];
        if CM_Get_Device_Interface_ListW(&INTERFACE, PCWSTR::null(), &mut paths, flags)
            != CR_SUCCESS
        {
            return None;
        }
        let n = paths.iter().position(|&c| c == 0)?;
        (n > 0 && paths.get(n + 1) == Some(&0)).then_some(paths)
    }
}

pub fn available() -> bool {
    native_available() || pool::installed()
}

fn native_available() -> bool {
    let Some(root) = std::env::var_os("ProgramFiles") else {
        return false;
    };
    let expected = PathBuf::from(root)
        .join("Local Display")
        .join("Local Display.exe");
    std::env::current_exe()
        .is_ok_and(|exe| exe.as_os_str().eq_ignore_ascii_case(expected.as_os_str()))
        && interface().is_some()
}

pub fn installation_hint() -> &'static str {
    "Run Install.cmd from the Windows development kit to set up the signed virtual display driver, then reopen Local Display. Mirror works without it."
}

pub(crate) struct Lease {
    serial: u32,
    pub(crate) monitor: isize,
    backend: Backend,
}

enum Backend {
    Native { _device: OwnedHandle },
    Pool(pool::Guard),
}

impl Lease {
    pub(crate) fn create(serial: u32, width: u32, height: u32, hz: u32) -> Result<Self, String> {
        if !native_available() {
            let (guard, monitor) = pool::Guard::attach(serial, width, height, hz)?;
            return Ok(Self {
                serial,
                monitor,
                backend: Backend::Pool(guard),
            });
        }
        let path = interface().ok_or_else(|| installation_hint().to_owned())?;
        let request = [1u32, serial, width, height, hz];
        let mut target = [0u32; 3];
        let mut bytes = 0;
        // SAFETY: path is terminated and the synchronous call borrows fixed
        // buffers for its entire duration. No inheritable security attributes.
        let device = unsafe {
            let handle = CreateFileW(
                PCWSTR(path.as_ptr()),
                GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL | SECURITY_SQOS_PRESENT | SECURITY_IMPERSONATION,
                None,
            )
            .map_err(|e| format!("Cannot open the Local Display driver: {e}"))?;
            let device = OwnedHandle::from_raw_handle(handle.0);
            DeviceIoControl(
                handle,
                CREATE_MONITOR,
                Some(request.as_ptr().cast()),
                size_of_val(&request) as u32,
                Some(target.as_mut_ptr().cast()),
                size_of_val(&target) as u32,
                Some(&mut bytes),
                None,
            )
            .map_err(|e| format!("The driver rejected the display request: {e}"))?;
            device
        };
        if bytes as usize != size_of_val(&target) {
            return Err("Incompatible display driver.".into());
        }
        let mut lease = Self {
            serial,
            monitor: 0,
            backend: Backend::Native { _device: device },
        };
        lease.monitor = topology::activate(serial, width, height, hz, target)?;
        lease.verify()?;
        Ok(lease)
    }
    pub(crate) fn verify(&self) -> Result<(), String> {
        if let Backend::Pool(guard) = &self.backend {
            guard.check()?;
        }
        topology::verify(self.serial, self.monitor)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        topology::release(self.serial);
        // Drop the device or signal the watcher only after input is revoked.
    }
}
