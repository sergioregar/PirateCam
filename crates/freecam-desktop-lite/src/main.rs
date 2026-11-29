#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio_output;
mod session;
mod simulator;
mod video_decoder;
#[cfg(windows)]
mod win32_ui;

const SINGLE_INSTANCE_MUTEX: &str = "Local\\PirateCam_SingleInstance_Mutex";

#[cfg(windows)]
struct SingleInstanceGuard(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(windows)]
fn acquire_single_instance(mutex_name: &str) -> Option<SingleInstanceGuard> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows_core::PCWSTR;

    let wide: Vec<u16> = OsStr::new(mutex_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let Ok(handle) = CreateMutexW(None, false, PCWSTR(wide.as_ptr())) else {
            return None;
        };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            return None;
        }
        Some(SingleInstanceGuard(handle))
    }
}

#[cfg(windows)]
fn focus_existing_window() {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
    };
    use windows_core::PCWSTR;

    for title in ["PirateCam Lite", "PirateCam"] {
        let wide: Vec<u16> = OsStr::new(title)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            if let Ok(hwnd) = FindWindowW(PCWSTR::null(), PCWSTR(wide.as_ptr())) {
                if !hwnd.0.is_null() {
                    if IsIconic(hwnd).as_bool() {
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                    }
                    let _ = SetForegroundWindow(hwnd);
                    return;
                }
            }
        }
    }
}

fn main() {
    #[cfg(windows)]
    let _single_instance = match acquire_single_instance(SINGLE_INSTANCE_MUTEX) {
        Some(guard) => guard,
        None => {
            focus_existing_window();
            return;
        }
    };

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "freecam_desktop_lite=info,freecam_transport=info".into()),
        )
        .init();

    #[cfg(windows)]
    win32_ui::run_win32_app();

    #[cfg(not(windows))]
    eprintln!("PirateCam Lite native Win32 UI requires Windows.");
}

#[cfg(all(test, windows))]
mod tests {
    use super::acquire_single_instance;

    #[test]
    fn single_instance_mutex_blocks_duplicate_launch() {
        let name = format!("Local\\PirateCamLite_Test_Mutex_{}", std::process::id());
        let first = acquire_single_instance(&name);
        assert!(first.is_some(), "first instance should acquire mutex");
        assert!(
            acquire_single_instance(&name).is_none(),
            "second instance must be blocked while first is running"
        );
        drop(first);
        assert!(
            acquire_single_instance(&name).is_some(),
            "mutex should be acquirable again after first exits"
        );
    }
}
