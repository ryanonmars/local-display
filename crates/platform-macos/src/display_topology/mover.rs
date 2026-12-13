//! Completing an origin transaction inside the virtual-display owner retained
//! the monitor until process exit, even after restoring its prior origin.
//! Keep the owner and capture in place. Isolate only the Quartz transaction.
use super::{Display, MoveError, placement::connected, snapshot};
use std::{
    io::{Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{Command, Stdio},
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

const HELPER: &str = "--local-display-position-helper";
const MODE_HELPER: &str = "--local-display-mode-helper";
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
    let mut packet = Vec::new();
    for field in [id, serial, x as u32, y as u32] {
        packet.extend(field.to_le_bytes());
    }
    packet.extend(geometry(expected));
    let [status] = exchange(HELPER, &packet)?;
    match status as i32 {
        0 => Ok(()),
        -1 => Err(MoveError::Changed),
        code => Err(MoveError::Rejected(code)),
    }
}

// Quartz may keep a process-local cache that predates the new display. Read
// the current mode from a fresh instance of this executable in that case.
// Only reuse that result until the display configuration changes.
pub(crate) fn current_mode(id: u32) -> Option<(u32, u32, u32)> {
    struct Cached {
        id: u32,
        generation: u64,
        mode: (u32, u32, u32),
    }
    static LAST: Mutex<Option<Cached>> = Mutex::new(None);
    let mut last = LAST.lock().ok()?;
    let generation = super::generation();
    if let Some(saved) = &*last
        && saved.id == id
        && Some(saved.generation) == generation
    {
        return Some(saved.mode);
    }
    let [w, h, hz] = exchange(MODE_HELPER, &id.to_le_bytes()).ok()?;
    let mode = (w, h, hz);
    *last = generation.map(|generation| Cached {
        id,
        generation,
        mode,
    });
    Some(mode)
}

fn exchange<const N: usize>(verb: &str, packet: &[u8]) -> Result<[u32; N], MoveError> {
    let (mut parent, channel) = UnixStream::pair().map_err(|_| MoveError::Helper)?;
    parent
        .set_write_timeout(Some(LIMIT))
        .map_err(|_| MoveError::Helper)?;
    let mut child = Command::new(std::env::current_exe().map_err(|_| MoveError::Helper)?)
        .arg(verb)
        .stdin(Stdio::from(OwnedFd::from(channel)))
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| MoveError::Helper)?;
    let result = (|| {
        parent.write_all(packet).ok()?;
        parent.shutdown(std::net::Shutdown::Write).ok()?;
        let start = Instant::now();
        while child.try_wait().ok()?.is_none() {
            if start.elapsed() > LIMIT {
                return None;
            }
            thread::sleep(Duration::from_millis(5));
        }
        let mut reply = [[0u8; 4]; N];
        let mut output = child.stdout.take()?;
        for field in &mut reply {
            output.read_exact(field).ok()?;
        }
        Some(reply.map(u32::from_le_bytes))
    })();
    match result {
        Some(reply) => Ok(reply),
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
    let inspect = std::env::args_os().skip(1).eq([MODE_HELPER]);
    if !inspect && !std::env::args_os().skip(1).eq([HELPER]) {
        return None;
    }
    // SAFETY: No pointers cross this call; verifies the originating process.
    if !unsafe { ld_move_parent() } {
        return Some(1);
    }
    if inspect {
        return Some(i32::from(read_mode().is_none()));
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

fn read_mode() -> Option<()> {
    let mut input = [0; 4];
    std::io::stdin().read_exact(&mut input).ok()?;
    let id = u32::from_le_bytes(input);
    let display = snapshot()?.into_iter().find(|d| d.id == id && !d.main)?;
    let mut output = std::io::stdout().lock();
    for field in [
        display.pixel_width,
        display.pixel_height,
        display.refresh_millihertz?,
    ] {
        output.write_all(&field.to_le_bytes()).ok()?;
    }
    output.flush().ok()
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
