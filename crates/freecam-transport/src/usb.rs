use std::path::PathBuf;
use std::process::Command;

use crate::TransportError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdbDevice {
    pub serial: String,
    pub state: String,
    pub model: String,
    pub product: String,
}

/// Locate `adb` binary automatically from PATH or standard Android SDK locations.
pub fn find_adb_binary() -> Option<PathBuf> {
    // 1. Check PATH via direct lookup
    let exe_name = if cfg!(windows) { "adb.exe" } else { "adb" };
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    // 2. Check ANDROID_HOME / ANDROID_SDK_ROOT
    for env_key in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Ok(sdk) = std::env::var(env_key) {
            let candidate = PathBuf::from(sdk).join("platform-tools").join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    // 3. Windows default Android Studio SDK location: %LOCALAPPDATA%\Android\Sdk\platform-tools\adb.exe
    if cfg!(windows) {
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            let candidate = PathBuf::from(local_app_data)
                .join("Android")
                .join("Sdk")
                .join("platform-tools")
                .join("adb.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        let fallback = PathBuf::from(r"C:\Android\platform-tools\adb.exe");
        if fallback.is_file() {
            return Some(fallback);
        }
    }

    None
}

/// Query connected Android devices over USB via `adb devices -l`.
pub fn list_adb_devices() -> Result<Vec<AdbDevice>, TransportError> {
    let adb = find_adb_binary().ok_or_else(|| {
        TransportError::Adb(
            "adb.exe not found in PATH or %LOCALAPPDATA%\\Android\\Sdk\\platform-tools".into(),
        )
    })?;

    let mut cmd = Command::new(&adb);
    cmd.args(["devices", "-l"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = cmd
        .output()
        .map_err(|e| TransportError::Adb(format!("Failed to run adb: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(TransportError::Adb(format!("adb devices failed: {stderr}")));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut devices = Vec::new();
    for line in stdout.lines().skip(1) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('*') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(serial) = parts.next() else { continue };
        let Some(state) = parts.next() else { continue };

        let mut model = String::new();
        let mut product = String::new();
        for kv in parts {
            if let Some(val) = kv.strip_prefix("model:") {
                model = val.replace('_', " ");
            } else if let Some(val) = kv.strip_prefix("product:") {
                product = val.to_string();
            }
        }
        if model.is_empty() {
            model = serial.to_string();
        }
        devices.push(AdbDevice {
            serial: serial.to_string(),
            state: state.to_string(),
            model,
            product,
        });
    }
    Ok(devices)
}

/// Forward local Desktop TCP port over USB directly to the FreeCamHD Android server port.
pub fn setup_adb_forward(
    serial: &str,
    local_port: u16,
    remote_port: u16,
) -> Result<(), TransportError> {
    let adb = find_adb_binary()
        .ok_or_else(|| TransportError::Adb("adb binary not found".into()))?;

    let mut cmd = Command::new(&adb);
    cmd.args([
        "-s",
        serial,
        "forward",
        &format!("tcp:{local_port}"),
        &format!("tcp:{remote_port}"),
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = cmd
        .output()
        .map_err(|e| TransportError::Adb(format!("adb forward failed: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(TransportError::Adb(format!(
            "adb forward failed ({serial}): {stderr}"
        )));
    }
    Ok(())
}

/// Remove a previously created ADB port forward.
pub fn remove_adb_forward(serial: &str, local_port: u16) {
    if let Some(adb) = find_adb_binary() {
        let mut cmd = Command::new(adb);
        cmd.args(["-s", serial, "forward", "--remove", &format!("tcp:{local_port}")]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let _ = cmd.output();
    }
}
