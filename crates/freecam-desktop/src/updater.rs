//! Zero-dependency (WinHTTP + SHA-256) in-app update checker and installer launcher for PirateCam PC.
//!
//! Checks `https://piratecam.web.id/version.json` asynchronously in the background on startup.
//! When a newer version is available:
//! - **Installed mode** (`Uninstall-PirateCam.exe` present beside `PirateCam.exe`):
//!   Downloads `PirateCam-Setup-x64.exe` into `%TEMP%` with live progress, verifies its
//!   SHA-256 checksum against `version.json`, launches the setup wizard, and signals the app to exit.
//! - **Portable mode**:
//!   Opens the verified `https://` Portable ZIP download URL in the user's default browser.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_MANIFEST_URL: &str = "https://piratecam.web.id/version.json";
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_INSTALLER_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
pub struct ReleaseManifest {
    pub version: String,
    #[serde(default)]
    pub release_date: Option<String>,
    pub installer_url: String,
    pub installer_sha256: String,
    pub portable_url: String,
    #[serde(default)]
    pub portable_sha256: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
}

#[derive(Debug, Clone)]
pub enum UpdateState {
    Idle,
    Checking,
    UpToDate,
    Available(ReleaseManifest),
    Downloading {
        manifest: ReleaseManifest,
        downloaded: u64,
        total: Option<u64>,
    },
    Verifying(ReleaseManifest),
    ReadyToExit(ReleaseManifest),
    Failed {
        manifest: ReleaseManifest,
        error: String,
    },
}

impl UpdateState {
    pub fn manifest(&self) -> Option<&ReleaseManifest> {
        match self {
            Self::Available(m)
            | Self::Downloading { manifest: m, .. }
            | Self::Verifying(m)
            | Self::ReadyToExit(m)
            | Self::Failed { manifest: m, .. } => Some(m),
            Self::Idle | Self::Checking | Self::UpToDate => None,
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Downloading { .. } | Self::Verifying(_))
    }
}

pub struct UpdateController {
    state: Arc<Mutex<UpdateState>>,
    repaint_ctx: Arc<Mutex<Option<egui::Context>>>,
    is_installed_mode: bool,
}

impl UpdateController {
    pub fn new(ctx: egui::Context) -> Self {
        let is_installed_mode = detect_installed_mode();
        Self {
            state: Arc::new(Mutex::new(UpdateState::Idle)),
            repaint_ctx: Arc::new(Mutex::new(Some(ctx))),
            is_installed_mode,
        }
    }

    pub fn is_installed_mode(&self) -> bool {
        self.is_installed_mode
    }

    pub fn state(&self) -> UpdateState {
        self.state.lock().clone()
    }

    fn set_state(
        state: &Arc<Mutex<UpdateState>>,
        repaint: &Arc<Mutex<Option<egui::Context>>>,
        next: UpdateState,
    ) {
        *state.lock() = next;
        if let Some(ctx) = repaint.lock().as_ref() {
            ctx.request_repaint();
        }
    }

    /// Spawns a non-blocking background thread to check `version.json`.
    /// Network/offline failures are ignored silently so startup is never disrupted.
    pub fn start_background_check(&self) {
        let state = Arc::clone(&self.state);
        let repaint = Arc::clone(&self.repaint_ctx);

        {
            let mut guard = state.lock();
            if !matches!(*guard, UpdateState::Idle | UpdateState::UpToDate) {
                return;
            }
            *guard = UpdateState::Checking;
        }

        let _ = std::thread::Builder::new()
            .name("piratecam-update-check".into())
            .spawn(move || {
                // Delay slightly so window initialization & GPU upload finish first
                std::thread::sleep(Duration::from_millis(1200));

                let url = std::env::var("PIRATECAM_UPDATE_URL")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| DEFAULT_MANIFEST_URL.to_string());

                match fetch_and_validate_manifest(&url) {
                    Ok(manifest) => {
                        if is_newer_version(CURRENT_VERSION, &manifest.version) {
                            tracing::info!(
                                current = CURRENT_VERSION,
                                latest = %manifest.version,
                                "PirateCam update available"
                            );
                            Self::set_state(&state, &repaint, UpdateState::Available(manifest));
                        } else {
                            tracing::debug!(
                                current = CURRENT_VERSION,
                                latest = %manifest.version,
                                "PirateCam is up to date"
                            );
                            Self::set_state(&state, &repaint, UpdateState::UpToDate);
                        }
                    }
                    Err(e) => {
                        tracing::debug!(error = %e, "Background update check skipped/offline");
                        Self::set_state(&state, &repaint, UpdateState::Idle);
                    }
                }
            });
    }

    /// Option 1 (Recommended):
    /// - Installed mode: downloads `PirateCam-Setup-x64.exe` to `%TEMP%`, verifies SHA-256,
    ///   launches the setup wizard, and transitions to `ReadyToExit`.
    /// - Portable mode: opens the Portable ZIP URL in the default browser.
    pub fn trigger_update(&self, manifest: ReleaseManifest) {
        if !self.is_installed_mode {
            if let Err(e) = open_https_url(&manifest.portable_url) {
                Self::set_state(
                    &self.state,
                    &self.repaint_ctx,
                    UpdateState::Failed { manifest, error: e },
                );
            }
            return;
        }

        let state = Arc::clone(&self.state);
        let repaint = Arc::clone(&self.repaint_ctx);

        {
            let guard = state.lock();
            if guard.is_busy() {
                return;
            }
        }

        Self::set_state(
            &state,
            &repaint,
            UpdateState::Downloading {
                manifest: manifest.clone(),
                downloaded: 0,
                total: None,
            },
        );

        let _ = std::thread::Builder::new()
            .name("piratecam-update-download".into())
            .spawn(move || {
                match download_verify_and_launch_installer(&manifest, &state, &repaint) {
                    Ok(()) => {
                        Self::set_state(&state, &repaint, UpdateState::ReadyToExit(manifest));
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, "Update download/launch failed");
                        Self::set_state(
                            &state,
                            &repaint,
                            UpdateState::Failed { manifest, error },
                        );
                    }
                }
            });
    }

    #[allow(dead_code)]
    pub fn open_website(&self) {
        let _ = open_https_url("https://piratecam.web.id");
    }
}

fn detect_installed_mode() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join("Uninstall-PirateCam.exe").is_file()))
        .unwrap_or(false)
}

pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

pub fn is_valid_https_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.starts_with("https://") && trimmed.len() > "https://a.b".len()
}

pub fn is_valid_sha256_hex(hex_str: &str) -> bool {
    let s = hex_str.trim();
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
fn sha256_bytes_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    bytes_to_lower_hex(&digest)
}

fn bytes_to_lower_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn verify_sha256_match(expected_hex: &str, actual_hex: &str) -> bool {
    is_valid_sha256_hex(expected_hex)
        && is_valid_sha256_hex(actual_hex)
        && expected_hex.trim().eq_ignore_ascii_case(actual_hex.trim())
}

pub fn parse_manifest_json(json_bytes: &[u8]) -> Result<ReleaseManifest, String> {
    let manifest: ReleaseManifest =
        serde_json::from_slice(json_bytes).map_err(|e| format!("Invalid version.json: {e}"))?;
    if parse_semver(&manifest.version).is_none() {
        return Err(format!("Invalid version format in manifest: {}", manifest.version));
    }
    if !is_valid_https_url(&manifest.installer_url) {
        return Err("Manifest installer_url must use https://".into());
    }
    if !is_valid_https_url(&manifest.portable_url) {
        return Err("Manifest portable_url must use https://".into());
    }
    if !is_valid_sha256_hex(&manifest.installer_sha256) {
        return Err("Manifest installer_sha256 must be a 64-char hex digest".into());
    }
    if let Some(ref p_sha) = manifest.portable_sha256 {
        if !is_valid_sha256_hex(p_sha) {
            return Err("Manifest portable_sha256 must be a 64-char hex digest".into());
        }
    }
    Ok(manifest)
}

fn fetch_and_validate_manifest(url: &str) -> Result<ReleaseManifest, String> {
    if !is_valid_https_url(url) {
        return Err("Update manifest URL must use https://".into());
    }
    let mut body = Vec::with_capacity(1024);
    winhttp_download(url, MAX_MANIFEST_BYTES, 6_000, |chunk, _total| {
        body.extend_from_slice(chunk);
        Ok(())
    })?;
    parse_manifest_json(&body)
}

fn temp_installer_path(version: &str) -> PathBuf {
    let safe_ver: String = version
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
        .collect();
    let filename = format!(
        "PirateCam-Setup-v{}-x64.exe",
        safe_ver.trim_start_matches(['v', 'V'])
    );
    std::env::temp_dir().join(filename)
}

fn download_verify_and_launch_installer(
    manifest: &ReleaseManifest,
    state: &Arc<Mutex<UpdateState>>,
    repaint: &Arc<Mutex<Option<egui::Context>>>,
) -> Result<(), String> {
    let target_path = temp_installer_path(&manifest.version);
    if target_path.exists() {
        let _ = std::fs::remove_file(&target_path);
    }

    let mut file = File::create(&target_path)
        .map_err(|e| format!("Failed to create temp installer file: {e}"))?;
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut last_ui_report = std::time::Instant::now();

    let download_result = winhttp_download(
        &manifest.installer_url,
        MAX_INSTALLER_BYTES,
        20_000,
        |chunk, total| {
            file.write_all(chunk)
                .map_err(|e| format!("Failed writing installer file: {e}"))?;
            hasher.update(chunk);
            downloaded += chunk.len() as u64;

            if last_ui_report.elapsed() >= Duration::from_millis(50) || Some(downloaded) == total {
                last_ui_report = std::time::Instant::now();
                UpdateController::set_state(
                    state,
                    repaint,
                    UpdateState::Downloading {
                        manifest: manifest.clone(),
                        downloaded,
                        total,
                    },
                );
            }
            Ok(())
        },
    );

    drop(file);

    if let Err(err) = download_result {
        let _ = std::fs::remove_file(&target_path);
        return Err(err);
    }

    UpdateController::set_state(state, repaint, UpdateState::Verifying(manifest.clone()));
    let actual_sha = bytes_to_lower_hex(&hasher.finalize());
    if !verify_sha256_match(&manifest.installer_sha256, &actual_sha) {
        let _ = std::fs::remove_file(&target_path);
        return Err(
            "Security verification failed (SHA-256 mismatch). The downloaded file was removed."
                .into(),
        );
    }

    launch_installer_exe(&target_path)?;
    Ok(())
}

#[cfg(windows)]
fn open_https_url(url: &str) -> Result<(), String> {
    if !is_valid_https_url(url) {
        return Err("Refusing to open non-HTTPS URL".into());
    }
    shell_execute_open(url)
}

#[cfg(not(windows))]
fn open_https_url(_url: &str) -> Result<(), String> {
    Err("Not supported on non-Windows".into())
}

#[cfg(windows)]
fn launch_installer_exe(path: &Path) -> Result<(), String> {
    shell_execute_open(&path.to_string_lossy())
}

#[cfg(not(windows))]
fn launch_installer_exe(_path: &Path) -> Result<(), String> {
    Err("Not supported on non-Windows".into())
}

#[cfg(windows)]
fn shell_execute_open(target: &str) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows_core::PCWSTR;

    let to_wide = |s: &str| -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    };

    let verb = to_wide("open");
    let file = to_wide(target);
    let result = unsafe {
        ShellExecuteW(
            HWND::default(),
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (result.0 as isize) <= 32 {
        return Err(format!(
            "Failed to launch installer/URL (ShellExecuteW code {})",
            result.0 as isize
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn winhttp_download<F>(
    url: &str,
    max_bytes: u64,
    receive_timeout_ms: i32,
    mut on_chunk: F,
) -> Result<(), String>
where
    F: FnMut(&[u8], Option<u64>) -> Result<(), String>,
{
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Networking::WinHttp::{
        URL_COMPONENTS, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
        WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
        WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest,
        WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
        WinHttpSendRequest, WinHttpSetTimeouts,
    };
    use windows_core::PCWSTR;

    struct HandleGuard(*mut core::ffi::c_void);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    let to_wide = |s: &str| -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    };

    let url_wide: Vec<u16> = OsStr::new(url).encode_wide().collect();
    let mut comps = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        dwHostNameLength: u32::MAX,
        dwUrlPathLength: u32::MAX,
        dwExtraInfoLength: u32::MAX,
        ..Default::default()
    };

    unsafe {
        WinHttpCrackUrl(&url_wide, 0, &mut comps)
            .map_err(|e| format!("Invalid URL ({url}): {e}"))?;
    }

    if comps.lpszHostName.is_null() || comps.dwHostNameLength == 0 {
        return Err("URL missing hostname".into());
    }

    let host_slice = unsafe {
        std::slice::from_raw_parts(comps.lpszHostName.0, comps.dwHostNameLength as usize)
    };
    let mut host_wide = host_slice.to_vec();
    host_wide.push(0);

    let mut path_wide = Vec::new();
    if !comps.lpszUrlPath.is_null() && comps.dwUrlPathLength > 0 {
        let s = unsafe {
            std::slice::from_raw_parts(comps.lpszUrlPath.0, comps.dwUrlPathLength as usize)
        };
        path_wide.extend_from_slice(s);
    } else {
        path_wide.push(b'/' as u16);
    }
    if !comps.lpszExtraInfo.is_null() && comps.dwExtraInfoLength > 0 {
        let s = unsafe {
            std::slice::from_raw_parts(comps.lpszExtraInfo.0, comps.dwExtraInfoLength as usize)
        };
        path_wide.extend_from_slice(s);
    }
    path_wide.push(0);

    let user_agent = to_wide(&format!("PirateCam/{CURRENT_VERSION}"));
    let session = HandleGuard(unsafe {
        WinHttpOpen(
            PCWSTR(user_agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    });
    if session.0.is_null() {
        return Err("WinHttpOpen failed".into());
    }

    unsafe {
        let _ = WinHttpSetTimeouts(session.0, 4_000, 4_000, 4_000, receive_timeout_ms);
    }

    let port = if comps.nPort == 0 { 443 } else { comps.nPort };
    let connect = HandleGuard(unsafe {
        WinHttpConnect(session.0, PCWSTR(host_wide.as_ptr()), port, 0)
    });
    if connect.0.is_null() {
        return Err("WinHttpConnect failed".into());
    }

    let verb = to_wide("GET");
    let request = HandleGuard(unsafe {
        WinHttpOpenRequest(
            connect.0,
            PCWSTR(verb.as_ptr()),
            PCWSTR(path_wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    });
    if request.0.is_null() {
        return Err("WinHttpOpenRequest failed".into());
    }

    unsafe {
        WinHttpSendRequest(request.0, None, None, 0, 0, 0)
            .map_err(|e| format!("Network request failed: {e}"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|e| format!("Failed to receive server response: {e}"))?;
    }

    let mut status_code: u32 = 0;
    let mut status_size = std::mem::size_of::<u32>() as u32;
    unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut _),
            &mut status_size,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("Failed reading HTTP status: {e}"))?;
    }
    if !(200..300).contains(&status_code) {
        return Err(format!("Server returned HTTP {status_code}"));
    }

    let mut len_buf = [0u16; 32];
    let mut len_bytes = (len_buf.len() * 2) as u32;
    let content_length = unsafe {
        if WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_CONTENT_LENGTH,
            PCWSTR::null(),
            Some(len_buf.as_mut_ptr() as *mut _),
            &mut len_bytes,
            std::ptr::null_mut(),
        )
        .is_ok()
        {
            let chars = (len_bytes as usize) / 2;
            String::from_utf16_lossy(&len_buf[..chars])
                .trim_matches('\0')
                .trim()
                .parse::<u64>()
                .ok()
        } else {
            None
        }
    };

    if let Some(total) = content_length {
        if total > max_bytes {
            return Err(format!("Download exceeds safety limit ({total} bytes)"));
        }
    }

    let mut total_read: u64 = 0;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let mut avail: u32 = 0;
        unsafe {
            WinHttpQueryDataAvailable(request.0, &mut avail)
                .map_err(|e| format!("WinHttpQueryDataAvailable failed: {e}"))?;
        }
        if avail == 0 {
            break;
        }
        let to_read = (avail as usize).min(buf.len()) as u32;
        let mut got: u32 = 0;
        unsafe {
            WinHttpReadData(request.0, buf.as_mut_ptr() as *mut _, to_read, &mut got)
                .map_err(|e| format!("WinHttpReadData failed: {e}"))?;
        }
        if got == 0 {
            break;
        }
        total_read += got as u64;
        if total_read > max_bytes {
            return Err("Downloaded payload exceeded safety size limit".into());
        }
        on_chunk(&buf[..got as usize], content_length)?;
    }

    Ok(())
}

#[cfg(not(windows))]
fn winhttp_download<F>(
    _url: &str,
    _max_bytes: u64,
    _receive_timeout_ms: i32,
    _on_chunk: F,
) -> Result<(), String>
where
    F: FnMut(&[u8], Option<u64>) -> Result<(), String>,
{
    Err("WinHTTP updater is Windows-only".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_major_minor_patch_and_prefix() {
        assert!(is_newer_version("0.1.0", "0.2.0"));
        assert!(is_newer_version("0.1.0", "v0.1.1"));
        assert!(is_newer_version("0.1.2", "0.1.10"));
        assert!(is_newer_version("0.9.9", "1.0.0"));
        assert!(!is_newer_version("0.1.0", "0.1.0"));
        assert!(!is_newer_version("0.2.0", "0.1.9"));
        assert!(!is_newer_version("0.1.0", "not-a-version"));
    }

    #[test]
    fn manifest_validation_enforces_https_and_sha256() {
        let valid_hash = sha256_bytes_hex(b"piratecam-test-payload");
        let ok_json = format!(
            r#"{{
                "version": "0.2.0",
                "release_date": "2026-12-01",
                "installer_url": "https://piratecam.web.id/downloads/PirateCam-Setup-x64.exe",
                "installer_sha256": "{valid_hash}",
                "portable_url": "https://piratecam.web.id/downloads/PirateCam-Portable-x64.zip",
                "notes": "Performance improvements"
            }}"#
        );
        let parsed = parse_manifest_json(ok_json.as_bytes()).expect("valid manifest must parse");
        assert_eq!(parsed.version, "0.2.0");
        assert!(verify_sha256_match(
            &parsed.installer_sha256,
            &valid_hash.to_uppercase()
        ));
        assert!(!verify_sha256_match(
            &parsed.installer_sha256,
            &sha256_bytes_hex(b"tampered")
        ));

        let http_json = ok_json.replace("https://", "http://");
        assert!(parse_manifest_json(http_json.as_bytes()).is_err());

        let bad_sha = ok_json.replace(&valid_hash, "short-hash");
        assert!(parse_manifest_json(bad_sha.as_bytes()).is_err());
    }
}
