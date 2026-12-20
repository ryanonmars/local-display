# Run as a standard user in an x64 Visual Studio Developer PowerShell.
#Requires -Version 5.1
[CmdletBinding()]
param([ValidatePattern('^[0-9A-Fa-f]{40}$')] [string] $PublisherThumbprint)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = (Resolve-Path "$PSScriptRoot\..\..").Path
$out = "$root\target\windows-idd"
if ($env:VSCMD_ARG_TGT_ARCH -ne 'x64') { throw 'Use an x64 Visual Studio Developer PowerShell.' }
$kit = "${env:ProgramFiles(x86)}\Windows Kits\10\bin"
$inf2cat = Get-ChildItem "$kit\10.*\x86\Inf2Cat.exe" | Sort-Object FullName -Descending | Select-Object -First 1
if (!$inf2cat) { throw 'Install the matching Windows 11 SDK and WDK with Inf2Cat.' }
Push-Location $root
try {
    $env:CARGO_TARGET_DIR = "$root\target"
    $msvc = '+1.100.1-x86_64-pc-windows-msvc'
    cargo $msvc test --locked -p display-platform-windows --lib
    if ($LASTEXITCODE) { throw 'Windows adapter tests failed.' }
    cargo $msvc build --locked --release --target x86_64-pc-windows-msvc -p display-desktop
    if ($LASTEXITCODE) { throw 'Application build failed.' }
    New-Item -ItemType Directory -Force -Path $out | Out-Null
    Copy-Item "$root\target\x86_64-pc-windows-msvc\release\display-desktop.exe" "$out\Local Display.exe" -Force
    msbuild "$PSScriptRoot\LocalDisplay.vcxproj" /t:Rebuild /p:Configuration=Release /p:Platform=x64 /p:SignMode=Off
    if ($LASTEXITCODE) { throw 'WDK build failed.' }
    $package = "$out\unsigned"
    if ($PublisherThumbprint) {
        if (!(Test-Path "Cert:\LocalMachine\TrustedPublisher\$PublisherThumbprint")) {
            throw 'Use an existing, machine-trusted development publisher. No trust settings were changed.'
        }
        $package = "$out\personal"
        $sign = Join-Path $inf2cat.Directory.Parent.FullName 'x64\signtool.exe'
        if ((Get-AuthenticodeSignature $sign).Status -ne 'Valid') { throw 'A trusted SDK SignTool is required.' }
    }
    New-Item -ItemType Directory -Force -Path $package | Out-Null
    Copy-Item "$out\bin\LocalDisplay.dll","$out\bin\LocalDisplay.inf" $package -Force
    if ($PublisherThumbprint) {
        & $sign sign /fd SHA256 /sha1 $PublisherThumbprint "$package\LocalDisplay.dll" "$out\Local Display.exe"
        if ($LASTEXITCODE) { throw 'Personal development binary signing failed.' }
    }
    & $inf2cat.FullName "/driver:$package" /os:10_NI_X64,10_GE_X64
    if ($LASTEXITCODE) { throw 'Driver package validation failed.' }
    if ($PublisherThumbprint) {
        & $sign sign /fd SHA256 /sha1 $PublisherThumbprint "$package\LocalDisplay.cat"
        if ($LASTEXITCODE) { throw 'Personal development catalog signing failed.' }
        Write-Host "Personal test package in $package"
    } else {
        Write-Host "Unsigned driver files for review and signing in $package"
    }
    Write-Host 'Application SHA-256 for Install.ps1'
    (Get-FileHash "$out\Local Display.exe" -Algorithm SHA256).Hash
} finally {
    Pop-Location
}
