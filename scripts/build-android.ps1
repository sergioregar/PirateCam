param(
    [string]$Abi = "arm64-v8a",
    [switch]$SkipApk
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot

$SdkRoot = if ($env:ANDROID_HOME) { $env:ANDROID_HOME } else { "$env:LOCALAPPDATA\Android\Sdk" }
$NdkDir = Get-ChildItem "$SdkRoot\ndk" -Directory -ErrorAction SilentlyContinue |
    Sort-Object Name -Descending |
    Where-Object { Test-Path (Join-Path $_.FullName "toolchains\llvm\prebuilt\windows-x86_64\bin\aarch64-linux-android26-clang.cmd") } |
    Select-Object -First 1 -ExpandProperty FullName
if (-not $NdkDir) {
    throw "Android NDK lengkap (berisi toolchains\llvm\prebuilt\windows-x86_64\bin) tidak ditemukan di $SdkRoot\ndk"
}

$TargetMap = @{
    "arm64-v8a"   = @{ RustTarget = "aarch64-linux-android"; ClangPrefix = "aarch64-linux-android26" }
    "armeabi-v7a" = @{ RustTarget = "armv7-linux-androideabi"; ClangPrefix = "armv7a-linux-androideabi26" }
    "x86_64"      = @{ RustTarget = "x86_64-linux-android"; ClangPrefix = "x86_64-linux-android26" }
}
if (-not $TargetMap.ContainsKey($Abi)) {
    throw "ABI tidak dikenal: $Abi (pilih arm64-v8a, armeabi-v7a, atau x86_64)"
}

$Info = $TargetMap[$Abi]
$RustTarget = $Info.RustTarget
$ToolchainBin = "$NdkDir\toolchains\llvm\prebuilt\windows-x86_64\bin"
$Linker = "$ToolchainBin\$($Info.ClangPrefix)-clang.cmd"

if (-not (Test-Path $Linker)) {
    throw @"
Linker Android NDK tidak ditemukan di:
  $Linker

Folder NDK ($NdkDir) tampak belum selesai diunduh/ekstrak.
Silakan install ulang NDK via Android Studio (Settings -> SDK Manager -> SDK Tools -> NDK (Side by side))
atau jalankan:
  sdkmanager --install "ndk;28.2.13676358"
Lalu jalankan kembali .\scripts\build-android.ps1 -Abi $Abi
"@
}

Write-Host "Using NDK: $NdkDir" -ForegroundColor Cyan
Write-Host "Target: $RustTarget ($Abi)" -ForegroundColor Cyan

# Ensure Rust Android target is installed
rustup target add $RustTarget

$EnvKey = "CARGO_TARGET_" + ($RustTarget.ToUpper() -replace "-", "_") + "_LINKER"
Set-Item -Path "env:$EnvKey" -Value $Linker
$env:AR = "$ToolchainBin\llvm-ar.exe"

Push-Location $Root
try {
    cargo build --release -p freecam-android --target $RustTarget

    $SoSrc = Join-Path $Root "target\$RustTarget\release\libfreecam_android.so"
    $JniDstDir = Join-Path $Root "android\app\src\main\jniLibs\$Abi"
    New-Item -ItemType Directory -Force -Path $JniDstDir | Out-Null
    Copy-Item -Force $SoSrc (Join-Path $JniDstDir "libfreecam_android.so")
    Write-Host "Berhasil menyalin libfreecam_android.so ke $JniDstDir" -ForegroundColor Green

    if (-not $SkipApk) {
        $LocalProps = Join-Path $Root "android\local.properties"
        $EscapedSdk = $SdkRoot -replace "\\", "\\\\"
        Set-Content -Path $LocalProps -Value "sdk.dir=$EscapedSdk"

        $LocalGradle = "$env:USERPROFILE\.gradle\manual-dist\gradle-8.10.2\bin\gradle.bat"
        $GradleCmd = if (Test-Path $LocalGradle) { $LocalGradle } else { Join-Path $Root "android\gradlew.bat" }
        if (Test-Path $GradleCmd) {
            if (Test-Path "C:\Program Files\Java\jdk-21") {
                $env:JAVA_HOME = "C:\Program Files\Java\jdk-21"
            }
            $env:ANDROID_HOME = $SdkRoot
            Push-Location (Join-Path $Root "android")
            try {
                & $GradleCmd assembleDebug --no-daemon
            } finally {
                Pop-Location
            }
            $ApkOut = Join-Path $Root "android\app\build\outputs\apk\debug\app-debug.apk"
            if (Test-Path $ApkOut) {
                $DistDir = Join-Path $Root "dist"
                New-Item -ItemType Directory -Force -Path $DistDir | Out-Null
                Copy-Item -Force $ApkOut (Join-Path $DistDir "FreeCamHD-v0.1.0.apk")
                Write-Host "APK siap instal tersedia di: $DistDir\FreeCamHD-v0.1.0.apk" -ForegroundColor Green
            }
        }
    }
} finally {
    Pop-Location
}
