#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio_output;
mod profiles;
mod session;
mod simulator;
mod tray;
mod ui;
mod ui_widgets;
mod updater;
mod video_decoder;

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
        FindWindowW, IsIconic, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
    };
    use windows_core::PCWSTR;

    for title in ["PirateCam", "PirateCam Lite"] {
        let wide: Vec<u16> = OsStr::new(title)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            if let Ok(hwnd) = FindWindowW(PCWSTR::null(), PCWSTR(wide.as_ptr())) {
                if !hwnd.0.is_null() {
                    let _ = ShowWindow(hwnd, SW_SHOW);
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

fn main() -> eframe::Result<()> {
    #[cfg(windows)]
    let _single_instance = match acquire_single_instance(SINGLE_INSTANCE_MUTEX) {
        Some(guard) => guard,
        None => {
            focus_existing_window();
            return Ok(());
        }
    };

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "freecam_desktop=info,freecam_transport=info".into()),
        )
        .init();

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("PirateCam")
        .with_decorations(false)
        .with_resizable(true)
        .with_inner_size([1280.0, 740.0])
        .with_min_inner_size([880.0, 540.0]);

    if let Some((rgba, width, height)) = ui::decode_piratecam_logo_rgba(64) {
        viewport = viewport.with_icon(std::sync::Arc::new(egui::IconData {
            rgba,
            width,
            height,
        }));
    }

    let native_options = eframe::NativeOptions {
        viewport,
        depth_buffer: 0,
        stencil_buffer: 0,
        multisampling: 0,
        ..Default::default()
    };

    eframe::run_native(
        "PirateCam",
        native_options,
        Box::new(|cc| Ok(Box::new(ui::FreeCamDesktopApp::new(cc)))),
    )
}

#[cfg(all(test, windows))]
mod tests {
    use super::acquire_single_instance;

    #[test]
    fn single_instance_mutex_blocks_duplicate_launch() {
        let name = format!("Local\\PirateCam_Test_Mutex_{}", std::process::id());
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
