#Requires -Version 5.1
#Requires -RunAsAdministrator
# Development kit only. Run from 64-bit Windows PowerShell, with the app closed.
# Never run the streaming client elevated or add a publisher to Trusted Publishers.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('Install','Remove')][string]$Action,
    [ValidateRange(1,16)][int]$Count = 4
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (-not [Environment]::Is64BitProcess -or $env:PROCESSOR_ARCHITECTURE -ne 'AMD64') {
    throw 'Run the x64 kit in 64-bit Windows PowerShell on x64 Windows.'
}
if (Get-Process -Name 'Local Display','display-desktop' -ErrorAction SilentlyContinue) {
    throw 'Close Local Display before changing the virtual display driver.'
}

$root = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'Local Display VDD'
$settings = Join-Path $root 'vdd_settings.xml'
$pool = Join-Path $root 'pool.txt'
$record = Join-Path $root 'instance.txt'
$key = 'HKLM:\SOFTWARE\MikeTheTech\VirtualDisplayDriver'
$archive = 'VirtualDisplayDriver-x64.Driver.Only.zip'
# Upstream x64 driver-only release 26.12.3. Never extract unverified paths.
$expected = @{
    'MttVDD.cat' = 'ee3501e3120210e16cf198b57cac55b23f4ad41a58f597199d99c47d6a5f5ac8'
    'MttVDD.dll' = 'b0e39e6ea01171f1dca7b047d09100400f40883ce6a4fe1b37eb80ac095d7828'
    'MttVDD.inf' = '2cb2bbf71a3174bc37e5e12be245eb8b767b6b3aac0ab2b36da55ccc61f943b9'
    'vdd_settings.xml' = 'f2d9d56cb62ab7f406b47b0c351aebe8b22486e7567953d591f69d439e03a535'
}
function Assert-Hash([string]$File, [string]$Digest) {
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $File).Hash -ne $Digest) {
        throw "Unexpected SHA-256 for $File."
    }
}
function Assert-Publisher([string]$File) {
    $sig = Get-AuthenticodeSignature -LiteralPath $File
    if ($sig.Status -ne 'Valid' -or
        $sig.SignerCertificate.GetNameInfo('SimpleName', $false) -ne 'SignPath Foundation' -or
        $sig.SignerCertificate.GetNameInfo('SimpleName', $true) -ne 'GlobalSign GCC R45 CodeSigning CA 2020') {
        throw "Windows did not verify the expected SignPath Foundation signature on $File. $($sig.StatusMessage)"
    }
}
function Get-VddDevice {
    # Include disconnected devices and the alternative ID from the INF.
    Get-PnpDevice | Where-Object {
        $_.HardwareID -contains 'Root\MttVDD' -or $_.HardwareID -contains 'MttVDD'
    }
}
function Wait-VddDevice([string]$Instance, [bool]$RequireStarted) {
    for ($attempt = 0; $attempt -lt 12; $attempt++) {
        $devices = @(Get-VddDevice)
        if ($devices.Count -gt 1) { throw 'Multiple VirtualDrivers devices detected. Stopping setup.' }
        if ($devices.Count -eq 1 -and $devices[0].PNPDeviceID -eq $Instance -and
            (-not $RequireStarted -or $devices[0].ConfigManagerErrorCode -eq 0)) { return }
        Start-Sleep -Milliseconds 500
    }
    throw 'Windows did not report the expected adapter state. Check Device Manager.'
}
function Get-VddPackage {
    Get-WindowsDriver -Online | Where-Object { [IO.Path]::GetFileName($_.OriginalFileName) -eq 'MttVDD.inf' }
}
function Set-VddModes {
    [xml]$xml = [IO.File]::ReadAllText($settings)
    $xml.SelectSingleNode('/vdd_settings/monitors/count').InnerText = [string]$Count
    $xml.SelectSingleNode('/vdd_settings/logging/SendLogsThroughPipe').InnerText = 'false'
    $xml.SelectSingleNode('/vdd_settings/global').InnerXml = '<g_refresh_rate>30</g_refresh_rate>'
    $modes = foreach ($size in '1920x1080','1280x720','2560x1440','3840x2160','1600x1200','2048x1536','2732x2048') {
        $w,$h = $size.Split('x')
        "<resolution><width>$w</width><height>$h</height><refresh_rate>60</refresh_rate></resolution>"
    }
    $xml.SelectSingleNode('/vdd_settings/resolutions').InnerXml = $modes -join ''
    $xml.Save($settings)
}

# SetupAPI creates one root-enumerated display adapter. Persist its generated
# instance ID for exact removal. No force flag, no boot or certificate edits.
Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;

[assembly: DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
public static class VddSetup {
    [StructLayout(LayoutKind.Sequential)]
    struct Device {
        public int size;
        public Guid display;
        public uint devInst;
        public IntPtr reserved;
    }
    [DllImport("setupapi.dll", SetLastError=true)]
    static extern IntPtr SetupDiCreateDeviceInfoList(ref Guid display, IntPtr owner);
    [DllImport("setupapi.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    static extern bool SetupDiCreateDeviceInfo(IntPtr set, string name, ref Guid display, string description, IntPtr owner, int flags, ref Device device);
    [DllImport("setupapi.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    static extern bool SetupDiOpenDeviceInfo(IntPtr set, string id, IntPtr owner, int flags, ref Device device);
    [DllImport("setupapi.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    static extern bool SetupDiSetDeviceRegistryProperty(IntPtr set, ref Device device, int key, byte[] data, int bytes);
    [DllImport("setupapi.dll", SetLastError=true)]
    static extern bool SetupDiCallClassInstaller(int operation, IntPtr set, ref Device device);
    [DllImport("setupapi.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    static extern bool SetupDiGetDeviceInstanceId(IntPtr set, ref Device device, StringBuilder id, int length, IntPtr required);
    [DllImport("setupapi.dll")]
    static extern bool SetupDiDestroyDeviceInfoList(IntPtr set);
    [DllImport("newdev.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    static extern bool UpdateDriverForPlugAndPlayDevices(IntPtr owner, string hardware, string inf, int flags, out bool reboot);
    [DllImport("newdev.dll", SetLastError=true)]
    static extern bool DiUninstallDevice(IntPtr owner, IntPtr set, ref Device device, int flags, out bool reboot);

    static void Check(bool ok) { if (!ok) throw new Win32Exception(Marshal.GetLastWin32Error()); }
    const string Hardware = @"Root\MttVDD";
    public static bool Bind(string inf) {
        bool restart;
        Check(UpdateDriverForPlugAndPlayDevices(IntPtr.Zero, Hardware, inf, 0, out restart));
        return restart;
    }
    public static bool Change(string removeId, string record) {
        Guid display = new Guid("4d36e968-e325-11ce-bfc1-08002be10318");
        Device data = new Device {size = Marshal.SizeOf(typeof(Device))};
        IntPtr set = SetupDiCreateDeviceInfoList(ref display, IntPtr.Zero);
        Check(set != new IntPtr(-1));
        try {
            bool restart;
            if (!String.IsNullOrEmpty(removeId)) {
                Check(SetupDiOpenDeviceInfo(set, removeId, IntPtr.Zero, 0, ref data));
                Check(DiUninstallDevice(IntPtr.Zero, set, ref data, 0, out restart));
                return restart;
            }
            // DICD_GENERATE_ID, SPDRP_HARDWAREID, DIF_REGISTERDEVICE.
            Check(SetupDiCreateDeviceInfo(set, "Display", ref display, "Local Display VDD", IntPtr.Zero, 1, ref data));
            byte[] ids = Encoding.Unicode.GetBytes(Hardware + "\0\0");
            Check(SetupDiSetDeviceRegistryProperty(set, ref data, 1, ids, ids.Length));
            Check(SetupDiCallClassInstaller(0x19, set, ref data));
            try {
                StringBuilder id = new StringBuilder(256);
                Check(SetupDiGetDeviceInstanceId(set, ref data, id, id.Capacity, IntPtr.Zero));
                System.IO.File.WriteAllText(record, id.ToString(), Encoding.ASCII);
            } catch {
                Check(DiUninstallDevice(IntPtr.Zero, set, ref data, 0, out restart));
                throw;
            }
            return false;
        } finally {
            SetupDiDestroyDeviceInfoList(set);
        }
    }
}
'@

function Remove-Vdd {
    if (-not (Test-Path -LiteralPath $root -PathType Container)) { throw 'No kit installation found.' }
    $items = @((Get-Item -LiteralPath $root)) + @(Get-ChildItem -LiteralPath $root -Force)
    if ($items | Where-Object { $_.Attributes -band [IO.FileAttributes]::ReparsePoint }) {
        throw 'Refusing to follow a link in the driver configuration.'
    }
    if (Test-Path -LiteralPath $key) {
        $config = Get-Item -LiteralPath $key
        if ($config.GetValue('VDDPATH') -ne $root -or $config.ValueCount -ne 1 -or $config.SubKeyCount -ne 0) {
            throw 'Another configuration is using the driver registry key. No removal attempted.'
        }
    }
    $devs = @(Get-VddDevice)
    $packages = @(Get-VddPackage)
    if ($packages.Count -gt 1) { throw 'Multiple driver packages found. Refusing removal.' }
    if ($packages.Count -eq 1) {
        $oem = $packages[0].Driver
        if ($oem -notmatch '^oem[0-9]+\.inf$') { throw 'Unexpected driver package name.' }
        Assert-Hash $packages[0].OriginalFileName $expected['MttVDD.inf']
    }
    if ($devs.Count -or $packages.Count) {
        if (-not (Test-Path -LiteralPath $record -PathType Leaf)) {
            throw 'No dedicated device record. Refusing to remove an unrelated driver.'
        }
    }
    if ($devs.Count) {
        $id = [IO.File]::ReadAllText($record)
        if ($id -notmatch '^ROOT\\DISPLAY\\[0-9]+$' -or $devs.Count -ne 1 -or
            $devs[0].PNPDeviceID -ne $id -or $devs[0].HardwareID -notcontains 'Root\MttVDD') {
            throw 'Device ownership has changed. Refusing removal.'
        }
    }
    # Active leases deny delete sharing. An atomic rename both tests that
    # lock and prevents new leases during removal, including across reboot.
    if (Test-Path -LiteralPath $pool) {
        [IO.File]::Move($pool, (Join-Path $root 'retired.txt'))
    }
    if ($devs.Count) {
        if ([VddSetup]::Change($id, '')) {
            Write-Warning 'Restart Windows and run Remove again to finish driver cleanup.'
            return 3010
        }
    }
    if ($packages.Count -eq 1) {
        # Never force deletion or uninstall devices by class or hardware ID.
        & "$env:SystemRoot\System32\pnputil.exe" /delete-driver $oem | Out-Host
        if ($LASTEXITCODE -eq 3010) { return 3010 }
        if ($LASTEXITCODE -ne 0) { throw 'Windows retained the driver package. Restart and retry Remove.' }
    }
    if (Test-Path -LiteralPath $key) { Remove-Item -LiteralPath $key }
    foreach ($name in @($expected.Keys) + @($archive,'instance.txt','retired.txt','kit.txt')) {
        $path = Join-Path $root $name
        if (Test-Path -LiteralPath $path -PathType Leaf) { [IO.File]::Delete($path) }
    }
    [IO.Directory]::Delete($root, $false)
    return 0
}

$tag = Join-Path $root 'kit.txt'
$release = '9238068c6288e05445381e7bfb111d71e1a554d44f5f9293d5156d181c83c066'
if ($Action -eq 'Remove') {
    if ([IO.File]::ReadAllText($tag) -ne $release) { throw 'Driver kit record missing or changed.' }
    exit (Remove-Vdd)
}

if ((Test-Path -LiteralPath $root) -or (Test-Path -LiteralPath $key) -or
    (Test-Path -LiteralPath 'C:\VirtualDisplayDriver') -or (Get-VddDevice) -or (Get-VddPackage)) {
    throw 'An existing MttVDD installation or configuration was found. No changes made.'
}
$source = Join-Path $PSScriptRoot $archive
Assert-Hash $source $release
Add-Type -AssemblyName System.IO.Compression.FileSystem
# Program Files supplies inherited read access to users and UMDF, and write
# access to administrators. Always create a fresh folder, never reuse one.
$null = New-Item -ItemType Directory -Path $root
try {
    [IO.File]::WriteAllText($tag, $release, [Text.Encoding]::ASCII)
    $copy = Join-Path $root $archive
    [IO.File]::Copy($source, $copy)
    Assert-Hash $copy $release
    $zip = [IO.Compression.ZipFile]::OpenRead($copy)
    try {
        foreach ($name in $expected.Keys) {
            $path = Join-Path $root $name
            [IO.Compression.ZipFileExtensions]::ExtractToFile($zip.GetEntry($name), $path)
            Assert-Hash $path $expected[$name]
        }
    } finally { $zip.Dispose() }
    Assert-Publisher (Join-Path $root 'MttVDD.cat')
    Assert-Publisher (Join-Path $root 'MttVDD.dll')
    Set-VddModes
    if (-not (Test-Path -LiteralPath 'HKLM:\SOFTWARE\MikeTheTech')) {
        $null = New-Item -Path 'HKLM:\SOFTWARE\MikeTheTech'
    }
    $null = New-Item -Path $key
    $null = New-ItemProperty -LiteralPath $key -Name VDDPATH -PropertyType String -Value $root
    $null = [VddSetup]::Change('', $record)
    $id = [IO.File]::ReadAllText($record)
    # Registration and driver start propagate asynchronously to the PnP inventory.
    Wait-VddDevice $id $false
    Write-Host 'Windows must accept the signed package. Do not change certificate trust or security settings.'
    $reboot = [VddSetup]::Bind((Join-Path $root 'MttVDD.inf'))
    Wait-VddDevice $id (-not $reboot)
    $packages = @(Get-VddPackage)
    if ($packages.Count -ne 1) { throw 'Windows did not stage the expected display driver.' }
    Assert-Hash $packages[0].OriginalFileName $expected['MttVDD.inf']
    [IO.File]::WriteAllLines($pool, [string[]]@($id, $Count), [Text.Encoding]::ASCII)
} catch {
    $cause = $_
    try {
        $rollback = Remove-Vdd
        if ($rollback -eq 3010) { Write-Warning 'Restart and run Remove again.' }
    } catch { Write-Warning "Rollback needs attention. $_" }
    throw $cause
}
if ($reboot) {
    Write-Warning 'Restart Windows before preparing the display pool.'
    exit 3010
}
Write-Host 'Driver installed. Run Local Display.exe --prepare-vdd from a non-elevated shell.'
exit 0
