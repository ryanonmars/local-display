// UMDF 2 / IddCx. One open file owns one monitor. Windows Graphics Capture
// runs in the paired user's desktop process, never in the driver host.
#define NOMINMAX
#include <windows.h>
#include <bugcodes.h>
#include <wudfwdm.h>
#include <wdf.h>
#include <iddcx.h>
#include <dxgi1_5.h>
#include <d3d11.h>
#include <wrl/client.h>
#include <winioctl.h>
#include "LocalDisplayAccess.h"

using Microsoft::WRL::ComPtr;
constexpr GUID InterfaceId = {0xe843d633, 0x74da, 0x41d6, {0x86,0x36,0x26,0x2e,0x76,0xca,0xac,0x21}};
constexpr ULONG Attach = CTL_CODE(FILE_DEVICE_UNKNOWN, 0x801, METHOD_BUFFERED, FILE_WRITE_ACCESS);
constexpr UINT ConnectorCount = 16;
struct Offer { UINT version, serial, width, height, hz; };
struct Target { LUID adapter; UINT id; };
static_assert(sizeof(Offer) == 20 && sizeof(Target) == 12);

struct Lease { bool closed; };
struct Adapter { volatile LONG ready; };
struct Port {
    Lease* owner;
    UINT serial;
    IDDCX_MONITOR monitor;
    BYTE edid[128];
};
struct Device {
    SRWLOCK lock;
    IDDCX_ADAPTER adapter;
    bool powered;
    Port ports[ConnectorCount];
};
struct Pump {
    IDDCX_SWAPCHAIN chain;
    LUID luid;
    HANDLE available, stop, thread;
};
struct Output { SRWLOCK lock; Pump pump; };

WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(Device, GetDevice);
WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(Adapter, GetAdapter);
WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(Lease, GetLease);
WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(Output, GetOutput);

struct Guard {
    SRWLOCK& lock;
    explicit Guard(SRWLOCK& value) : lock(value) { AcquireSRWLockExclusive(&lock); }
    ~Guard() { ReleaseSRWLockExclusive(&lock); }
    Guard(const Guard&) = delete;
    Guard& operator=(const Guard&) = delete;
};

// EDID 1.4 detailed timing fields have twelve bits for each active dimension.
// The protocol's desktop and tablet presets all fit without truncation.
static bool Valid(const Offer& m) {
    return m.version == 1 && m.serial && (m.hz == 30 || m.hz == 60) &&
        m.width >= 640 && m.width < 4096 && m.height >= 480 && m.height < 4096 &&
        !(m.width % 2) && !(m.height % 2) && m.width * m.height <= 4096 * 2160;
}

static void MakeEdid(const Offer& m, BYTE (&e)[128]) {
    ZeroMemory(e, sizeof(e));
    memset(e + 1, 0xff, 6);
    e[8] = 0x30; e[9] = 0x90; // LDP
    e[10] = 1;
    memcpy(e + 12, &m.serial, 4);
    e[16] = 1; e[17] = 36;
    e[18] = 1; e[19] = 4;
    e[20] = 0xa0; e[23] = 120; e[24] = 0x06;
    const BYTE srgb[] = {0xee,0x91,0xa3,0x54,0x4c,0x99,0x26,0x0f,0x50,0x54};
    memcpy(e + 25, srgb, sizeof(srgb));
    memset(e + 38, 1, 16);
    BYTE* d = e + 54;
    const UINT clock = ((m.width + 160) * (m.height + 45) * m.hz + 5000) / 10000;
    d[0] = BYTE(clock); d[1] = BYTE(clock >> 8);
    d[2] = BYTE(m.width); d[3] = 160; d[4] = BYTE((m.width >> 8) << 4);
    d[5] = BYTE(m.height); d[6] = 45; d[7] = BYTE((m.height >> 8) << 4);
    d[8] = 48; d[9] = 32; d[10] = 0x35; d[17] = 0x1a;
    e[75] = 0xfc;
    memcpy(e + 77, "LD 00000000\n ", 13);
    for (UINT i = 0; i < 8; ++i)
        e[80 + i] = "0123456789ABCDEF"[(m.serial >> (28 - i * 4)) & 15];
    e[93] = 0x10; e[111] = 0x10;
    UINT sum = 0;
    for (UINT i = 0; i < 127; ++i) sum += e[i];
    e[127] = BYTE(0u - sum);
}

static bool Timing(const IDDCX_MONITOR_DESCRIPTION& desc, bool target,
                   DISPLAYCONFIG_VIDEO_SIGNAL_INFO& signal) {
    if (desc.Type != IDDCX_MONITOR_DESCRIPTION_TYPE_EDID || !desc.pData || desc.DataSize != 128)
        return false;
    const BYTE* e = static_cast<const BYTE*>(desc.pData);
    const BYTE* d = e + 54;
    Offer m{1, 0, d[2] | (UINT(d[4] >> 4) << 8), d[5] | (UINT(d[7] >> 4) << 8), 30};
    memcpy(&m.serial, e + 12, 4);
    BYTE expected[128];
    if (!Valid(m)) return false;
    MakeEdid(m, expected);
    if (memcmp(e, expected, 128)) {
        m.hz = 60;
        MakeEdid(m, expected);
        if (memcmp(e, expected, 128)) return false;
    }
    signal = {};
    signal.activeSize = {m.width, m.height};
    signal.totalSize = {m.width + 160, m.height + 45};
    signal.AdditionalSignalInfo.videoStandard = 255;
    signal.AdditionalSignalInfo.vSyncFreqDivider = target ? 1 : 0;
    signal.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE;
    signal.vSyncFreq = {m.hz, 1};
    signal.hSyncFreq = {m.hz * signal.totalSize.cy, 1};
    signal.pixelRate = UINT64(signal.hSyncFreq.Numerator) * signal.totalSize.cx;
    return true;
}

static NTSTATUS Parse(const IDARG_IN_PARSEMONITORDESCRIPTION* in,
                      IDARG_OUT_PARSEMONITORDESCRIPTION* out) {
    IDDCX_MONITOR_MODE mode{};
    mode.Size = sizeof(mode);
    mode.Origin = IDDCX_MONITOR_MODE_ORIGIN_MONITORDESCRIPTOR;
    if (!Timing(in->MonitorDescription, false, mode.MonitorVideoSignalInfo))
        return STATUS_INVALID_PARAMETER;
    out->MonitorModeBufferOutputCount = 1;
    out->PreferredMonitorModeIdx = 0;
    if (in->MonitorModeBufferInputCount) in->pMonitorModes[0] = mode;
    return STATUS_SUCCESS;
}

static NTSTATUS QueryModes(IDDCX_MONITOR, const IDARG_IN_QUERYTARGETMODES* in,
                           IDARG_OUT_QUERYTARGETMODES* out) {
    IDDCX_TARGET_MODE mode{};
    mode.Size = sizeof(mode);
    if (!Timing(in->MonitorDescription, true, mode.TargetVideoSignalInfo.targetVideoSignalInfo))
        return STATUS_INVALID_PARAMETER;
    out->TargetModeBufferOutputCount = 1;
    if (in->TargetModeBufferInputCount) in->pTargetModes[0] = mode;
    return STATUS_SUCCESS;
}

static NTSTATUS Defaults(IDDCX_MONITOR, const IDARG_IN_GETDEFAULTDESCRIPTIONMODES*,
                         IDARG_OUT_GETDEFAULTDESCRIPTIONMODES* out) {
    // Every monitor is created with a full EDID.
    out->DefaultMonitorModeBufferOutputCount = 0;
    return STATUS_NOT_SUPPORTED;
}

static NTSTATUS Commit(IDDCX_ADAPTER, const IDARG_IN_COMMITMODES*) { return STATUS_SUCCESS; }

// Drain on the render adapter selected by Windows. Do not map the texture or
// expose any pixels through device control. WGC consumes the desktop in-app.
static void Drain(const Pump& p) {
    ComPtr<IDXGIFactory4> factory;
    ComPtr<IDXGIAdapter1> gpu;
    ComPtr<ID3D11Device> device;
    ComPtr<IDXGIDevice> dxgi;
    if (FAILED(CreateDXGIFactory2(0, IID_PPV_ARGS(&factory))) ||
        FAILED(factory->EnumAdapterByLuid(p.luid, IID_PPV_ARGS(&gpu))) ||
        FAILED(D3D11CreateDevice(gpu.Get(), D3D_DRIVER_TYPE_UNKNOWN, nullptr,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT, nullptr, 0, D3D11_SDK_VERSION,
            &device, nullptr, nullptr)) || FAILED(device.As(&dxgi))) return;
    IDARG_IN_SWAPCHAINSETDEVICE setup{};
    setup.pDevice = dxgi.Get();
    if (FAILED(IddCxSwapChainSetDevice(p.chain, &setup))) return;
    HANDLE events[] = {p.stop, p.available};
    while (WaitForSingleObject(p.stop, 0) == WAIT_TIMEOUT) {
        IDARG_OUT_RELEASEANDACQUIREBUFFER frame{};
        HRESULT result = IddCxSwapChainReleaseAndAcquireBuffer(p.chain, &frame);
        if (result == E_PENDING) {
            if (WaitForMultipleObjects(2, events, FALSE, INFINITE) != WAIT_OBJECT_0 + 1) break;
        } else {
            if (FAILED(result)) break;
            frame.MetaData.pSurface->Release();
            if (FAILED(IddCxSwapChainFinishedProcessingFrame(p.chain))) break;
        }
    }
}

static DWORD WINAPI RunPump(void* arg) {
    auto& p = *static_cast<Pump*>(arg);
    Drain(p);
    WdfObjectDelete(p.chain);
    return 0;
}

static void Stop(Pump& p) {
    if (p.thread) {
        SetEvent(p.stop);
        WaitForSingleObject(p.thread, INFINITE);
        CloseHandle(p.thread);
    }
    if (p.stop) CloseHandle(p.stop);
    p = {};
}

static NTSTATUS Assign(IDDCX_MONITOR monitor, const IDARG_IN_SETSWAPCHAIN* in) {
    auto& output = *GetOutput(monitor);
    Guard guard(output.lock);
    auto& p = output.pump;
    Stop(p);
    p.chain = in->hSwapChain;
    p.available = in->hNextSurfaceAvailable;
    p.luid = in->RenderAdapterLuid;
    p.stop = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    if (p.stop) p.thread = CreateThread(nullptr, 0, RunPump, &p, 0, nullptr);
    if (!p.thread) {
        WdfObjectDelete(p.chain);
        Stop(p);
    }
    return STATUS_SUCCESS;
}

static void CleanupOutput(WDFOBJECT monitor) {
    auto& output = *GetOutput(monitor);
    Guard guard(output.lock);
    Stop(output.pump);
}

static NTSTATUS Unassign(IDDCX_MONITOR monitor) {
    CleanupOutput(monitor);
    return STATUS_SUCCESS;
}

// This lock only serializes creation, cleanup and power transitions. Neither
// the asynchronous adapter callback nor any monitor callback acquires it.
static NTSTATUS Connect(Device& device, Lease& lease, const Offer& m, Target& target) {
    Guard guard(device.lock);
    if (lease.closed) return STATUS_FILE_CLOSED;
    if (!device.powered || !device.adapter ||
        InterlockedCompareExchange(&GetAdapter(device.adapter)->ready, 0, 0) != 1)
        return STATUS_DEVICE_NOT_READY;

    Port* freePort = nullptr;
    for (UINT i = 0; i < ConnectorCount; ++i) {
        auto& port = device.ports[(m.serial + i) % ConnectorCount];
        if (port.owner == &lease || port.serial == m.serial) return STATUS_DEVICE_BUSY;
        if (!freePort && !port.monitor) freePort = &port;
    }
    if (!freePort) return STATUS_INSUFFICIENT_RESOURCES;

    MakeEdid(m, freePort->edid);
    IDDCX_MONITOR_INFO info{};
    info.Size = sizeof(info);
    info.MonitorType = DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_WIRED;
    info.ConnectorIndex = UINT(freePort - device.ports);
    info.MonitorContainerId = {m.serial, 0xd825, 0x40a7, {0x9c,0x80,0x1a,0x01,0x3a,0x77,0x04,0x11}};
    auto& desc = info.MonitorDescription;
    desc.Size = sizeof(desc);
    desc.Type = IDDCX_MONITOR_DESCRIPTION_TYPE_EDID;
    desc.DataSize = sizeof(freePort->edid);
    desc.pData = freePort->edid;

    WDF_OBJECT_ATTRIBUTES attrs;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attrs, Output);
    attrs.EvtCleanupCallback = CleanupOutput;
    IDARG_IN_MONITORCREATE create{&attrs, &info};
    IDARG_OUT_MONITORCREATE created{};
    NTSTATUS status = IddCxMonitorCreate(device.adapter, &create, &created);
    if (!NT_SUCCESS(status)) return status;

    IDARG_OUT_MONITORARRIVAL arrival{};
    status = IddCxMonitorArrival(created.MonitorObject, &arrival);
    if (!NT_SUCCESS(status)) {
        WdfObjectDelete(created.MonitorObject);
        return status;
    }
    freePort->serial = m.serial;
    freePort->owner = &lease;
    freePort->monitor = created.MonitorObject;
    target = {arrival.OsAdapterLuid, arrival.OsTargetId};
    return STATUS_SUCCESS;
}

static NTSTATUS Handle(WDFDEVICE device, WDFREQUEST request, size_t outputSize,
                       size_t inputSize, ULONG code) {
    if (code != Attach) return STATUS_INVALID_DEVICE_REQUEST;
    if (inputSize != sizeof(Offer) || outputSize != sizeof(Target)) return STATUS_INVALID_PARAMETER;
    auto file = WdfRequestGetFileObject(request);
    if (!file || !Authorized(request)) return STATUS_ACCESS_DENIED;
    void* input = nullptr;
    void* output = nullptr;
    NTSTATUS status = WdfRequestRetrieveInputBuffer(request, sizeof(Offer), &input, nullptr);
    if (!NT_SUCCESS(status)) return status;
    Offer m{};
    memcpy(&m, input, sizeof(m));
    if (!Valid(m)) return STATUS_INVALID_PARAMETER;
    status = WdfRequestRetrieveOutputBuffer(request, sizeof(Target), &output, nullptr);
    if (!NT_SUCCESS(status)) return status;
    Target target{};
    status = Connect(*GetDevice(device), *GetLease(file), m, target);
    if (NT_SUCCESS(status)) memcpy(output, &target, sizeof(target));
    return status;
}

static void Control(WDFDEVICE device, WDFREQUEST request, size_t output,
                    size_t input, ULONG code) {
    NTSTATUS status = Handle(device, request, output, input, code);
    WdfRequestCompleteWithInformation(request, status, NT_SUCCESS(status) ? sizeof(Target) : 0);
}

// A successful departure destroys the monitor. Never delete it a second time.
// Quarantine a failing connector and force recovery if the OS cannot detach.
static NTSTATUS Depart(Port& port) {
    port.owner = nullptr;
    NTSTATUS status = IddCxMonitorDeparture(port.monitor);
    if (NT_SUCCESS(status)) port = {};
    return status;
}

static void Disconnect(WDFFILEOBJECT file) {
    auto handle = WdfFileObjectGetDevice(file);
    auto& device = *GetDevice(handle);
    auto* lease = GetLease(file);
    NTSTATUS status = STATUS_SUCCESS;
    {
        Guard guard(device.lock);
        lease->closed = true;
        for (auto& port : device.ports) {
            if (port.owner == lease) {
                status = Depart(port);
                break;
            }
        }
    }
    if (!NT_SUCCESS(status)) WdfDeviceSetFailed(handle, WdfDeviceFailedAttemptRestart);
}

static NTSTATUS Ready(IDDCX_ADAPTER adapter, const IDARG_IN_ADAPTER_INIT_FINISHED* in) {
    InterlockedExchange(&GetAdapter(adapter)->ready, NT_SUCCESS(in->AdapterInitStatus) ? 1 : -1);
    return STATUS_SUCCESS;
}

static NTSTATUS PowerOn(WDFDEVICE handle, WDF_POWER_DEVICE_STATE) {
    auto& device = *GetDevice(handle);
    Guard guard(device.lock);
    if (!device.adapter) {
        IDDCX_ENDPOINT_VERSION version{};
        version.Size = sizeof(version);
        version.MajorVer = 1;
        IDDCX_ADAPTER_CAPS caps{};
        caps.Size = sizeof(caps);
        caps.MaxMonitorsSupported = ConnectorCount;
        auto& diagnostics = caps.EndPointDiagnostics;
        diagnostics.Size = sizeof(diagnostics);
        diagnostics.GammaSupport = IDDCX_FEATURE_IMPLEMENTATION_NONE;
        diagnostics.TransmissionType = IDDCX_TRANSMISSION_TYPE_NETWORK_OTHER;
        diagnostics.pEndPointFriendlyName = L"Local Display";
        diagnostics.pEndPointManufacturerName = L"Local Display";
        diagnostics.pEndPointModelName = L"Virtual Display Adapter";
        diagnostics.pFirmwareVersion = diagnostics.pHardwareVersion = &version;
        WDF_OBJECT_ATTRIBUTES attrs;
        WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attrs, Adapter);
        IDARG_IN_ADAPTER_INIT init{};
        init.WdfDevice = handle;
        init.pCaps = &caps;
        init.ObjectAttributes = &attrs;
        IDARG_OUT_ADAPTER_INIT result{};
        NTSTATUS status = IddCxAdapterInitAsync(&init, &result);
        if (!NT_SUCCESS(status)) return status;
        device.adapter = result.AdapterObject;
    }
    device.powered = true;
    return STATUS_SUCCESS;
}

static NTSTATUS PowerOff(WDFDEVICE handle, WDF_POWER_DEVICE_STATE) {
    auto& device = *GetDevice(handle);
    Guard guard(device.lock);
    device.powered = false;
    NTSTATUS result = STATUS_SUCCESS;
    for (auto& port : device.ports) {
        if (!port.monitor) continue;
        if (port.owner) port.owner->closed = true;
        NTSTATUS status = Depart(port);
        if (!NT_SUCCESS(status)) result = status;
    }
    return result;
}

static NTSTATUS ReleaseHardware(WDFDEVICE handle, WDFCMRESLIST) {
    auto& device = *GetDevice(handle);
    Guard guard(device.lock);
    // IddCx owns the adapter until PnP stop, not just until a sleep transition.
    device.adapter = nullptr;
    device.powered = false;
    for (auto& port : device.ports) port = {};
    return STATUS_SUCCESS;
}

static NTSTATUS AddDevice(WDFDRIVER, PWDFDEVICE_INIT init) {
    WDF_PNPPOWER_EVENT_CALLBACKS power;
    WDF_PNPPOWER_EVENT_CALLBACKS_INIT(&power);
    power.EvtDeviceD0Entry = PowerOn;
    power.EvtDeviceD0Exit = PowerOff;
    power.EvtDeviceReleaseHardware = ReleaseHardware;
    WdfDeviceInitSetPnpPowerEventCallbacks(init, &power);

    WDF_FILEOBJECT_CONFIG files;
    WDF_FILEOBJECT_CONFIG_INIT(&files, nullptr, nullptr, Disconnect);
    WDF_OBJECT_ATTRIBUTES attrs;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attrs, Lease);
    attrs.SynchronizationScope = WdfSynchronizationScopeNone;
    attrs.ExecutionLevel = WdfExecutionLevelPassive;
    WdfDeviceInitSetFileObjectConfig(init, &files, &attrs);

    IDD_CX_CLIENT_CONFIG config;
    IDD_CX_CLIENT_CONFIG_INIT(&config);
    config.EvtIddCxDeviceIoControl = Control;
    config.EvtIddCxAdapterInitFinished = Ready;
    config.EvtIddCxAdapterCommitModes = Commit;
    config.EvtIddCxParseMonitorDescription = Parse;
    config.EvtIddCxMonitorGetDefaultDescriptionModes = Defaults;
    config.EvtIddCxMonitorQueryTargetModes = QueryModes;
    config.EvtIddCxMonitorAssignSwapChain = Assign;
    config.EvtIddCxMonitorUnassignSwapChain = Unassign;
    NTSTATUS status = IddCxDeviceInitConfig(init, &config);
    if (!NT_SUCCESS(status)) return status;

    WDFDEVICE device{};
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attrs, Device);
    status = WdfDeviceCreate(&init, &attrs, &device);
    if (!NT_SUCCESS(status)) return status;
    status = IddCxDeviceInitialize(device);
    if (!NT_SUCCESS(status)) return status;
    return WdfDeviceCreateDeviceInterface(device, &InterfaceId, nullptr);
}

extern "C" DRIVER_INITIALIZE DriverEntry;
_Use_decl_annotations_
extern "C" NTSTATUS DriverEntry(PDRIVER_OBJECT driver, PUNICODE_STRING path) {
    WDF_DRIVER_CONFIG config;
    WDF_DRIVER_CONFIG_INIT(&config, AddDevice);
    return WdfDriverCreate(driver, path, WDF_NO_OBJECT_ATTRIBUTES, &config, WDF_NO_HANDLE);
}

extern "C" BOOL WINAPI DllMain(HINSTANCE, DWORD, LPVOID) { return TRUE; }
