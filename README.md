<p align="center">
  <img src="assets/piratecam_logo_256.png" alt="PirateCam Logo" width="128" />
</p>

<h1 align="center">PirateCam</h1>

<p align="center">
  High-performance, ultra-low-latency open-source virtual camera suite turning your Android phone into a pro-grade Windows webcam.<br/>
  Built with <strong>Rust</strong>, <strong>Android Camera2 + MediaCodec</strong>, <strong>DirectShow COM</strong>, and <strong>End-to-End Encryption (X25519 + ChaCha20-Poly1305)</strong>.
</p>

<p align="center">
  <a href="https://piratecam.web.id"><img src="https://img.shields.io/badge/website-piratecam.web.id-D92323.svg" alt="Official Website" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-crimson.svg" alt="MIT License" /></a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%2F11%20%7C%20Android-202026" alt="Platform" />
  <img src="https://img.shields.io/badge/language-Rust%20%7C%20Kotlin-orange" alt="Language" />
</p>

<p align="center">
  <strong>Official Website &amp; Downloads:</strong> <a href="https://piratecam.web.id">https://piratecam.web.id</a>
</p>

---

## Features

- **Ultra-Low-Latency Streaming**: Zero-copy 24-byte binary framing (`FCHD`), hardware video encoding on Android (`H.264`, `HEVC`, `MJPEG`), and hardware decoding on Windows (`Media Foundation MFT` + `OpenH264` fallback).
- **DirectShow Virtual Camera (No Kernel Driver Required)**: Pure Rust 64-bit COM DirectShow source filter (`freecam_vcam.dll`) supporting `YUY2`, `RGB32`, and `RGB24` with native compatibility across **OBS Studio, Discord, Zoom, Microsoft Teams, and Google Meet**.
- **Full Android Camera2 Pro Controls**:
  - Multi-lens switching (Ultra-wide, Wide, Telephoto, Front)
  - Up to **4K 60fps** and **1080p 120fps** (device-dependent)
  - Real-time live sliders for **Manual Focus Distance**, **Exposure Compensation (EV)**, **Manual ISO & Shutter Speed**, **Manual White Balance (Kelvin)**, and **Bitrate**
  - Tap-to-focus on desktop preview, optical/electronic stabilization (OIS/EIS), torch, rotation, and mirror/flip (including Virtual Camera output flip)
- **3 Flexible Connection Modes**:
  - **USB (ADB Forward)** — fastest & most reliable wired connection
  - **Wi-Fi / LAN & Wi-Fi Direct** — automatic UDP discovery + low-latency TCP
  - **Public Network (4G/5G / Internet)** — NAT traversal + zero-knowledge E2EE Relay Server (`freecam-relay`)
- **End-to-End Encryption**: Authenticated key exchange & transport encryption using `X25519` + `ChaCha20-Poly1305`.
- **Desktop Quality of Life**: Background **System Tray** minimization, WASAPI audio output (works with VB-Audio Virtual Cable for Virtual Mic), built-in Test Camera / Simulator, and a native **Windows Setup & Uninstaller** (`PirateCam-Setup-x64.exe` / `Uninstall-PirateCam.exe`) with an option to keep or remove the Virtual Camera driver.

---

## Monorepo Architecture

| Crate / Folder | Language | Description |
|---|---|---|
| [`crates/freecam-protocol`](crates/freecam-protocol) | Rust | Binary framing (`FCHD`), Camera2 capability schema, real-time control commands, discovery/relay signaling, and lock-free Seqlock Shared Memory (`Local\FreeCamHD_SharedFrame_v1`). |
| [`crates/freecam-transport`](crates/freecam-transport) | Rust | USB ADB forwarder, Wi-Fi/LAN discovery & TCP transport, UDP NAT hole-punching, relay fallback, and E2EE (`X25519` + `ChaCha20-Poly1305`). |
| [`crates/freecam-relay`](crates/freecam-relay) | Rust | Lightweight self-hostable signaling & zero-knowledge E2EE relay server for internet connections. |
| [`crates/freecam-vcam`](crates/freecam-vcam) | Rust (COM DLL) | 64-bit Windows DirectShow Virtual Camera filter (`freecam_vcam.dll`) publishing **PirateCam** to OBS, Discord, Zoom, and browsers. |
| [`crates/freecam-desktop`](crates/freecam-desktop) | Rust | GPU-accelerated Windows Studio app (`egui`/`eframe`) with Hardware MFT/OpenH264 decoding, System Tray, WASAPI audio, Camera2 controls, and built-in Test Camera. |
| [`crates/freecam-desktop-lite`](crates/freecam-desktop-lite) | Rust | Lightweight Windows desktop receiver variant. |
| [`crates/freecam-installer`](crates/freecam-installer) | Rust (Win32) | Native dark-themed Windows Setup (`PirateCam-Setup-x64.exe`) and dedicated Uninstaller (`Uninstall-PirateCam.exe`) with optional Virtual Camera retention. |
| [`crates/freecam-android`](crates/freecam-android) | Rust (JNI `.so`) | Native Android networking & framing library (`libfreecam_android.so`) accepting video/audio buffers via `DirectByteBuffer`. |
| [`android/`](android) | Kotlin + Compose | Android camera client with Camera2 API, Hardware `MediaCodec` Surface encoder, 48kHz audio capture, Wi-Fi Direct Group Owner, and Foreground Service. |

---

## Building from Source

### Prerequisites
- **Windows 10/11 (x64)** with [Rust toolchain](https://rustup.rs/) (edition 2024) & MSVC Build Tools / Windows SDK
- For Android builds: **Android SDK**, **Android NDK**, and **JDK 21**

### 1. Build Windows Desktop, Virtual Camera DLL & Relay Server
```powershell
cargo build --release --workspace --exclude freecam-android --exclude freecam-installer
```

### 2. Register the Virtual Camera (`PirateCam`)
Run the helper script (prompts for Administrator UAC for `regsvr32`):
```powershell
.\scripts\register-vcam.ps1
```
To unregister:
```powershell
.\scripts\register-vcam.ps1 -Unregister
```

### 3. Run PirateCam Desktop Studio
```powershell
cargo run --release -p freecam-desktop
```
> **Quick Test**: Click **Test Camera** in the top bar to test Virtual Camera output in OBS, Discord, or Zoom before connecting a phone.

### 4. Build the Windows Installer & Uninstaller (`PirateCam-Setup-x64.exe`)
`freecam-installer` embeds compressed `PirateCam.exe` and `freecam_vcam.dll` payloads from `dist/portable/`:
```powershell
New-Item -ItemType Directory -Force dist\portable | Out-Null
Copy-Item target\release\PirateCam.exe dist\portable\PirateCam.exe
Copy-Item target\release\freecam_vcam.dll dist\portable\freecam_vcam.dll
cargo build --release -p freecam-installer
```
The built executable is located at `target\release\PirateCam-Setup-x64.exe`. When installed, it copies itself as `Uninstall-PirateCam.exe` which automatically opens the dedicated Uninstall UI.

### 5. Build Android Native Core (`libfreecam_android.so`) & APK
```powershell
.\scripts\build-android.ps1 -Abi arm64-v8a
```
This script adds the `aarch64-linux-android` Rust target, compiles `crates/freecam-android` with the Android NDK, copies `libfreecam_android.so` into `android/app/src/main/jniLibs/arm64-v8a/`, and builds the APK via Gradle.

### 6. Self-Host the Public Relay Server (Optional)
```powershell
.\scripts\run-relay.ps1 -Bind 0.0.0.0:7890 -UdpBind 0.0.0.0:7891
```
Open TCP `7890` and UDP `7891` in your firewall, then enter your server address, matching **Room Code**, and **E2EE Passphrase** on both Desktop and Android.

---

## Connecting Android to Windows

1. **USB (Lowest Latency)**
   - Enable **USB Debugging** on Android and connect via USB cable.
   - Open **PirateCam** on Android.
   - In Desktop Studio → **Connect → USB (ADB)**, scan devices and click **Connect**.
2. **Wi-Fi / LAN & Wi-Fi Direct**
   - Connect both devices to the same Wi-Fi network, or start a **Wi-Fi Direct Group** from Android and connect Windows to the `DIRECT-...` SSID.
   - Select your phone from auto-discovery in Desktop Studio (or enter its IP & port `7878`).
3. **Public Network (4G/5G / Internet)**
   - Start `freecam-relay` on a public server and join the same Room Code + E2EE Passphrase on both devices.

### Optional: Phone Microphone as Virtual Mic
1. Install [VB-Audio Virtual Cable](https://vb-audio.com/Cable/) on Windows.
2. In PirateCam Desktop **Output** tab, select `CABLE Input (VB-Audio Virtual Cable)` as audio output.
3. In OBS, Discord, or Zoom, select `CABLE Output (VB-Audio Virtual Cable)` as your microphone.

---

## Contributing

Contributions, bug reports, and pull requests are welcome! Feel free to open an issue or submit a PR.

## License

This project is open source and licensed under the [MIT License](LICENSE).
