use std::{error::Error, ptr};
use windows::{
    Foundation::Metadata::ApiInformation,
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Foundation::{APPMODEL_ERROR_NO_PACKAGE, ERROR_INSUFFICIENT_BUFFER, HMODULE, POINT},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL},
            Direct3D11::{
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_FORMAT_SUPPORT_RENDER_TARGET,
                D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
            },
            Dxgi::{Common::DXGI_FORMAT_B8G8R8A8_UNORM, IDXGIAdapter, IDXGIDevice},
            Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint},
        },
        Media::MediaFoundation::{
            IMFActivate, MF_VERSION, MFMediaType_Video, MFSTARTUP_FULL, MFShutdown, MFStartup,
            MFT_CATEGORY_VIDEO_DECODER, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE,
            MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoFormat_H264,
        },
        Storage::Packaging::Appx::GetCurrentPackageFullName,
        System::{
            Com::CoTaskMemFree,
            WinRT::{
                Direct3D11::CreateDirect3D11DeviceFromDXGIDevice,
                Graphics::Capture::IGraphicsCaptureItemInterop, RO_INIT_MULTITHREADED,
                RoInitialize, RoUninitialize,
            },
        },
    },
    core::{GUID, HSTRING, Interface, factory},
};

pub fn run() -> Result<(), Box<dyn Error>> {
    let _apartment = Apartment::initialize()?;
    let context = inspect_capture_context();
    let capture = inspect_desktop();
    let codecs = inspect_h264();
    if let Err(ref error) = context {
        eprintln!("Windows capture context probe: {error}");
    }
    if let Err(ref error) = capture {
        eprintln!("Desktop graphics probe: {error}");
    }
    if let Err(ref error) = codecs {
        eprintln!("Media Foundation probe: {error}");
    }
    context.and(capture).and(codecs)
}

fn inspect_capture_context() -> Result<(), Box<dyn Error>> {
    let mut length = 0;
    // SAFETY: The length is writable and a null name buffer requests its required size.
    let status = unsafe { GetCurrentPackageFullName(&mut length, None) };
    let packaged = match status {
        ERROR_INSUFFICIENT_BUFFER => true,
        APPMODEL_ERROR_NO_PACKAGE => false,
        error => return Err(std::io::Error::from_raw_os_error(error.0 as i32).into()),
    };
    let access_api = ApiInformation::IsMethodPresent(
        &HSTRING::from("Windows.Graphics.Capture.GraphicsCaptureAccess"),
        &HSTRING::from("RequestAccessAsync"),
    )?;
    let display_api = ApiInformation::IsMethodPresent(
        &HSTRING::from("Windows.Graphics.Capture.GraphicsCaptureItem"),
        &HSTRING::from("TryCreateFromDisplayId"),
    )?;
    println!("Windows package identity: {packaged}");
    println!("WGC API availability: consent request {access_api}, display ID {display_api}");
    Ok(())
}

fn inspect_desktop() -> Result<(), Box<dyn Error>> {
    let (device, feature_level) = d3d11_device()?;
    let dxgi: IDXGIDevice = device.cast()?;
    // SAFETY: dxgi is a valid local Direct3D-backed IDXGIDevice.
    let adapter: IDXGIAdapter = unsafe { dxgi.GetAdapter()? };
    // SAFETY: adapter is the live adapter returned by GetAdapter.
    let description = unsafe { adapter.GetDesc()? }.Description;
    let name_end = description
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(description.len());
    let name = String::from_utf16_lossy(&description[..name_end]);
    // SAFETY: The feature query uses a valid DXGI format and live device.
    let bgra = unsafe { device.CheckFormatSupport(DXGI_FORMAT_B8G8R8A8_UNORM)? };
    let bgra_render_target = bgra & D3D11_FORMAT_SUPPORT_RENDER_TARGET.0 as u32 != 0;
    println!(
        "D3D11 hardware adapter: {name}; feature level {:#x}",
        feature_level.0
    );
    println!("D3D11 BGRA8 render-target support: {bgra_render_target}");

    if !GraphicsCaptureSession::IsSupported()? {
        return Err("Windows Graphics Capture is unavailable in this desktop session".into());
    }
    // SAFETY: MonitorFromPoint is a read-only query for the active primary display.
    let monitor = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
    if monitor.is_invalid() {
        return Err("no active primary monitor was found".into());
    }
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    // SAFETY: The handle is for the active monitor identified above.
    let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(monitor)? };
    let size = item.Size()?;
    if size.Width <= 0 || size.Height <= 0 {
        return Err("Windows Graphics Capture returned an empty monitor size".into());
    }

    // SAFETY: dxgi is the BGRA-capable device created on this thread.
    let device: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        2,
        size,
    )?;
    pool.Close()?;
    println!(
        "WGC monitor item: {}x{}; two-buffer D3D11 pool created and closed",
        size.Width, size.Height
    );
    Ok(())
}

fn d3d11_device() -> Result<(ID3D11Device, D3D_FEATURE_LEVEL), Box<dyn Error>> {
    let mut device = None;
    let mut level = D3D_FEATURE_LEVEL::default();
    // SAFETY: The writable outputs remain live through the synchronous call.
    // No adapter plus HARDWARE asks D3D11 for the default hardware adapter.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            Some(&mut level),
            None,
        )?;
    }
    Ok((device.ok_or("D3D11 returned no device")?, level))
}

fn inspect_h264() -> Result<(), Box<dyn Error>> {
    let _media_foundation = MediaFoundation::initialize()?;
    let h264 = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let encode = hardware_transforms(MFT_CATEGORY_VIDEO_ENCODER, None, Some(&h264))?;
    let decode = hardware_transforms(MFT_CATEGORY_VIDEO_DECODER, Some(&h264), None)?;
    println!(
        "Media Foundation hardware H.264 registrations: {encode} encoder(s), {decode} decoder(s)"
    );
    Ok(())
}

fn hardware_transforms(
    category: GUID,
    input: Option<&MFT_REGISTER_TYPE_INFO>,
    output: Option<&MFT_REGISTER_TYPE_INFO>,
) -> windows::core::Result<u32> {
    let mut items: *mut Option<IMFActivate> = ptr::null_mut();
    let mut count = 0;
    // SAFETY: Type filter references remain valid and output pointers are
    // writable. On success COM owns the allocation contract for the array.
    unsafe {
        MFTEnumEx(
            category,
            MFT_ENUM_FLAG_HARDWARE,
            input.map(ptr::from_ref),
            output.map(ptr::from_ref),
            &mut items,
            &mut count,
        )?;
        if !items.is_null() {
            // Each activation contains one COM reference owned by the caller.
            ptr::drop_in_place(ptr::slice_from_raw_parts_mut(items, count as usize));
            CoTaskMemFree(Some(items.cast()));
        }
    }
    Ok(count)
}

struct Apartment;

impl Apartment {
    fn initialize() -> windows::core::Result<Self> {
        // SAFETY: Initialize the current thread's COM/WinRT state.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: Match a successful initialization on this thread.
        unsafe { RoUninitialize() }
    }
}

struct MediaFoundation;

impl MediaFoundation {
    fn initialize() -> windows::core::Result<Self> {
        // SAFETY: Startup is called on the initialized main thread.
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };
        Ok(Self)
    }
}

impl Drop for MediaFoundation {
    fn drop(&mut self) {
        // SAFETY: Match a successful startup on the same thread.
        let _ = unsafe { MFShutdown() };
    }
}
