//! Completing an origin transaction inside the virtual-display owner retained
//! the monitor until process exit, even after restoring its prior origin.
//! Keep the owner and capture in place. Isolate only the Quartz transaction.
use super::{Display, MoveError, placement::connected, snapshot};
use std::{
    io::{Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const HELPER: &str = "--local-display-position-helper";
const LIMIT: Duration = Duration::from_secs(2);

unsafe extern "C" {
    fn ld_move_parent() -> bool;
    fn ld_move_extension(display: u32, serial: u32, x: i32, y: i32) -> i32;
}

// Match the whole desktop immediately before committing. Pixel mode and
// refresh metadata may be unavailable in just one process due to Quartz
// caching. Compare the actual logical boundaries that govern this operation.
fn geometry(displays: &[Display]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(displays.len() * 41);
    for d in displays {
        bytes.extend(d.id.to_le_bytes());
        bytes.extend(d.stable_id.unwrap_or_default().to_le_bytes());
        bytes.extend(d.mirrors.unwrap_or_default().to_le_bytes());
        bytes.push(u8::from(d.main));
        for v in [d.x, d.y, d.width, d.height] {
            bytes.extend(v.to_le_bytes());
        }
    }
    bytes
}

pub(super) fn request(
    id: u32,
    serial: u32,
    x: i32,
    y: i32,
    expected: &[Display],
) -> Result<(), MoveError> {
    let (mut parent, channel) = UnixStream::pair().map_err(|_| MoveError::Helper)?;
    parent
        .set_write_timeout(Some(LIMIT))
        .map_err(|_| MoveError::Helper)?;
    let mut child = Command::new(std::env::current_exe().map_err(|_| MoveError::Helper)?)
        .arg(HELPER)
        .stdin(Stdio::from(OwnedFd::from(channel)))
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| MoveError::Helper)?;
    let result = (|| {
        let mut packet = Vec::new();
        for field in [id, serial, x as u32, y as u32] {
            packet.extend(field.to_le_bytes());
        }
        packet.extend(geometry(expected));
        parent.write_all(&packet).ok()?;
        parent.shutdown(std::net::Shutdown::Write).ok()?;
        let start = Instant::now();
        while child.try_wait().ok()?.is_none() {
            if start.elapsed() > LIMIT {
                return None;
            }
            thread::sleep(Duration::from_millis(5));
        }
        let mut reply = [0u8; 4];
        child.stdout.take()?.read_exact(&mut reply).ok()?;
        Some(i32::from_le_bytes(reply))
    })();
    match result {
        Some(0) => Ok(()),
        Some(-1) => Err(MoveError::Changed),
        Some(code) => Err(MoveError::Rejected(code)),
        None => {
            let _ = child.kill();
            let _ = child.wait();
            Err(MoveError::Helper)
        }
    }
}

/// Called before application startup. The private socket is inherited only by
/// a launched child of the same executable. Never accept geometry via argv.
pub fn run_move_helper() -> Option<i32> {
    if !std::env::args_os().skip(1).eq([HELPER]) {
        return None;
    }
    // SAFETY: No pointers cross this call; verifies the originating process.
    if !unsafe { ld_move_parent() } {
        return Some(1);
    }
    let reply = move_requested().unwrap_or(-1);
    let mut output = std::io::stdout().lock();
    Some(i32::from(
        output
            .write_all(&reply.to_le_bytes())
            .and_then(|_| output.flush())
            .is_err(),
    ))
}

fn move_requested() -> Option<i32> {
    let mut input = std::io::stdin().lock();
    let mut field = || {
        let mut bytes = [0u8; 4];
        input.read_exact(&mut bytes).ok()?;
        Some(u32::from_le_bytes(bytes))
    };
    let (id, serial, x, y) = (field()?, field()?, field()? as i32, field()? as i32);
    let mut displays = snapshot()?;
    let live = geometry(&displays);
    let mut expected = Vec::new();
    input
        .take(live.len() as u64 + 1)
        .read_to_end(&mut expected)
        .ok()?;
    if live != expected || displays.iter().any(|display| display.mirrors.is_some()) {
        return None;
    }
    let moving = displays.iter_mut().find(|d| d.id == id && !d.main)?;
    (moving.x, moving.y) = (x as f32, y as f32);
    if !connected(&displays) {
        return None;
    }
    // SAFETY: Only scalar values cross this boundary. Native code also checks
    // current parent, active status, monitor type and the exact lease serial.
    Some(unsafe { ld_move_extension(id, serial, x, y) })
}
