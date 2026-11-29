param(
    [switch]$Unregister,
    [ValidateSet("release", "debug")]
    [string]$Profile = "release"
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
$DllPath = Join-Path $Root "target\$Profile\freecam_vcam.dll"

if (-not (Test-Path $DllPath)) {
    Write-Host "Building freecam-vcam ($Profile)..." -ForegroundColor Cyan
    if ($Profile -eq "release") {
        cargo build --release -p freecam-vcam
    } else {
        cargo build -p freecam-vcam
    }
}

$isAdmin = ([Security.Principal.WindowsPrincipal] [Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) {
    Write-Host "Meminta izin Administrator (UAC) untuk regsvr32..." -ForegroundColor Yellow
    $argList = if ($Unregister) { "/u `"$DllPath`"" } else { "`"$DllPath`"" }
    Start-Process regsvr32.exe -ArgumentList $argList -Verb RunAs -Wait
    exit 0
}

if ($Unregister) {
    regsvr32 /u $DllPath
    Write-Host "PirateCam virtual camera berhasil di-unregister." -ForegroundColor Green
} else {
    regsvr32 $DllPath
    Write-Host "PirateCam berhasil terdaftar! Pilih 'PirateCam' di aplikasi kamera/video." -ForegroundColor Green
}
