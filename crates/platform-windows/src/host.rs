//! One Windows Graphics Capture session per outgoing display. Keep its WinRT
//! apartment and all graphics objects on the owning capture worker.
mod encoder;
mod processor;

use crate::virtual_display::Lease;
use encoder::Encoder;
use processor::Processor;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use windows::{
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Foundation::{E_FAIL, HMODULE, POINT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::*,
            Dxgi::IDXGIDevice,
            Gdi::{HMONITOR, MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint},
        },
        Media::MediaFoundation::*,
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
            RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize,
        },
    },
    core::{Error, Interface, Result as WinResult, factory},
};

pub struct Frame {
    pub avcc: Vec<u8>,
    pub keyframe: bool,
}

struct Runtime(std::marker::PhantomData<std::rc::Rc<()>>);
impl Runtime {
    fn start() -> WinResult<Self> {
        // SAFETY: Both initializations are balanced on this same worker.
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
            if let Err(error) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                RoUninitialize();
                return Err(error);
            }
        }
        Ok(Self(std::marker::PhantomData))
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // SAFETY: This guard is the last field dropped by Capture.
        unsafe {
            let _ = MFShutdown();
            RoUninitialize();
        }
    }
}

fn primary_monitor() -> WinResult<GraphicsCaptureItem> {
    if !GraphicsCaptureSession::IsSupported()? {
        return Err(Error::new(E_FAIL, "Windows Graphics Capture unavailable"));
    }
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    // SAFETY: Obtain the current primary monitor before creating an item.
    unsafe {
        let monitor = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
        interop.CreateForMonitor(monitor)
    }
}

fn graphics_device() -> WinResult<ID3D11Device> {
    let mut device = None;
    // SAFETY: Default hardware adapter with initialized COM outputs. WGC and
    // the encoder share this device, so serialize immediate-context access.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
        let device = device.ok_or(E_FAIL)?;
        let multi: ID3D11Multithread = device.GetImmediateContext()?.cast()?;
        let _ = multi.SetMultithreadProtected(true);
        Ok(device)
    }
}

/// Check the default adapter without opening a capture session.
pub fn available() -> bool {
    std::thread::Builder::new()
        .name("windows-host-probe".into())
        .spawn(|| -> WinResult<()> {
            let _runtime = Runtime::start()?;
            let item = primary_monitor()?;
            let device = graphics_device()?;
            Processor::new(&device, item.Size()?, 1920, 1080, 60)?;
            Encoder::new(&device, 1920, 1080, 60)?;
            Ok(())
        })
        .is_ok_and(|worker| matches!(worker.join(), Ok(Ok(()))))
}

pub struct Capture {
    session: GraphicsCaptureSession,
    item: GraphicsCaptureItem,
    closed: Arc<AtomicBool>,
    closed_token: i64,
    startup_deadline: Option<Instant>,
    pool: Direct3D11CaptureFramePool,
    processor: Processor,
    encoder: Encoder,
    interval: Duration,
    next: Instant,
    force: bool,
    latest: Option<ID3D11Texture2D>,
    _runtime: Runtime,
    monitor: Option<Lease>,
    verify_at: Instant,
}

impl Capture {
    pub fn start(width: u32, height: u32, fps: u32) -> Result<Self, String> {
        Self::open(width, height, fps, None)
            .map_err(|e| format!("Unable to start Windows hardware mirroring: {e}"))
    }

    pub fn extend(serial: u32, width: u32, height: u32, fps: u32) -> Result<(Self, isize), String> {
        let lease = Lease::create(serial, width, height, fps)?;
        let handle = lease.monitor;
        Self::open(width, height, fps, Some(lease))
            .map(|source| (source, handle))
            .map_err(|e| format!("Cannot capture the extended Windows monitor: {e}"))
    }

    fn open(width: u32, height: u32, fps: u32, monitor: Option<Lease>) -> WinResult<Self> {
        if !(1..=120).contains(&fps)
            || !(2..=4096).contains(&width)
            || !(2..=4096).contains(&height)
            || !width.is_multiple_of(2)
            || !height.is_multiple_of(2)
        {
            return Err(Error::new(E_FAIL, "Unsupported video mode"));
        }
        let runtime = Runtime::start()?;
        let item = if let Some(lease) = &monitor {
            let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            // SAFETY: Keep the lease through capture teardown. Never fall back
            // to the primary monitor if the virtual target disappears.
            unsafe { interop.CreateForMonitor(HMONITOR(lease.monitor as _))? }
        } else {
            primary_monitor()?
        };
        let size = item.Size()?;
        if let Some(lease) = &monitor
            && (size.Width != width as i32
                || size.Height != height as i32
                || lease.verify().is_err())
        {
            return Err(Error::new(
                E_FAIL,
                "Windows changed the extended monitor configuration",
            ));
        }
        let device = graphics_device()?;
        let processor = Processor::new(&device, size, width, height, fps)?;
        let encoder = Encoder::new(&device, width, height, fps)?;
        let dxgi: IDXGIDevice = device.cast()?;
        // SAFETY: The DXGI interface and graphics device stay alive through capture.
        let winrt: IDirect3DDevice =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size,
        )?;
        let session = pool.CreateCaptureSession(&item)?;
        let closed = Arc::new(AtomicBool::new(false));
        let signal = closed.clone();
        let closed_token = item.Closed(&TypedEventHandler::new(move |_, _| {
            signal.store(true, Ordering::Release);
            Ok(())
        }))?;
        // WGC includes the cursor by default. Keep Windows' capture border.
        session.StartCapture()?;
        Ok(Self {
            session,
            item,
            closed,
            closed_token,
            startup_deadline: Some(Instant::now() + Duration::from_secs(8)),
            pool,
            processor,
            encoder,
            interval: Duration::from_secs_f64(1.0 / f64::from(fps)),
            next: Instant::now(),
            force: false,
            latest: None,
            _runtime: runtime,
            monitor,
            verify_at: Instant::now(),
        })
    }

    pub fn next_frame(&mut self, request_keyframe: bool) -> Result<Option<Frame>, String> {
        if let Some(lease) = &self.monitor
            && Instant::now() >= self.verify_at
        {
            lease.verify()?;
            self.verify_at = Instant::now() + Duration::from_millis(250);
        }
        self.force |= request_keyframe;
        self.poll()
            .map_err(|e| format!("Windows capture or encode failed: {e}"))
    }

    fn poll(&mut self) -> WinResult<Option<Frame>> {
        if self.closed.load(Ordering::Acquire) {
            return Err(Error::new(E_FAIL, "The captured monitor closed"));
        }
        if let Some(frame) = self.encoder.poll()? {
            self.startup_deadline = None;
            return Ok(Some(frame));
        }
        let now = Instant::now();
        if self
            .startup_deadline
            .is_some_and(|deadline| now >= deadline)
        {
            return Err(Error::new(
                E_FAIL,
                "No initial frame from Windows hardware encoder",
            ));
        }
        if now >= self.next && self.encoder.ready() {
            let mut newest = None;
            for _ in 0..2 {
                match self.pool.TryGetNextFrame() {
                    Ok(frame) => newest = Some(frame),
                    Err(error) if error.code() == Error::empty().code() => break,
                    Err(error) => return Err(error),
                }
            }
            let fresh = newest.is_some();
            if let Some(frame) = newest {
                if frame.ContentSize()? != self.processor.source {
                    return Err(Error::new(
                        E_FAIL,
                        "Monitor size changed. Reconnect the display.",
                    ));
                }
                let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
                // SAFETY: This frame remains alive through the GPU blit.
                let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
                self.latest = Some(self.processor.convert(&texture)?);
                frame.Close()?;
            }
            // WGC can stop delivering frames on a static desktop. Keep one
            // immutable surface for encoder preroll and lost keyframe recovery.
            if let Some(output) = &self.latest
                && (fresh || self.force || self.startup_deadline.is_some())
            {
                self.encoder.submit(output, self.force)?;
                self.force = false;
                self.next = if now >= self.next + self.interval {
                    now + self.interval
                } else {
                    self.next + self.interval
                };
            }
        }
        std::thread::sleep(Duration::from_millis(1));
        Ok(None)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.item.RemoveClosed(self.closed_token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
