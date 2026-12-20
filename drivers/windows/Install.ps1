# Personal test installation. Requires a Microsoft hardware signature or an explicitly pinned, already trusted test publisher.
#Requires -RunAsAdministrator
#Requires -Version 5.1
[CmdletBinding()]
param(
    [switch] $Remove,
    [string] $SignedDriver,
    [ValidatePattern('^[0-9A-Fa-f]{40}$')] [string] $PublisherThumbprint,
    [ValidatePattern('^[0-9A-Fa-f]{64}$')] [string] $AppHash
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (![Environment]::Is64BitProcess -or [Environment]::OSVersion.Version.Build -lt 22621) {
    throw 'Use 64-bit Windows PowerShell on Windows 11 22H2 or later.'
}
$dir = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'Local Display'
$hardware = 'ROOT\LocalDisplayIdd'
$pnputil = "$env:SystemRoot\System32\pnputil.exe"
function Get-LocalDisplayAdapter {
    Get-PnpDevice | Where-Object { $_.InstanceId -like 'ROOT\DEVGEN*' -and $_.HardwareID -contains $hardware }
}
function Invoke-PnpCommand {
    & $pnputil @args
    if ($LASTEXITCODE -eq 3010) { throw 'Windows requested a restart. Restart manually and check Device Manager.' }
    if ($LASTEXITCODE) { throw "PnPUtil failed with code $LASTEXITCODE." }
}
function Get-KitTool([string]$subdir, [string]$name) {
    $kit = "${env:ProgramFiles(x86)}\Windows Kits\10\$subdir"
    $tool = Get-ChildItem -Path "$kit\10.*\x64\$name","$kit\x64\$name" -ErrorAction SilentlyContinue |
        Sort-Object FullName -Descending | Select-Object -First 1
    if (!$tool -or (Get-AuthenticodeSignature $tool.FullName).Status -ne 'Valid') {
        throw "A trusted Windows Kit copy of $name is required."
    }
    return $tool.FullName
}
if (Test-Path -LiteralPath $dir) {
    $folder = Get-Item -LiteralPath $dir
    if (($folder.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        !(Test-Path -LiteralPath "$dir\LocalDisplay.install")) {
        throw 'The destination belongs to another installation. No changes made.'
    }
}
$existing = @(Get-LocalDisplayAdapter)
if ($Remove) {
    if (!(Test-Path "$dir\LocalDisplay.install")) { throw 'No managed test installation found.' }
    foreach ($device in $existing) { Invoke-PnpCommand /remove-device $device.InstanceId }
    $drivers = Get-WindowsDriver -Online | Where-Object {
        $_.ProviderName -eq 'Local Display' -and $_.ClassName -eq 'Display' -and
        [IO.Path]::GetFileName($_.OriginalFileName) -eq 'LocalDisplay.inf' -and
        $_.Driver -match '^oem[0-9]+\.inf$' -and
        (Get-FileHash $_.OriginalFileName).Hash -eq (Get-Content "$dir\LocalDisplay.install" -Raw).Trim()
    }
    foreach ($driver in $drivers) { Invoke-PnpCommand /delete-driver $driver.Driver }
    foreach ($name in 'Local Display.exe','LocalDisplay.dll','LocalDisplay.cat','LocalDisplay.inf','LocalDisplay.install') {
        if (Test-Path "$dir\$name") { Remove-Item -LiteralPath "$dir\$name" }
    }
    if (!(Get-ChildItem -Force $dir)) { [IO.Directory]::Delete($dir) }
    return
}
if (!$SignedDriver -or !$AppHash) { throw 'Supply -SignedDriver <signed package folder> and -AppHash <local build SHA256>.' }
if ($existing.Count -or (Test-Path $dir)) { throw 'Remove the existing test installation first.' }
$devgen = Get-KitTool 'Tools' 'devgen.exe'
$sign = Get-KitTool 'bin' 'signtool.exe'
$app = "$PSScriptRoot\..\..\target\windows-idd\Local Display.exe"
if ((Get-FileHash -LiteralPath $app).Hash -ne $AppHash) { throw 'Application build hash mismatch.' }
$files = 'LocalDisplay.inf','LocalDisplay.dll','LocalDisplay.cat'
foreach ($file in $files) {
    if (!(Test-Path -LiteralPath "$SignedDriver\$file" -PathType Leaf)) { throw "Missing $file." }
}
# Check protected copies, never install from a user-writable temporary directory.
New-Item -ItemType Directory -Path $dir | Out-Null
try {
    foreach ($file in $files) { [IO.File]::Copy((Resolve-Path -LiteralPath "$SignedDriver\$file").Path, "$dir\$file") }
    $cat = "$dir\LocalDisplay.cat"
    $signature = Get-AuthenticodeSignature $cat
    if ($signature.Status -ne 'Valid') { throw 'The driver catalog must be valid and trusted.' }
    if ($PublisherThumbprint) {
        if ($signature.SignerCertificate.Thumbprint -ne $PublisherThumbprint -or
            !(Test-Path "Cert:\LocalMachine\TrustedPublisher\$PublisherThumbprint")) {
            throw 'The catalog must match your existing machine-trusted development publisher.'
        }
    } elseif ($signature.SignerCertificate.Subject -notmatch 'CN=Microsoft Windows Hardware Compatibility Publisher(,|$)') {
        throw 'A Microsoft hardware publisher catalog or a pinned, trusted development publisher is required.'
    }
    foreach ($file in 'LocalDisplay.inf','LocalDisplay.dll') {
        & $sign verify /pa /c $cat "$dir\$file"
        if ($LASTEXITCODE) { throw "Catalog validation failed for $file." }
    }
    [IO.File]::Copy($app, "$dir\Local Display.exe")
    if ((Get-FileHash "$dir\Local Display.exe").Hash -ne $AppHash) { throw 'Application changed during installation.' }
    (Get-FileHash "$dir\LocalDisplay.inf").Hash | Set-Content -Encoding Ascii "$dir\LocalDisplay.install"
} catch {
    foreach ($file in ($files + 'Local Display.exe' + 'LocalDisplay.install')) {
        if (Test-Path "$dir\$file") { Remove-Item -LiteralPath "$dir\$file" }
    }
    [IO.Directory]::Delete($dir)
    throw
}
try {
    Invoke-PnpCommand /add-driver "$dir\LocalDisplay.inf"
    & $devgen /add /bus ROOT /hardwareid $hardware
    if ($LASTEXITCODE) { throw 'WDK DevGen could not create the adapter.' }
    for ($i = 0; $i -lt 12; $i++) {
        Start-Sleep -Milliseconds 750
        $adapters = @(Get-LocalDisplayAdapter)
        if ($adapters.Count -eq 1 -and $adapters[0].Status -eq 'OK' -and $adapters[0].Class -eq 'Display') {
            Write-Host "Adapter ready. Start $dir\Local Display.exe without elevation."
            return
        }
    }
    throw 'The adapter did not start. Check Device Manager.'
} catch {
    Write-Warning 'Setup is incomplete. Use Install.ps1 -Remove to remove this test installation.'
    throw
}
