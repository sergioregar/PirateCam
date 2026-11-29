#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use flate2::read::ZlibDecoder;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

const APP_NAME: &str = "PirateCam";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const APP_PUBLISHER: &str = "PirateCam";
const APP_URL: &str = "https://piratecam.web.id";
const DEFAULT_INSTALL_DIR: &str = r"C:\Program Files\PirateCam";
const UNINSTALL_REG_SUBKEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\PirateCam";

const PAYLOAD_EXE_ZLIB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/piratecam_exe.zlib"));
const PAYLOAD_VCAM_ZLIB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/freecam_vcam_dll.zlib"));
const PAYLOAD_ICO_ZLIB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/piratecam_logo_ico.zlib"));

fn decompress_zlib(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut decoder = ZlibDecoder::new(data);
    let mut out = Vec::new();
    decoder
        .read_to_end(&mut out)
        .map_err(|e| format!("Failed to decompress payload: {e}"))?;
    Ok(out)
}

fn verify_embedded_payloads() -> Result<(usize, usize, usize), String> {
    let exe = decompress_zlib(PAYLOAD_EXE_ZLIB)?;
    let dll = decompress_zlib(PAYLOAD_VCAM_ZLIB)?;
    let ico = decompress_zlib(PAYLOAD_ICO_ZLIB)?;
    if exe.len() < 2 || &exe[..2] != b"MZ" {
        return Err("Embedded PirateCam.exe is not a valid PE executable".into());
    }
    if dll.len() < 2 || &dll[..2] != b"MZ" {
        return Err("Embedded freecam_vcam.dll is not a valid PE DLL".into());
    }
    if ico.len() < 4 || ico[0] != 0 || ico[1] != 0 || ico[2] != 1 || ico[3] != 0 {
        return Err("Embedded piratecam_logo.ico is not a valid ICO file".into());
    }
    Ok((exe.len(), dll.len(), ico.len()))
}

fn normalize_selected_install_dir(selected: &Path) -> PathBuf {
    let already_named = selected
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(APP_NAME));
    if already_named {
        selected.to_path_buf()
    } else {
        selected.join(APP_NAME)
    }
}

fn should_run_uninstall_mode(exe_path: Option<&Path>, args: &[String]) -> bool {
    if args
        .iter()
        .any(|a| a.eq_ignore_ascii_case("--uninstall") || a.eq_ignore_ascii_case("/uninstall"))
    {
        return true;
    }
    if args.iter().any(|a| a.eq_ignore_ascii_case("--install")) {
        return false;
    }
    exe_path
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.to_ascii_lowercase().contains("uninstall"))
}

fn files_to_remove_on_uninstall(remove_virtual_camera: bool) -> &'static [&'static str] {
    if remove_virtual_camera {
        &["PirateCam.exe", "freecam_vcam.dll", "piratecam_logo.ico"]
    } else {
        &["PirateCam.exe", "piratecam_logo.ico"]
    }
}

fn build_self_cleanup_raw_arg(target_self: &Path, install_dir: &Path, remove_virtual_camera: bool) -> String {
    if remove_virtual_camera {
        // Use ping instead of timeout (timeout exits immediately without a console under CREATE_NO_WINDOW).
        // Only remove install_dir if empty (safe if user installed into a shared folder).
        format!(
            "/C \"ping -n 3 127.0.0.1 >nul & del /f /q \"{}\" >nul 2>&1 & rmdir \"{}\" >nul 2>&1\"",
            target_self.display(),
            install_dir.display()
        )
    } else {
        // Keep install_dir & freecam_vcam.dll untouched; delete only the uninstaller binary.
        format!(
            "/C \"ping -n 3 127.0.0.1 >nul & del /f /q \"{}\" >nul 2>&1\"",
            target_self.display()
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppMode {
    Install,
    Uninstall,
}

#[derive(Clone, Debug)]
struct InstallOptions {
    install_dir: PathBuf,
    desktop_shortcut: bool,
    start_menu_shortcut: bool,
    launch_after: bool,
}

impl Default for InstallOptions {
    fn default() -> Self {
        Self {
            install_dir: PathBuf::from(DEFAULT_INSTALL_DIR),
            desktop_shortcut: true,
            start_menu_shortcut: true,
            launch_after: true,
        }
    }
}

#[derive(Clone, Debug)]
struct UninstallOptions {
    install_dir: PathBuf,
    remove_virtual_camera: bool,
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreatePen,
        CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_LEFT, DT_SINGLELINE,
        DT_VCENTER, DeleteObject, DrawTextW, EndPaint, FF_SWISS, FillRect,
        GetStockObject, HBRUSH, HFONT, InvalidateRect, LineTo, MoveToEx, NULL_BRUSH,
        OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, RoundRect, ScreenToClient, SelectObject,
        SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
    };
    use windows::Win32::Storage::FileSystem::{MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize, IPersistFile,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CLASSES_ROOT, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_DWORD,
        REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW,
        RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };
    use windows::Win32::UI::Controls::{
        DRAWITEMSTRUCT, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx,
        WM_MOUSELEAVE,
    };
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        EnableWindow, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
    };
    use windows::Win32::UI::Shell::{
        FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellLinkW,
        SIGDN_FILESYSPATH, ShellLink,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        BS_OWNERDRAW, CS_DROPSHADOW, CreateWindowExW, DI_NORMAL, DefWindowProcW, DestroyIcon,
        DestroyWindow, DispatchMessageW, DrawIconEx, ES_AUTOHSCROLL, ES_READONLY, GWLP_USERDATA,
        GetClientRect, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GetWindowTextLengthW,
        GetWindowTextW, HICON, HMENU, HTCAPTION, HTCLIENT, IDC_ARROW, IMAGE_ICON, LR_DEFAULTSIZE,
        LR_SHARED, LoadCursorW, LoadImageW, MB_ICONERROR, MB_OK, MSG, PostMessageW,
        PostQuitMessage, RegisterClassExW, SM_CXSCREEN, SM_CYSCREEN, SW_MINIMIZE, SW_SHOW,
        SWP_NOZORDER, SendMessageW, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
        TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_COMMAND, WM_CREATE,
        WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DRAWITEM, WM_LBUTTONUP, WM_MOUSEMOVE,
        WM_NCHITTEST, WM_PAINT, WM_SETFONT, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN,
        WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
    };
    use windows_core::{Interface, PCWSTR};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    const ID_EDIT_DIR: usize = 101;
    const ID_BTN_BROWSE: usize = 102;
    const ID_CHK_DESKTOP: usize = 103;
    const ID_CHK_STARTMENU: usize = 104;
    const ID_CHK_LAUNCH: usize = 105;
    const ID_CHK_REMOVE_VCAM: usize = 106;
    const ID_STATUS: usize = 107;
    const ID_BTN_INSTALL: usize = 108;
    const ID_BTN_CANCEL: usize = 109;
    const ID_LBL_SUBHINT: usize = 110;

    const WM_APP_PROGRESS: u32 = WM_APP + 1;
    const WM_APP_DONE: u32 = WM_APP + 2;

    // BGR colors (Win32 COLORREF is 0x00BBGGRR)
    const COL_BG: u32 = 0x0018_1414; // #141418
    const COL_SURFACE: u32 = 0x0026_2020; // #202026
    const COL_SURFACE_PRESSED: u32 = 0x0033_2B2B; // #2B2B33
    const COL_TRACK: u32 = 0x002E_2727; // #27272E
    const COL_BORDER: u32 = 0x0048_3F3F; // #3F3F48
    const COL_ACCENT: u32 = 0x0023_23D9; // #D92323
    const COL_ACCENT_DARK: u32 = 0x001C_1CB8; // #B81C1C
    const COL_TEXT: u32 = 0x00FF_FFFF; // #FFFFFF
    const COL_SUBTEXT: u32 = 0x00D8_D4D4; // #D4D4D8
    const COL_MUTED: u32 = 0x00AD_A6A6; // #A6A6AD
    const COL_GREEN: u32 = 0x006B_D634; // #34D66B

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn to_wide_chars(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().collect()
    }

    fn show_msg(
        hwnd: HWND,
        title: &str,
        body: &str,
        flags: windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_STYLE,
    ) -> windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_RESULT {
        let t = to_wide(title);
        let b = to_wide(body);
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::MessageBoxW(
                hwnd,
                PCWSTR(b.as_ptr()),
                PCWSTR(t.as_ptr()),
                flags,
            )
        }
    }

    fn pick_install_folder(owner: HWND) -> Option<PathBuf> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let did_init = hr.is_ok();
            let chosen = (|| -> Option<PathBuf> {
                let dialog: IFileOpenDialog =
                    CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
                let opts = dialog.GetOptions().ok()?;
                dialog
                    .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)
                    .ok()?;
                let w_title = to_wide("Select PirateCam Install Folder");
                let _ = dialog.SetTitle(PCWSTR(w_title.as_ptr()));
                if dialog.Show(owner).is_err() {
                    return None;
                }
                let item = dialog.GetResult().ok()?;
                let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
                let path_str = pwstr.to_string().ok();
                CoTaskMemFree(Some(pwstr.0 as *const _));
                path_str.map(|s| normalize_selected_install_dir(Path::new(&s)))
            })();
            if did_init {
                CoUninitialize();
            }
            chosen
        }
    }

    fn stop_running_piratecam() {
        let _ = Command::new("taskkill")
            .args(["/F", "/IM", "PirateCam.exe"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        std::thread::sleep(std::time::Duration::from_millis(250));
    }

    fn write_file_safe(path: &Path, bytes: &[u8]) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;
        }
        match std::fs::write(path, bytes) {
            Ok(()) => Ok(()),
            Err(first_err) => {
                let old_name = format!(
                    "{}.old.{}",
                    path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
                    std::process::id()
                );
                let backup = path.with_file_name(old_name);
                if std::fs::rename(path, &backup).is_ok() {
                    let w_bak = to_wide(&backup.to_string_lossy());
                    unsafe {
                        let _ = MoveFileExW(
                            PCWSTR(w_bak.as_ptr()),
                            PCWSTR::null(),
                            MOVEFILE_DELAY_UNTIL_REBOOT,
                        );
                    }
                    std::fs::write(path, bytes).map_err(|e| {
                        format!(
                            "Failed to write {} after moving locked copy: {e}",
                            path.display()
                        )
                    })
                } else {
                    Err(format!("Failed to write {}: {first_err}", path.display()))
                }
            }
        }
    }

    fn run_regsvr32(dll_path: &Path, unregister: bool) -> Result<(), String> {
        let mut cmd = Command::new("regsvr32.exe");
        if unregister {
            cmd.arg("/u");
        }
        cmd.arg("/s").arg(dll_path);
        cmd.creation_flags(CREATE_NO_WINDOW);
        let status = cmd
            .status()
            .map_err(|e| format!("Failed to launch regsvr32.exe: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("regsvr32.exe exited with code {:?}", status.code()))
        }
    }

    fn create_shortcut(
        lnk_path: &Path,
        target: &Path,
        args: &str,
        work_dir: &Path,
        icon_path: &Path,
        description: &str,
    ) -> Result<(), String> {
        if let Some(parent) = lnk_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create shortcut folder: {e}"))?;
        }
        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let did_init = hr.is_ok();
            let result = (|| -> Result<(), String> {
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("CoCreateInstance(ShellLink) failed: {e}"))?;
                let w_target = to_wide(&target.to_string_lossy());
                let w_args = to_wide(args);
                let w_dir = to_wide(&work_dir.to_string_lossy());
                let w_icon = to_wide(&icon_path.to_string_lossy());
                let w_desc = to_wide(description);
                let w_lnk = to_wide(&lnk_path.to_string_lossy());

                link.SetPath(PCWSTR(w_target.as_ptr()))
                    .map_err(|e| format!("SetPath failed: {e}"))?;
                if !args.is_empty() {
                    link.SetArguments(PCWSTR(w_args.as_ptr()))
                        .map_err(|e| format!("SetArguments failed: {e}"))?;
                }
                link.SetWorkingDirectory(PCWSTR(w_dir.as_ptr()))
                    .map_err(|e| format!("SetWorkingDirectory failed: {e}"))?;
                link.SetIconLocation(PCWSTR(w_icon.as_ptr()), 0)
                    .map_err(|e| format!("SetIconLocation failed: {e}"))?;
                link.SetDescription(PCWSTR(w_desc.as_ptr()))
                    .map_err(|e| format!("SetDescription failed: {e}"))?;

                let persist: IPersistFile = link
                    .cast()
                    .map_err(|e| format!("QueryInterface(IPersistFile) failed: {e}"))?;
                persist
                    .Save(PCWSTR(w_lnk.as_ptr()), true)
                    .map_err(|e| format!("IPersistFile::Save failed: {e}"))?;
                Ok(())
            })();
            if did_init {
                CoUninitialize();
            }
            result
        }
    }

    fn desktop_shortcut_path() -> Option<PathBuf> {
        std::env::var_os("PUBLIC")
            .map(|p| PathBuf::from(p).join("Desktop").join("PirateCam.lnk"))
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .map(|p| PathBuf::from(p).join("Desktop").join("PirateCam.lnk"))
            })
    }

    fn start_menu_folder() -> Option<PathBuf> {
        std::env::var_os("ProgramData").map(|p| {
            PathBuf::from(p)
                .join(r"Microsoft\Windows\Start Menu\Programs")
                .join(APP_NAME)
        })
    }

    fn write_uninstall_registry(install_dir: &Path, total_bytes: usize) -> Result<(), String> {
        let subkey = to_wide(UNINSTALL_REG_SUBKEY);
        let exe_path = install_dir.join("PirateCam.exe");
        let uninst_path = install_dir.join("Uninstall-PirateCam.exe");
        let uninst_cmd = format!("\"{}\" --uninstall", uninst_path.display());
        let estimated_kb = ((total_bytes / 1024).max(1)) as u32;

        unsafe {
            let mut hkey = windows::Win32::System::Registry::HKEY::default();
            let status = RegCreateKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(subkey.as_ptr()),
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut hkey,
                None,
            );
            if status.is_err() {
                return Err(format!("RegCreateKeyExW failed: {:?}", status));
            }

            let set_sz = |name: &str, value: &str| -> Result<(), String> {
                let wn = to_wide(name);
                let wv = to_wide(value);
                let bytes = std::slice::from_raw_parts(wv.as_ptr() as *const u8, wv.len() * 2);
                let st = RegSetValueExW(hkey, PCWSTR(wn.as_ptr()), 0, REG_SZ, Some(bytes));
                if st.is_err() {
                    return Err(format!("RegSetValueExW({name}) failed: {:?}", st));
                }
                Ok(())
            };

            let set_dword = |name: &str, val: u32| -> Result<(), String> {
                let wn = to_wide(name);
                let bytes = val.to_le_bytes();
                let st = RegSetValueExW(hkey, PCWSTR(wn.as_ptr()), 0, REG_DWORD, Some(&bytes));
                if st.is_err() {
                    return Err(format!("RegSetValueExW({name}) failed: {:?}", st));
                }
                Ok(())
            };

            let res = (|| {
                set_sz("DisplayName", APP_NAME)?;
                set_sz("DisplayVersion", APP_VERSION)?;
                set_sz("Publisher", APP_PUBLISHER)?;
                set_sz("URLInfoAbout", APP_URL)?;
                set_sz("DisplayIcon", &exe_path.to_string_lossy())?;
                set_sz("InstallLocation", &install_dir.to_string_lossy())?;
                set_sz("UninstallString", &uninst_cmd)?;
                set_dword("EstimatedSize", estimated_kb)?;
                set_dword("NoModify", 1)?;
                set_dword("NoRepair", 1)?;
                Ok(())
            })();

            let _ = RegCloseKey(hkey);
            res
        }
    }

    fn delete_uninstall_registry() {
        let subkey = to_wide(UNINSTALL_REG_SUBKEY);
        unsafe {
            let _ = RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(subkey.as_ptr()));
        }
    }

    fn launch_unelevated(exe_path: &Path) {
        let _ = Command::new("explorer.exe").arg(exe_path).spawn();
    }

    pub fn perform_install<F>(opts: &InstallOptions, mut on_progress: F) -> Result<(), String>
    where
        F: FnMut(u32, &str),
    {
        on_progress(8, "Checking running processes...");
        stop_running_piratecam();

        std::fs::create_dir_all(&opts.install_dir).map_err(|e| {
            format!(
                "Cannot create install directory {}: {e}",
                opts.install_dir.display()
            )
        })?;

        on_progress(22, "Extracting PirateCam.exe...");
        let exe_bytes = decompress_zlib(PAYLOAD_EXE_ZLIB)?;
        let exe_path = opts.install_dir.join("PirateCam.exe");
        write_file_safe(&exe_path, &exe_bytes)?;

        on_progress(48, "Extracting PirateCam Virtual Camera driver...");
        let dll_bytes = decompress_zlib(PAYLOAD_VCAM_ZLIB)?;
        let dll_path = opts.install_dir.join("freecam_vcam.dll");
        write_file_safe(&dll_path, &dll_bytes)?;

        on_progress(60, "Extracting application icon & uninstaller...");
        let ico_bytes = decompress_zlib(PAYLOAD_ICO_ZLIB)?;
        let ico_path = opts.install_dir.join("piratecam_logo.ico");
        write_file_safe(&ico_path, &ico_bytes)?;

        let uninst_path = opts.install_dir.join("Uninstall-PirateCam.exe");
        if let Ok(self_exe) = std::env::current_exe() {
            if self_exe != uninst_path {
                if let Ok(self_bytes) = std::fs::read(&self_exe) {
                    let _ = write_file_safe(&uninst_path, &self_bytes);
                }
            }
        }

        // Always register the DirectShow Virtual Camera as part of installation
        on_progress(75, "Registering PirateCam Virtual Camera (DirectShow)...");
        run_regsvr32(&dll_path, false)?;

        if opts.desktop_shortcut {
            on_progress(84, "Creating Desktop shortcut...");
            if let Some(lnk) = desktop_shortcut_path() {
                create_shortcut(
                    &lnk,
                    &exe_path,
                    "",
                    &opts.install_dir,
                    &ico_path,
                    "PirateCam Virtual Webcam Studio",
                )?;
            }
        }

        if opts.start_menu_shortcut {
            on_progress(90, "Creating Start Menu shortcuts...");
            if let Some(folder) = start_menu_folder() {
                create_shortcut(
                    &folder.join("PirateCam.lnk"),
                    &exe_path,
                    "",
                    &opts.install_dir,
                    &ico_path,
                    "PirateCam Virtual Webcam Studio",
                )?;
                create_shortcut(
                    &folder.join("Uninstall PirateCam.lnk"),
                    &uninst_path,
                    "--uninstall",
                    &opts.install_dir,
                    &ico_path,
                    "Uninstall PirateCam",
                )?;
            }
        }

        on_progress(95, "Registering Windows Apps & Features entry...");
        let total_size = exe_bytes.len() + dll_bytes.len() + ico_bytes.len();
        write_uninstall_registry(&opts.install_dir, total_size)?;

        on_progress(100, "Installation complete! PirateCam Virtual Camera is ready.");
        Ok(())
    }

    fn read_installed_location_from_registry() -> Option<PathBuf> {
        let subkey = to_wide(UNINSTALL_REG_SUBKEY);
        let val_name = to_wide("InstallLocation");
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(subkey.as_ptr()),
                0,
                KEY_READ,
                &mut hkey,
            )
            .is_err()
            {
                return None;
            }
            let mut buf = [0u8; 2048];
            let mut len = buf.len() as u32;
            let q = RegQueryValueExW(
                hkey,
                PCWSTR(val_name.as_ptr()),
                None,
                None,
                Some(buf.as_mut_ptr()),
                Some(&mut len),
            );
            let _ = RegCloseKey(hkey);
            if q.is_err() || len < 2 {
                return None;
            }
            let words: Vec<u16> = buf[..((len as usize / 2) * 2)]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .take_while(|&w| w != 0)
                .collect();
            let s = String::from_utf16_lossy(&words);
            if s.trim().is_empty() {
                None
            } else {
                Some(PathBuf::from(s.trim()))
            }
        }
    }

    fn detect_installed_dir() -> PathBuf {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()));
        if let Some(ref d) = exe_dir {
            if d.join("PirateCam.exe").exists() || d.join("freecam_vcam.dll").exists() {
                return d.clone();
            }
        }
        if let Some(reg_dir) = read_installed_location_from_registry() {
            if reg_dir.exists() {
                return reg_dir;
            }
        }
        exe_dir.unwrap_or_else(|| PathBuf::from(DEFAULT_INSTALL_DIR))
    }

    fn cleanup_vcam_registry_fallback() {
        for subkey in [
            r"CLSID\{F4EEC44D-81A2-4C9B-B771-465245454341}",
            r"CLSID\{860BB310-5D01-11d0-BD3B-00A0C911CE86}\Instance\PirateCam",
            r"CLSID\{860BB310-5D01-11d0-BD3B-00A0C911CE86}\Instance\PirateCam Virtual Camera",
            r"CLSID\{860BB310-5D01-11d0-BD3B-00A0C911CE86}\Instance\FreeCamHD Virtual Camera",
        ] {
            let w = to_wide(subkey);
            unsafe {
                let _ = RegDeleteTreeW(HKEY_CLASSES_ROOT, PCWSTR(w.as_ptr()));
            }
        }
    }

    fn spawn_self_cleanup(install_dir: &Path, remove_virtual_camera: bool) {
        let self_exe = std::env::current_exe().ok();
        let uninst_in_dir = install_dir.join("Uninstall-PirateCam.exe");
        let target_self = self_exe
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.to_ascii_lowercase().contains("uninstall"))
            })
            .unwrap_or(uninst_in_dir);

        let raw = build_self_cleanup_raw_arg(&target_self, install_dir, remove_virtual_camera);
        let _ = Command::new("cmd.exe")
            .raw_arg(raw)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }

    pub fn perform_uninstall_with_progress<F>(
        opts: &UninstallOptions,
        mut on_progress: F,
    ) -> Result<(), String>
    where
        F: FnMut(u32, &str),
    {
        let install_dir = &opts.install_dir;
        on_progress(12, "Stopping running PirateCam processes...");
        stop_running_piratecam();

        let dll_path = install_dir.join("freecam_vcam.dll");
        if opts.remove_virtual_camera {
            on_progress(32, "Unregistering PirateCam Virtual Camera (DirectShow)...");
            if dll_path.exists() {
                let _ = run_regsvr32(&dll_path, true);
            }
            cleanup_vcam_registry_fallback();
        } else {
            on_progress(32, "Keeping PirateCam Virtual Camera driver installed...");
        }

        on_progress(52, "Removing Desktop & Start Menu shortcuts...");
        if let Some(p) = std::env::var_os("PUBLIC") {
            let _ = std::fs::remove_file(PathBuf::from(p).join("Desktop").join("PirateCam.lnk"));
        }
        if let Some(p) = std::env::var_os("USERPROFILE") {
            let _ = std::fs::remove_file(PathBuf::from(p).join("Desktop").join("PirateCam.lnk"));
        }
        if let Some(folder) = start_menu_folder() {
            let _ = std::fs::remove_dir_all(folder);
        }

        on_progress(68, "Removing Windows Apps & Features entry...");
        delete_uninstall_registry();

        on_progress(82, "Removing PirateCam application files...");
        for name in files_to_remove_on_uninstall(opts.remove_virtual_camera) {
            let p = install_dir.join(name);
            if p.exists() && std::fs::remove_file(&p).is_err() {
                let wp = to_wide(&p.to_string_lossy());
                unsafe {
                    let _ = MoveFileExW(
                        PCWSTR(wp.as_ptr()),
                        PCWSTR::null(),
                        MOVEFILE_DELAY_UNTIL_REBOOT,
                    );
                }
            }
        }
        // Clean up any stale rename-before-copy backup files (.old.*) in install_dir
        if let Ok(entries) = std::fs::read_dir(install_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if name_str.contains(".old.") {
                    let p = entry.path();
                    if std::fs::remove_file(&p).is_err() {
                        let wp = to_wide(&p.to_string_lossy());
                        unsafe {
                            let _ = MoveFileExW(
                                PCWSTR(wp.as_ptr()),
                                PCWSTR::null(),
                                MOVEFILE_DELAY_UNTIL_REBOOT,
                            );
                        }
                    }
                }
            }
        }

        if opts.remove_virtual_camera {
            on_progress(
                100,
                "Uninstall complete! PirateCam & Virtual Camera removed.",
            );
        } else {
            on_progress(
                100,
                "Uninstall complete! PirateCam removed (Virtual Camera kept).",
            );
        }
        Ok(())
    }

    static ACTIVE_APP_MODE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

    struct UiState {
        mode: AppMode,
        dpi: u32,
        h_bg_brush: HBRUSH,
        h_surface_brush: HBRUSH,
        h_title_font: HFONT,
        h_sub_font: HFONT,
        h_body_font: HFONT,
        h_btn_font: HFONT,
        h_icon: HICON,
        hwnd_dir: HWND,
        hwnd_btn_browse: HWND,
        hwnd_desktop: HWND,
        hwnd_startmenu: HWND,
        hwnd_launch: HWND,
        hwnd_remove_vcam: HWND,
        hwnd_subhint: HWND,
        hwnd_status: HWND,
        hwnd_btn_install: HWND,
        hwnd_btn_cancel: HWND,
        chk_desktop: AtomicBool,
        chk_startmenu: AtomicBool,
        chk_launch: AtomicBool,
        chk_remove_vcam: AtomicBool,
        progress_pct: AtomicU32,
        hover_caption: AtomicU32, // 0 = none, 1 = minimize, 2 = close
        installing: AtomicBool,
        finished: AtomicBool,
        status_text: Arc<Mutex<String>>,
        error_text: Arc<Mutex<Option<String>>>,
        installed_exe: Arc<Mutex<Option<PathBuf>>>,
        uninstall_dir: PathBuf,
        pending_self_cleanup: Arc<Mutex<Option<(PathBuf, bool)>>>,
        launch_requested: AtomicBool,
    }

    impl UiState {
        fn s(&self, px: i32) -> i32 {
            (px * self.dpi as i32 + 48) / 96
        }

        fn caption_rects(&self, hwnd: HWND) -> (RECT, RECT) {
            let mut client = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut client);
            }
            let btn_w = self.s(44);
            let btn_h = self.s(34);
            let right = client.right - 1;
            let close_rc = RECT {
                left: right - btn_w,
                top: 1,
                right,
                bottom: 1 + btn_h,
            };
            let min_rc = RECT {
                left: close_rc.left - btn_w,
                top: 1,
                right: close_rc.left,
                bottom: 1 + btn_h,
            };
            (min_rc, close_rc)
        }
    }

    fn pt_in_rect(rc: &RECT, x: i32, y: i32) -> bool {
        x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
    }

    fn make_font(dpi: u32, pt: i32, weight: i32, italic: bool) -> HFONT {
        let height = -((pt * dpi as i32) / 72);
        let face = to_wide("Segoe UI");
        unsafe {
            CreateFontW(
                height,
                0,
                0,
                0,
                weight,
                u32::from(italic),
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                OUT_DEFAULT_PRECIS.0 as u32,
                CLIP_DEFAULT_PRECIS.0 as u32,
                CLEARTYPE_QUALITY.0 as u32,
                (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                PCWSTR(face.as_ptr()),
            )
        }
    }

    fn read_window_text(hwnd: HWND) -> String {
        unsafe {
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            let got = GetWindowTextW(hwnd, &mut buf);
            String::from_utf16_lossy(&buf[..got as usize])
        }
    }

    fn set_enabled(hwnd: HWND, enabled: bool) {
        unsafe {
            let _ = EnableWindow(hwnd, enabled);
        }
    }

    fn draw_custom_checkbox(dis: &DRAWITEMSTRUCT, state: &UiState, checked: bool) {
        let is_disabled = (dis.itemState.0 & 0x0004) != 0;
        let box_sz = state.s(18);
        let rc = dis.rcItem;
        let box_top = rc.top + ((rc.bottom - rc.top) - box_sz) / 2;
        let box_rect = RECT {
            left: rc.left,
            top: box_top,
            right: rc.left + box_sz,
            bottom: box_top + box_sz,
        };
        let radius = state.s(4);

        unsafe {
            FillRect(dis.hDC, &rc, state.h_bg_brush);

            let fill_col = if checked {
                if is_disabled { 0x002B_2B68 } else { COL_ACCENT }
            } else {
                COL_SURFACE
            };
            let border_col = if checked { fill_col } else { COL_BORDER };
            let brush = CreateSolidBrush(COLORREF(fill_col));
            let pen = CreatePen(PS_SOLID, 1, COLORREF(border_col));
            let old_b = SelectObject(dis.hDC, brush);
            let old_p = SelectObject(dis.hDC, pen);
            let _ = RoundRect(
                dis.hDC,
                box_rect.left,
                box_rect.top,
                box_rect.right,
                box_rect.bottom,
                radius,
                radius,
            );
            SelectObject(dis.hDC, old_b);
            SelectObject(dis.hDC, old_p);
            let _ = DeleteObject(brush);
            let _ = DeleteObject(pen);

            if checked {
                let check_pen = CreatePen(
                    PS_SOLID,
                    state.s(2).max(2),
                    COLORREF(if is_disabled { COL_MUTED } else { COL_TEXT }),
                );
                let old_cp = SelectObject(dis.hDC, check_pen);
                let x1 = box_rect.left + state.s(4);
                let y1 = box_rect.top + state.s(9);
                let x2 = box_rect.left + state.s(7);
                let y2 = box_rect.top + state.s(13);
                let x3 = box_rect.left + state.s(14);
                let y3 = box_rect.top + state.s(5);
                let _ = MoveToEx(dis.hDC, x1, y1, None);
                let _ = LineTo(dis.hDC, x2, y2);
                let _ = LineTo(dis.hDC, x3, y3);
                SelectObject(dis.hDC, old_cp);
                let _ = DeleteObject(check_pen);
            }

            let old_f = SelectObject(dis.hDC, state.h_body_font);
            SetBkMode(dis.hDC, TRANSPARENT);
            SetTextColor(
                dis.hDC,
                COLORREF(if is_disabled { COL_MUTED } else { COL_TEXT }),
            );
            let txt = read_window_text(dis.hwndItem);
            let mut wt = to_wide_chars(&txt);
            let mut text_rc = RECT {
                left: box_rect.right + state.s(10),
                top: rc.top,
                right: rc.right,
                bottom: rc.bottom,
            };
            if !wt.is_empty() {
                DrawTextW(dis.hDC, &mut wt, &mut text_rc, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
            }
            SelectObject(dis.hDC, old_f);
        }
    }

    fn start_install_worker(hwnd: HWND, state: &UiState) {
        if state.installing.swap(true, Ordering::SeqCst) {
            return;
        }
        let dir_text = read_window_text(state.hwnd_dir);
        let install_dir = if dir_text.trim().is_empty() {
            PathBuf::from(DEFAULT_INSTALL_DIR)
        } else {
            PathBuf::from(dir_text.trim())
        };
        let opts = InstallOptions {
            install_dir: install_dir.clone(),
            desktop_shortcut: state.chk_desktop.load(Ordering::SeqCst),
            start_menu_shortcut: state.chk_startmenu.load(Ordering::SeqCst),
            launch_after: state.chk_launch.load(Ordering::SeqCst),
        };
        state.launch_requested.store(opts.launch_after, Ordering::SeqCst);
        *state.installed_exe.lock().unwrap() = Some(install_dir.join("PirateCam.exe"));

        set_enabled(state.hwnd_dir, false);
        set_enabled(state.hwnd_btn_browse, false);
        set_enabled(state.hwnd_desktop, false);
        set_enabled(state.hwnd_startmenu, false);
        set_enabled(state.hwnd_launch, false);
        set_enabled(state.hwnd_btn_install, false);
        set_enabled(state.hwnd_btn_cancel, false);

        let w_installing = to_wide("Installing...");
        unsafe {
            let _ = SetWindowTextW(state.hwnd_btn_install, PCWSTR(w_installing.as_ptr()));
            let _ = InvalidateRect(hwnd, None, true);
        }

        let hwnd_raw = hwnd.0 as isize;
        let status_arc = Arc::clone(&state.status_text);
        let error_arc = Arc::clone(&state.error_text);

        std::thread::spawn(move || {
            let target_hwnd = HWND(hwnd_raw as *mut _);
            let res = perform_install(&opts, |pct, msg| {
                if let Ok(mut guard) = status_arc.lock() {
                    *guard = msg.to_string();
                }
                unsafe {
                    let _ = PostMessageW(
                        target_hwnd,
                        WM_APP_PROGRESS,
                        WPARAM(pct as usize),
                        LPARAM(0),
                    );
                }
            });
            if let Err(err) = res {
                if let Ok(mut guard) = error_arc.lock() {
                    *guard = Some(err);
                }
                unsafe {
                    let _ = PostMessageW(target_hwnd, WM_APP_DONE, WPARAM(0), LPARAM(0));
                }
            } else {
                unsafe {
                    let _ = PostMessageW(target_hwnd, WM_APP_DONE, WPARAM(1), LPARAM(0));
                }
            }
        });
    }

    fn start_uninstall_worker(hwnd: HWND, state: &UiState) {
        if state.installing.swap(true, Ordering::SeqCst) {
            return;
        }
        let remove_vcam = state.chk_remove_vcam.load(Ordering::SeqCst);
        let opts = UninstallOptions {
            install_dir: state.uninstall_dir.clone(),
            remove_virtual_camera: remove_vcam,
        };

        set_enabled(state.hwnd_remove_vcam, false);
        set_enabled(state.hwnd_btn_install, false);
        set_enabled(state.hwnd_btn_cancel, false);

        let w_busy = to_wide("Uninstalling...");
        unsafe {
            let _ = SetWindowTextW(state.hwnd_btn_install, PCWSTR(w_busy.as_ptr()));
            let _ = InvalidateRect(hwnd, None, true);
        }

        let hwnd_raw = hwnd.0 as isize;
        let status_arc = Arc::clone(&state.status_text);
        let error_arc = Arc::clone(&state.error_text);
        let cleanup_arc = Arc::clone(&state.pending_self_cleanup);

        std::thread::spawn(move || {
            let target_hwnd = HWND(hwnd_raw as *mut _);
            let res = perform_uninstall_with_progress(&opts, |pct, msg| {
                if let Ok(mut guard) = status_arc.lock() {
                    *guard = msg.to_string();
                }
                unsafe {
                    let _ = PostMessageW(
                        target_hwnd,
                        WM_APP_PROGRESS,
                        WPARAM(pct as usize),
                        LPARAM(0),
                    );
                }
            });
            if let Err(err) = res {
                if let Ok(mut guard) = error_arc.lock() {
                    *guard = Some(err);
                }
                unsafe {
                    let _ = PostMessageW(target_hwnd, WM_APP_DONE, WPARAM(0), LPARAM(0));
                }
            } else {
                if let Ok(mut guard) = cleanup_arc.lock() {
                    *guard = Some((opts.install_dir.clone(), opts.remove_virtual_camera));
                }
                unsafe {
                    let _ = PostMessageW(target_hwnd, WM_APP_DONE, WPARAM(1), LPARAM(0));
                }
            }
        });
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut UiState };
        match msg {
            WM_CREATE => {
                // Rounded corners on Windows 11 (gracefully ignored on Windows 10)
                let corner = DWMWCP_ROUND;
                unsafe {
                    let _ = DwmSetWindowAttribute(
                        hwnd,
                        DWMWA_WINDOW_CORNER_PREFERENCE,
                        &corner as *const _ as *const _,
                        std::mem::size_of_val(&corner) as u32,
                    );
                }

                let dpi = unsafe {
                    let d = GetDpiForWindow(hwnd);
                    if d == 0 { 96 } else { d }
                };
                let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
                let h_icon = unsafe {
                    LoadImageW(
                        HINSTANCE(hinst.0),
                        PCWSTR(1usize as *const u16),
                        IMAGE_ICON,
                        (44 * dpi as i32 + 48) / 96,
                        (44 * dpi as i32 + 48) / 96,
                        LR_SHARED,
                    )
                    .map(|h| HICON(h.0))
                    .unwrap_or_default()
                };

                let mode = if ACTIVE_APP_MODE.load(Ordering::SeqCst) == 1 {
                    AppMode::Uninstall
                } else {
                    AppMode::Install
                };
                let uninstall_dir = detect_installed_dir();
                let init_status = if mode == AppMode::Uninstall {
                    "Ready to uninstall"
                } else {
                    "Ready to install"
                };

                let mut state = Box::new(UiState {
                    mode,
                    dpi,
                    h_bg_brush: unsafe { CreateSolidBrush(COLORREF(COL_BG)) },
                    h_surface_brush: unsafe { CreateSolidBrush(COLORREF(COL_SURFACE)) },
                    h_title_font: make_font(dpi, 18, 900, true),
                    h_sub_font: make_font(dpi, 9, 500, false),
                    h_body_font: make_font(dpi, 10, 400, false),
                    h_btn_font: make_font(dpi, 10, 700, false),
                    h_icon,
                    hwnd_dir: HWND::default(),
                    hwnd_btn_browse: HWND::default(),
                    hwnd_desktop: HWND::default(),
                    hwnd_startmenu: HWND::default(),
                    hwnd_launch: HWND::default(),
                    hwnd_remove_vcam: HWND::default(),
                    hwnd_subhint: HWND::default(),
                    hwnd_status: HWND::default(),
                    hwnd_btn_install: HWND::default(),
                    hwnd_btn_cancel: HWND::default(),
                    chk_desktop: AtomicBool::new(true),
                    chk_startmenu: AtomicBool::new(true),
                    chk_launch: AtomicBool::new(true),
                    chk_remove_vcam: AtomicBool::new(true),
                    progress_pct: AtomicU32::new(0),
                    hover_caption: AtomicU32::new(0),
                    installing: AtomicBool::new(false),
                    finished: AtomicBool::new(false),
                    status_text: Arc::new(Mutex::new(init_status.into())),
                    error_text: Arc::new(Mutex::new(None)),
                    installed_exe: Arc::new(Mutex::new(None)),
                    uninstall_dir: uninstall_dir.clone(),
                    pending_self_cleanup: Arc::new(Mutex::new(None)),
                    launch_requested: AtomicBool::new(true),
                });

                let s = |v: i32| (v * dpi as i32 + 48) / 96;
                let set_font = |child: HWND, font: HFONT| unsafe {
                    SendMessageW(child, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
                };

                let w_static = to_wide("STATIC");
                let w_edit = to_wide("EDIT");
                let w_button = to_wide("BUTTON");

                // Custom owner-drawn dark-theme checkboxes (crisp white text on dark background)
                let make_chk = |id: usize, y: i32, text: &str| -> HWND {
                    let wt = to_wide(text);
                    let h = unsafe {
                        CreateWindowExW(
                            WINDOW_EX_STYLE(0),
                            PCWSTR(w_button.as_ptr()),
                            PCWSTR(wt.as_ptr()),
                            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                            s(28),
                            s(y),
                            s(464),
                            s(26),
                            hwnd,
                            HMENU(id as *mut _),
                            HINSTANCE(hinst.0),
                            None,
                        )
                        .unwrap_or_default()
                    };
                    set_font(h, state.h_body_font);
                    h
                };

                if mode == AppMode::Install {
                    // Install Location label + borderless centered Edit + Browse button
                    let w_lbl_dir = to_wide("Install Location:");
                    let lbl_dir = unsafe {
                        CreateWindowExW(
                            WINDOW_EX_STYLE(0),
                            PCWSTR(w_static.as_ptr()),
                            PCWSTR(w_lbl_dir.as_ptr()),
                            WS_CHILD | WS_VISIBLE,
                            s(28),
                            s(88),
                            s(464),
                            s(18),
                            hwnd,
                            HMENU::default(),
                            HINSTANCE(hinst.0),
                            None,
                        )
                        .unwrap_or_default()
                    };
                    set_font(lbl_dir, state.h_sub_font);

                    let w_default_dir = to_wide(DEFAULT_INSTALL_DIR);
                    state.hwnd_dir = unsafe {
                        CreateWindowExW(
                            WINDOW_EX_STYLE(0),
                            PCWSTR(w_edit.as_ptr()),
                            PCWSTR(w_default_dir.as_ptr()),
                            WS_CHILD
                                | WS_VISIBLE
                                | WS_TABSTOP
                                | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                            s(38),
                            s(118),
                            s(344),
                            s(18),
                            hwnd,
                            HMENU(ID_EDIT_DIR as *mut _),
                            HINSTANCE(hinst.0),
                            None,
                        )
                        .unwrap_or_default()
                    };
                    set_font(state.hwnd_dir, state.h_body_font);

                    let w_browse = to_wide("Browse...");
                    state.hwnd_btn_browse = unsafe {
                        CreateWindowExW(
                            WINDOW_EX_STYLE(0),
                            PCWSTR(w_button.as_ptr()),
                            PCWSTR(w_browse.as_ptr()),
                            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                            s(400),
                            s(110),
                            s(92),
                            s(34),
                            hwnd,
                            HMENU(ID_BTN_BROWSE as *mut _),
                            HINSTANCE(hinst.0),
                            None,
                        )
                        .unwrap_or_default()
                    };
                    set_font(state.hwnd_btn_browse, state.h_btn_font);

                    state.hwnd_desktop = make_chk(ID_CHK_DESKTOP, 160, "Create Desktop shortcut");
                    state.hwnd_startmenu =
                        make_chk(ID_CHK_STARTMENU, 190, "Create Start Menu shortcuts");
                    state.hwnd_launch =
                        make_chk(ID_CHK_LAUNCH, 220, "Launch PirateCam after setup completes");
                } else {
                    // Uninstall Location label + read-only Edit box (full width)
                    let w_lbl_dir = to_wide("Installed Location:");
                    let lbl_dir = unsafe {
                        CreateWindowExW(
                            WINDOW_EX_STYLE(0),
                            PCWSTR(w_static.as_ptr()),
                            PCWSTR(w_lbl_dir.as_ptr()),
                            WS_CHILD | WS_VISIBLE,
                            s(28),
                            s(88),
                            s(464),
                            s(18),
                            hwnd,
                            HMENU::default(),
                            HINSTANCE(hinst.0),
                            None,
                        )
                        .unwrap_or_default()
                    };
                    set_font(lbl_dir, state.h_sub_font);

                    let w_inst_dir = to_wide(&uninstall_dir.to_string_lossy());
                    state.hwnd_dir = unsafe {
                        CreateWindowExW(
                            WINDOW_EX_STYLE(0),
                            PCWSTR(w_edit.as_ptr()),
                            PCWSTR(w_inst_dir.as_ptr()),
                            WS_CHILD
                                | WS_VISIBLE
                                | WINDOW_STYLE((ES_AUTOHSCROLL | ES_READONLY) as u32),
                            s(38),
                            s(118),
                            s(444),
                            s(18),
                            hwnd,
                            HMENU(ID_EDIT_DIR as *mut _),
                            HINSTANCE(hinst.0),
                            None,
                        )
                        .unwrap_or_default()
                    };
                    set_font(state.hwnd_dir, state.h_body_font);

                    let w_desc = to_wide("PirateCam Desktop, shortcuts, and app registration will be removed.");
                    let lbl_desc = unsafe {
                        CreateWindowExW(
                            WINDOW_EX_STYLE(0),
                            PCWSTR(w_static.as_ptr()),
                            PCWSTR(w_desc.as_ptr()),
                            WS_CHILD | WS_VISIBLE,
                            s(28),
                            s(158),
                            s(464),
                            s(20),
                            hwnd,
                            HMENU::default(),
                            HINSTANCE(hinst.0),
                            None,
                        )
                        .unwrap_or_default()
                    };
                    set_font(lbl_desc, state.h_sub_font);

                    state.hwnd_remove_vcam = make_chk(
                        ID_CHK_REMOVE_VCAM,
                        188,
                        "Also remove PirateCam Virtual Camera",
                    );

                    let w_hint = to_wide(
                        "Uncheck to keep the PirateCam Virtual Camera available in OBS, Discord, or Zoom.",
                    );
                    state.hwnd_subhint = unsafe {
                        CreateWindowExW(
                            WINDOW_EX_STYLE(0),
                            PCWSTR(w_static.as_ptr()),
                            PCWSTR(w_hint.as_ptr()),
                            WS_CHILD | WS_VISIBLE,
                            s(56),
                            s(218),
                            s(436),
                            s(32),
                            hwnd,
                            HMENU(ID_LBL_SUBHINT as *mut _),
                            HINSTANCE(hinst.0),
                            None,
                        )
                        .unwrap_or_default()
                    };
                    set_font(state.hwnd_subhint, state.h_sub_font);
                }

                // Status label below custom progress bar
                let w_ready = to_wide(init_status);
                state.hwnd_status = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(w_static.as_ptr()),
                        PCWSTR(w_ready.as_ptr()),
                        WS_CHILD | WS_VISIBLE,
                        s(28),
                        s(280),
                        s(464),
                        s(20),
                        hwnd,
                        HMENU(ID_STATUS as *mut _),
                        HINSTANCE(hinst.0),
                        None,
                    )
                    .unwrap_or_default()
                };
                set_font(state.hwnd_status, state.h_sub_font);

                // Footer buttons (owner-drawn)
                let w_cancel = to_wide("Cancel");
                state.hwnd_btn_cancel = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(w_button.as_ptr()),
                        PCWSTR(w_cancel.as_ptr()),
                        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                        s(276),
                        s(322),
                        s(102),
                        s(36),
                        hwnd,
                        HMENU(ID_BTN_CANCEL as *mut _),
                        HINSTANCE(hinst.0),
                        None,
                    )
                    .unwrap_or_default()
                };
                set_font(state.hwnd_btn_cancel, state.h_btn_font);

                let w_primary = to_wide(if mode == AppMode::Uninstall {
                    "Uninstall"
                } else {
                    "Install"
                });
                state.hwnd_btn_install = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(w_button.as_ptr()),
                        PCWSTR(w_primary.as_ptr()),
                        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                        s(388),
                        s(322),
                        s(104),
                        s(36),
                        hwnd,
                        HMENU(ID_BTN_INSTALL as *mut _),
                        HINSTANCE(hinst.0),
                        None,
                    )
                    .unwrap_or_default()
                };
                set_font(state.hwnd_btn_install, state.h_btn_font);

                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
                }
                LRESULT(0)
            }
            WM_NCHITTEST => {
                if !ptr.is_null() {
                    let state = unsafe { &*ptr };
                    let mut pt = POINT {
                        x: (lparam.0 & 0xFFFF) as i16 as i32,
                        y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                    };
                    unsafe {
                        let _ = ScreenToClient(hwnd, &mut pt);
                    }
                    let (min_rc, close_rc) = state.caption_rects(hwnd);
                    if pt_in_rect(&min_rc, pt.x, pt.y) || pt_in_rect(&close_rc, pt.x, pt.y) {
                        return LRESULT(HTCLIENT as isize);
                    }
                    if pt.y >= 0 && pt.y < state.s(76) {
                        return LRESULT(HTCAPTION as isize);
                    }
                }
                LRESULT(HTCLIENT as isize)
            }
            WM_MOUSEMOVE => {
                if !ptr.is_null() {
                    let state = unsafe { &*ptr };
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    let (min_rc, close_rc) = state.caption_rects(hwnd);
                    let new_hover = if pt_in_rect(&close_rc, x, y) {
                        2
                    } else if pt_in_rect(&min_rc, x, y) {
                        1
                    } else {
                        0
                    };
                    let old_hover = state.hover_caption.swap(new_hover, Ordering::SeqCst);
                    if new_hover != old_hover {
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        unsafe {
                            let _ = TrackMouseEvent(&mut tme);
                            let cap_band = RECT {
                                left: min_rc.left,
                                top: 0,
                                right: close_rc.right + 1,
                                bottom: close_rc.bottom + 1,
                            };
                            let _ = InvalidateRect(hwnd, Some(&cap_band), false);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                if !ptr.is_null() {
                    let state = unsafe { &*ptr };
                    if state.hover_caption.swap(0, Ordering::SeqCst) != 0 {
                        let (min_rc, close_rc) = state.caption_rects(hwnd);
                        let cap_band = RECT {
                            left: min_rc.left,
                            top: 0,
                            right: close_rc.right + 1,
                            bottom: close_rc.bottom + 1,
                        };
                        unsafe {
                            let _ = InvalidateRect(hwnd, Some(&cap_band), false);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if !ptr.is_null() {
                    let state = unsafe { &*ptr };
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    let (min_rc, close_rc) = state.caption_rects(hwnd);
                    if pt_in_rect(&close_rc, x, y) {
                        unsafe {
                            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                        return LRESULT(0);
                    }
                    if pt_in_rect(&min_rc, x, y) {
                        unsafe {
                            let _ = ShowWindow(hwnd, SW_MINIMIZE);
                        }
                        return LRESULT(0);
                    }
                }
                LRESULT(0)
            }
            WM_PAINT => {
                if ptr.is_null() {
                    return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
                }
                let state = unsafe { &*ptr };
                let s = |v: i32| state.s(v);
                let mut ps = PAINTSTRUCT::default();
                let mut client = RECT::default();
                unsafe {
                    let _ = GetClientRect(hwnd, &mut client);
                    let hdc = BeginPaint(hwnd, &mut ps);
                    FillRect(hdc, &ps.rcPaint, state.h_bg_brush);

                    // Subtle 1px outer frame around frameless window
                    let frame_pen = CreatePen(PS_SOLID, 1, COLORREF(COL_BORDER));
                    let old_fp = SelectObject(hdc, frame_pen);
                    let old_fb = SelectObject(hdc, GetStockObject(NULL_BRUSH));
                    let _ = windows::Win32::Graphics::Gdi::Rectangle(
                        hdc,
                        client.left,
                        client.top,
                        client.right,
                        client.bottom,
                    );
                    SelectObject(hdc, old_fp);
                    SelectObject(hdc, old_fb);
                    let _ = DeleteObject(frame_pen);

                    // Seamless integrated caption buttons (- and x) flush at top-right
                    let (min_rc, close_rc) = state.caption_rects(hwnd);
                    let hover = state.hover_caption.load(Ordering::SeqCst);

                    if hover == 1 {
                        let hb = CreateSolidBrush(COLORREF(COL_SURFACE_PRESSED));
                        FillRect(hdc, &min_rc, hb);
                        let _ = DeleteObject(hb);
                    }
                    if hover == 2 {
                        let hb = CreateSolidBrush(COLORREF(COL_ACCENT));
                        FillRect(hdc, &close_rc, hb);
                        let _ = DeleteObject(hb);
                    }

                    // Minimize glyph (-)
                    let glyph_pen = CreatePen(
                        PS_SOLID,
                        s(1).max(1),
                        COLORREF(if hover == 1 { COL_TEXT } else { COL_SUBTEXT }),
                    );
                    let old_gp = SelectObject(hdc, glyph_pen);
                    let mcx = (min_rc.left + min_rc.right) / 2;
                    let mcy = (min_rc.top + min_rc.bottom) / 2;
                    let _ = MoveToEx(hdc, mcx - s(5), mcy, None);
                    let _ = LineTo(hdc, mcx + s(6), mcy);
                    SelectObject(hdc, old_gp);
                    let _ = DeleteObject(glyph_pen);

                    // Close glyph (x)
                    let close_pen = CreatePen(
                        PS_SOLID,
                        s(1).max(1),
                        COLORREF(if hover == 2 { COL_TEXT } else { COL_SUBTEXT }),
                    );
                    let old_cp = SelectObject(hdc, close_pen);
                    let ccx = (close_rc.left + close_rc.right) / 2;
                    let ccy = (close_rc.top + close_rc.bottom) / 2;
                    let r = s(5);
                    let _ = MoveToEx(hdc, ccx - r, ccy - r, None);
                    let _ = LineTo(hdc, ccx + r + 1, ccy + r + 1);
                    let _ = MoveToEx(hdc, ccx + r, ccy - r, None);
                    let _ = LineTo(hdc, ccx - r - 1, ccy + r + 1);
                    SelectObject(hdc, old_cp);
                    let _ = DeleteObject(close_pen);

                    // App icon
                    if !state.h_icon.is_invalid() {
                        let _ = DrawIconEx(
                            hdc,
                            s(28),
                            s(22),
                            state.h_icon,
                            s(44),
                            s(44),
                            0,
                            HBRUSH::default(),
                            DI_NORMAL,
                        );
                    }

                    SetBkMode(hdc, TRANSPARENT);

                    // Title cleanly centered alongside the PirateCam icon
                    let old_font = SelectObject(hdc, state.h_title_font);
                    SetTextColor(hdc, COLORREF(COL_TEXT));
                    let mut r_title = RECT {
                        left: s(84),
                        top: s(22),
                        right: s(420),
                        bottom: s(66),
                    };
                    let mut w_title = to_wide_chars(if state.mode == AppMode::Uninstall {
                        "Uninstall PirateCam"
                    } else {
                        "PirateCam Setup"
                    });
                    DrawTextW(hdc, &mut w_title, &mut r_title, DT_SINGLELINE | DT_VCENTER);

                    // Rounded dark container around the Location edit box
                    let loc_box = RECT {
                        left: s(28),
                        top: s(110),
                        right: if state.mode == AppMode::Uninstall {
                            s(492)
                        } else {
                            s(392)
                        },
                        bottom: s(144),
                    };
                    let loc_brush = CreateSolidBrush(COLORREF(COL_SURFACE));
                    let loc_pen = CreatePen(PS_SOLID, 1, COLORREF(COL_BORDER));
                    let olb = SelectObject(hdc, loc_brush);
                    let olp = SelectObject(hdc, loc_pen);
                    let _ = RoundRect(
                        hdc,
                        loc_box.left,
                        loc_box.top,
                        loc_box.right,
                        loc_box.bottom,
                        s(6),
                        s(6),
                    );
                    SelectObject(hdc, olb);
                    SelectObject(hdc, olp);
                    let _ = DeleteObject(loc_brush);
                    let _ = DeleteObject(loc_pen);

                    // Custom dark progress bar (y = 262..272)
                    let pct = state.progress_pct.load(Ordering::SeqCst).min(100) as i32;
                    let track_rc = RECT {
                        left: s(28),
                        top: s(262),
                        right: s(492),
                        bottom: s(272),
                    };
                    let track_brush = CreateSolidBrush(COLORREF(COL_TRACK));
                    let track_pen = CreatePen(PS_SOLID, 1, COLORREF(COL_BORDER));
                    let ob = SelectObject(hdc, track_brush);
                    let op = SelectObject(hdc, track_pen);
                    let _ = RoundRect(
                        hdc,
                        track_rc.left,
                        track_rc.top,
                        track_rc.right,
                        track_rc.bottom,
                        s(5),
                        s(5),
                    );
                    SelectObject(hdc, ob);
                    SelectObject(hdc, op);
                    let _ = DeleteObject(track_brush);
                    let _ = DeleteObject(track_pen);

                    if pct > 0 {
                        let fill_w = ((track_rc.right - track_rc.left) * pct) / 100;
                        let fill_col = if pct >= 100 { COL_GREEN } else { COL_ACCENT };
                        let fill_brush = CreateSolidBrush(COLORREF(fill_col));
                        let fill_pen = CreatePen(PS_SOLID, 1, COLORREF(fill_col));
                        let ob2 = SelectObject(hdc, fill_brush);
                        let op2 = SelectObject(hdc, fill_pen);
                        let _ = RoundRect(
                            hdc,
                            track_rc.left,
                            track_rc.top,
                            track_rc.left + fill_w.max(s(8)),
                            track_rc.bottom,
                            s(5),
                            s(5),
                        );
                        SelectObject(hdc, ob2);
                        SelectObject(hdc, op2);
                        let _ = DeleteObject(fill_brush);
                        let _ = DeleteObject(fill_pen);
                    }

                    // Divider line above footer buttons
                    let div_rect = RECT {
                        left: s(28),
                        top: s(308),
                        right: s(492),
                        bottom: s(309),
                    };
                    let div_brush = CreateSolidBrush(COLORREF(COL_BORDER));
                    FillRect(hdc, &div_rect, div_brush);
                    let _ = DeleteObject(div_brush);

                    SelectObject(hdc, old_font);
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            WM_CTLCOLORSTATIC => {
                if !ptr.is_null() {
                    let state = unsafe { &*ptr };
                    let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut _);
                    let ctrl = HWND(lparam.0 as *mut _);
                    unsafe {
                        // Read-only EDIT controls send WM_CTLCOLORSTATIC in Win32!
                        if ctrl == state.hwnd_dir {
                            SetBkColor(hdc, COLORREF(COL_SURFACE));
                            SetTextColor(hdc, COLORREF(COL_SUBTEXT));
                            return LRESULT(state.h_surface_brush.0 as isize);
                        }
                        SetBkColor(hdc, COLORREF(COL_BG));
                        if ctrl == state.hwnd_status && state.finished.load(Ordering::SeqCst) {
                            SetTextColor(hdc, COLORREF(COL_GREEN));
                        } else if ctrl == state.hwnd_subhint {
                            SetTextColor(hdc, COLORREF(COL_MUTED));
                        } else if ctrl == state.hwnd_status {
                            SetTextColor(hdc, COLORREF(COL_SUBTEXT));
                        } else {
                            SetTextColor(hdc, COLORREF(COL_TEXT));
                        }
                    }
                    return LRESULT(state.h_bg_brush.0 as isize);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_CTLCOLOREDIT => {
                if !ptr.is_null() {
                    let state = unsafe { &*ptr };
                    let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut _);
                    unsafe {
                        SetBkColor(hdc, COLORREF(COL_SURFACE));
                        SetTextColor(hdc, COLORREF(COL_TEXT));
                    }
                    return LRESULT(state.h_surface_brush.0 as isize);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_DRAWITEM => {
                if !ptr.is_null() && lparam.0 != 0 {
                    let state = unsafe { &*ptr };
                    let dis = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
                    let ctrl_id = dis.CtlID as usize;

                    if ctrl_id == ID_CHK_DESKTOP {
                        draw_custom_checkbox(dis, state, state.chk_desktop.load(Ordering::SeqCst));
                        return LRESULT(1);
                    }
                    if ctrl_id == ID_CHK_STARTMENU {
                        draw_custom_checkbox(dis, state, state.chk_startmenu.load(Ordering::SeqCst));
                        return LRESULT(1);
                    }
                    if ctrl_id == ID_CHK_LAUNCH {
                        draw_custom_checkbox(dis, state, state.chk_launch.load(Ordering::SeqCst));
                        return LRESULT(1);
                    }
                    if ctrl_id == ID_CHK_REMOVE_VCAM {
                        draw_custom_checkbox(
                            dis,
                            state,
                            state.chk_remove_vcam.load(Ordering::SeqCst),
                        );
                        return LRESULT(1);
                    }

                    let is_primary = ctrl_id == ID_BTN_INSTALL;
                    let is_disabled = (dis.itemState.0 & 0x0004) != 0;
                    let is_pressed = (dis.itemState.0 & 0x0001) != 0;
                    let fill_col = if is_primary {
                        if is_disabled {
                            0x002B_2B68
                        } else if is_pressed {
                            COL_ACCENT_DARK
                        } else {
                            COL_ACCENT
                        }
                    } else if is_pressed {
                        COL_SURFACE_PRESSED
                    } else {
                        COL_SURFACE
                    };
                    let border_col = if is_primary { fill_col } else { COL_BORDER };
                    let radius = state.s(6);

                    unsafe {
                        FillRect(dis.hDC, &dis.rcItem, state.h_bg_brush);
                        let brush = CreateSolidBrush(COLORREF(fill_col));
                        let pen = CreatePen(PS_SOLID, 1, COLORREF(border_col));
                        let old_b = SelectObject(dis.hDC, brush);
                        let old_p = SelectObject(dis.hDC, pen);
                        let _ = RoundRect(
                            dis.hDC,
                            dis.rcItem.left,
                            dis.rcItem.top,
                            dis.rcItem.right,
                            dis.rcItem.bottom,
                            radius,
                            radius,
                        );
                        SelectObject(dis.hDC, old_b);
                        SelectObject(dis.hDC, old_p);
                        let _ = DeleteObject(brush);
                        let _ = DeleteObject(pen);

                        let old_f = SelectObject(dis.hDC, state.h_btn_font);
                        SetBkMode(dis.hDC, TRANSPARENT);
                        SetTextColor(
                            dis.hDC,
                            COLORREF(if is_disabled { COL_MUTED } else { COL_TEXT }),
                        );
                        let txt = read_window_text(dis.hwndItem);
                        let mut wt = to_wide_chars(&txt);
                        let mut rc = dis.rcItem;
                        if !wt.is_empty() {
                            DrawTextW(
                                dis.hDC,
                                &mut wt,
                                &mut rc,
                                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                            );
                        }
                        SelectObject(dis.hDC, old_f);
                        let _ = GetStockObject(NULL_BRUSH);
                    }
                    return LRESULT(1);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_COMMAND => {
                if !ptr.is_null() {
                    let state = unsafe { &*ptr };
                    let ctrl_id = (wparam.0 & 0xFFFF) as usize;
                    match ctrl_id {
                        ID_BTN_BROWSE => {
                            if !state.installing.load(Ordering::SeqCst) {
                                if let Some(chosen) = pick_install_folder(hwnd) {
                                    let w_path = to_wide(&chosen.to_string_lossy());
                                    unsafe {
                                        let _ = SetWindowTextW(state.hwnd_dir, PCWSTR(w_path.as_ptr()));
                                    }
                                }
                            }
                            return LRESULT(0);
                        }
                        ID_CHK_DESKTOP => {
                            if !state.installing.load(Ordering::SeqCst) {
                                let prev = state.chk_desktop.load(Ordering::SeqCst);
                                state.chk_desktop.store(!prev, Ordering::SeqCst);
                                unsafe {
                                    let _ = InvalidateRect(state.hwnd_desktop, None, true);
                                }
                            }
                            return LRESULT(0);
                        }
                        ID_CHK_STARTMENU => {
                            if !state.installing.load(Ordering::SeqCst) {
                                let prev = state.chk_startmenu.load(Ordering::SeqCst);
                                state.chk_startmenu.store(!prev, Ordering::SeqCst);
                                unsafe {
                                    let _ = InvalidateRect(state.hwnd_startmenu, None, true);
                                }
                            }
                            return LRESULT(0);
                        }
                        ID_CHK_LAUNCH => {
                            if !state.installing.load(Ordering::SeqCst) {
                                let prev = state.chk_launch.load(Ordering::SeqCst);
                                state.chk_launch.store(!prev, Ordering::SeqCst);
                                unsafe {
                                    let _ = InvalidateRect(state.hwnd_launch, None, true);
                                }
                            }
                            return LRESULT(0);
                        }
                        ID_CHK_REMOVE_VCAM => {
                            if !state.installing.load(Ordering::SeqCst)
                                && !state.finished.load(Ordering::SeqCst)
                            {
                                let prev = state.chk_remove_vcam.load(Ordering::SeqCst);
                                state.chk_remove_vcam.store(!prev, Ordering::SeqCst);
                                unsafe {
                                    let _ = InvalidateRect(state.hwnd_remove_vcam, None, true);
                                }
                            }
                            return LRESULT(0);
                        }
                        ID_BTN_INSTALL => {
                            if state.finished.load(Ordering::SeqCst) {
                                if state.mode == AppMode::Install
                                    && state.launch_requested.load(Ordering::SeqCst)
                                {
                                    if let Some(exe) = state.installed_exe.lock().unwrap().clone() {
                                        launch_unelevated(&exe);
                                    }
                                }
                                unsafe {
                                    let _ = DestroyWindow(hwnd);
                                }
                            } else if state.mode == AppMode::Uninstall {
                                start_uninstall_worker(hwnd, state);
                            } else {
                                start_install_worker(hwnd, state);
                            }
                            return LRESULT(0);
                        }
                        ID_BTN_CANCEL => {
                            if !state.installing.load(Ordering::SeqCst)
                                || state.finished.load(Ordering::SeqCst)
                            {
                                unsafe {
                                    let _ = DestroyWindow(hwnd);
                                }
                            }
                            return LRESULT(0);
                        }
                        _ => {}
                    }
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_APP_PROGRESS => {
                if !ptr.is_null() {
                    let state = unsafe { &*ptr };
                    state.progress_pct.store(wparam.0 as u32, Ordering::SeqCst);
                    let text = state.status_text.lock().unwrap().clone();
                    let wt = to_wide(&text);
                    let bar_rc = RECT {
                        left: state.s(26),
                        top: state.s(260),
                        right: state.s(496),
                        bottom: state.s(276),
                    };
                    unsafe {
                        let _ = SetWindowTextW(state.hwnd_status, PCWSTR(wt.as_ptr()));
                        let _ = InvalidateRect(state.hwnd_status, None, true);
                        let _ = InvalidateRect(hwnd, Some(&bar_rc), false);
                    }
                }
                LRESULT(0)
            }
            WM_APP_DONE => {
                if !ptr.is_null() {
                    let state = unsafe { &*ptr };
                    let ok = wparam.0 == 1;
                    state.installing.store(false, Ordering::SeqCst);
                    if ok {
                        state.finished.store(true, Ordering::SeqCst);
                        state.progress_pct.store(100, Ordering::SeqCst);
                        let w_finish = to_wide("Finish");
                        let w_close = to_wide("Close");
                        unsafe {
                            let _ = SetWindowTextW(state.hwnd_btn_install, PCWSTR(w_finish.as_ptr()));
                            let _ = SetWindowTextW(state.hwnd_btn_cancel, PCWSTR(w_close.as_ptr()));
                            set_enabled(state.hwnd_btn_install, true);
                            set_enabled(state.hwnd_btn_cancel, true);
                            let _ = InvalidateRect(hwnd, None, true);
                        }
                    } else {
                        let err = state
                            .error_text
                            .lock()
                            .unwrap()
                            .clone()
                            .unwrap_or_else(|| "Unknown operation error.".into());
                        let err_title = if state.mode == AppMode::Uninstall {
                            "PirateCam Uninstall Error"
                        } else {
                            "PirateCam Setup Error"
                        };
                        show_msg(hwnd, err_title, &err, MB_OK | MB_ICONERROR);
                        let w_retry = to_wide(if state.mode == AppMode::Uninstall {
                            "Retry"
                        } else {
                            "Retry Install"
                        });
                        unsafe {
                            let _ = SetWindowTextW(state.hwnd_btn_install, PCWSTR(w_retry.as_ptr()));
                            if state.mode == AppMode::Install {
                                set_enabled(state.hwnd_dir, true);
                                set_enabled(state.hwnd_btn_browse, true);
                                set_enabled(state.hwnd_desktop, true);
                                set_enabled(state.hwnd_startmenu, true);
                                set_enabled(state.hwnd_launch, true);
                            } else {
                                set_enabled(state.hwnd_remove_vcam, true);
                            }
                            set_enabled(state.hwnd_btn_install, true);
                            set_enabled(state.hwnd_btn_cancel, true);
                            let _ = InvalidateRect(hwnd, None, true);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                if !ptr.is_null() {
                    let state = unsafe { &*ptr };
                    if state.installing.load(Ordering::SeqCst) {
                        return LRESULT(0);
                    }
                }
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                if !ptr.is_null() {
                    let state = unsafe { Box::from_raw(ptr) };
                    if let Ok(mut guard) = state.pending_self_cleanup.lock() {
                        if let Some((dir, remove_vcam)) = guard.take() {
                            spawn_self_cleanup(&dir, remove_vcam);
                        }
                    }
                    unsafe {
                        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                        let _ = DeleteObject(state.h_bg_brush);
                        let _ = DeleteObject(state.h_surface_brush);
                        let _ = DeleteObject(state.h_title_font);
                        let _ = DeleteObject(state.h_sub_font);
                        let _ = DeleteObject(state.h_body_font);
                        let _ = DeleteObject(state.h_btn_font);
                        if !state.h_icon.is_invalid() {
                            let _ = DestroyIcon(state.h_icon);
                        }
                    }
                }
                unsafe {
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    pub fn run_gui(mode: AppMode) -> Result<(), String> {
        ACTIVE_APP_MODE.store(if mode == AppMode::Uninstall { 1 } else { 0 }, Ordering::SeqCst);
        unsafe {
            let icc = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_STANDARD_CLASSES,
            };
            let _ = InitCommonControlsEx(&icc);

            let hinst = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
            let class_name = to_wide("PirateCamSetupWindowClass");
            let h_icon = LoadImageW(
                HINSTANCE(hinst.0),
                PCWSTR(1usize as *const u16),
                IMAGE_ICON,
                0,
                0,
                LR_DEFAULTSIZE | LR_SHARED,
            )
            .map(|h| HICON(h.0))
            .unwrap_or_default();

            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_DROPSHADOW,
                lpfnWndProc: Some(wnd_proc),
                hInstance: HINSTANCE(hinst.0),
                hIcon: h_icon,
                hIconSm: h_icon,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };

            if RegisterClassExW(&wc) == 0 {
                return Err("RegisterClassExW failed".into());
            }

            let screen_w = GetSystemMetrics(SM_CXSCREEN);
            let screen_h = GetSystemMetrics(SM_CYSCREEN);
            let win_w = 520;
            let win_h = 384;
            let pos_x = ((screen_w - win_w) / 2).max(40);
            let pos_y = ((screen_h - win_h) / 2).max(40);

            let title = to_wide(if mode == AppMode::Uninstall {
                "Uninstall PirateCam"
            } else {
                "PirateCam Setup"
            });
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_POPUP | WS_MINIMIZEBOX | WS_SYSMENU | WS_CLIPCHILDREN,
                pos_x,
                pos_y,
                win_w,
                win_h,
                None,
                None,
                HINSTANCE(hinst.0),
                None,
            )
            .map_err(|e| format!("CreateWindowExW failed: {e}"))?;

            let dpi = GetDpiForWindow(hwnd);
            if dpi > 0 && dpi != 96 {
                let sw = (win_w * dpi as i32 + 48) / 96;
                let sh = (win_h * dpi as i32 + 48) / 96;
                let sx = ((screen_w - sw) / 2).max(20);
                let sy = ((screen_h - sh) / 2).max(20);
                let _ = SetWindowPos(hwnd, None, sx, sy, sw, sh, SWP_NOZORDER);
            }

            let _ = ShowWindow(hwnd, SW_SHOW);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            Ok(())
        }
    }

    pub fn run_main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let exe_path = std::env::current_exe().ok();

        if args.iter().any(|a| a == "--verify-payload") {
            match verify_embedded_payloads() {
                Ok((exe_len, dll_len, ico_len)) => {
                    println!("OK exe={exe_len} dll={dll_len} ico={ico_len}");
                    std::process::exit(0);
                }
                Err(e) => {
                    eprintln!("VERIFY FAILED: {e}");
                    std::process::exit(1);
                }
            }
        }

        let silent = args.iter().any(|a| a == "--silent" || a.eq_ignore_ascii_case("/S"));
        let uninstall_mode = should_run_uninstall_mode(exe_path.as_deref(), &args);

        if uninstall_mode {
            if silent {
                let keep_vcam = args.iter().any(|a| a.eq_ignore_ascii_case("--keep-vcam"));
                let opts = UninstallOptions {
                    install_dir: detect_installed_dir(),
                    remove_virtual_camera: !keep_vcam,
                };
                if let Err(e) = perform_uninstall_with_progress(&opts, |_, _| {}) {
                    eprintln!("UNINSTALL FAILED: {e}");
                    std::process::exit(1);
                }
                spawn_self_cleanup(&opts.install_dir, opts.remove_virtual_camera);
                return;
            }
            if let Err(e) = run_gui(AppMode::Uninstall) {
                show_msg(HWND::default(), "PirateCam Uninstall Error", &e, MB_OK | MB_ICONERROR);
                std::process::exit(1);
            }
            return;
        }

        if silent {
            let mut opts = InstallOptions::default();
            opts.launch_after = false;
            if let Some(pos) = args.iter().position(|a| a == "--dir") {
                if let Some(val) = args.get(pos + 1) {
                    opts.install_dir = PathBuf::from(val);
                }
            }
            if args.iter().any(|a| a == "--no-shortcuts") {
                opts.desktop_shortcut = false;
                opts.start_menu_shortcut = false;
            }
            if let Err(e) = perform_install(&opts, |_, _| {}) {
                eprintln!("INSTALL FAILED: {e}");
                std::process::exit(1);
            }
            return;
        }

        if let Err(e) = run_gui(AppMode::Install) {
            show_msg(HWND::default(), "PirateCam Setup Error", &e, MB_OK | MB_ICONERROR);
            std::process::exit(1);
        }
    }
}

fn main() {
    #[cfg(windows)]
    win_impl::run_main();
}

#[cfg(test)]
mod tests {
    use super::{
        build_self_cleanup_raw_arg, files_to_remove_on_uninstall, normalize_selected_install_dir,
        should_run_uninstall_mode, verify_embedded_payloads,
    };
    use std::path::Path;

    #[test]
    fn embedded_payloads_decompress_and_have_valid_headers() {
        let (exe_len, dll_len, ico_len) =
            verify_embedded_payloads().expect("embedded payloads must be valid");
        assert!(exe_len > 1_000_000, "PirateCam.exe should be >1MB");
        assert!(dll_len > 50_000, "freecam_vcam.dll should be >50KB");
        assert!(ico_len > 1_000, "piratecam_logo.ico should be >1KB");
    }

    #[test]
    fn browse_folder_appends_piratecam_unless_already_named() {
        assert_eq!(
            normalize_selected_install_dir(Path::new(r"D:\Apps")),
            Path::new(r"D:\Apps\PirateCam")
        );
        assert_eq!(
            normalize_selected_install_dir(Path::new(r"D:\Apps\PirateCam")),
            Path::new(r"D:\Apps\PirateCam")
        );
    }

    #[test]
    fn uninstall_mode_triggers_from_exe_name_or_cli_flag() {
        let uninst = Path::new(r"G:\Software\PirateCam\Uninstall-PirateCam.exe");
        let setup = Path::new(r"G:\Software\PirateCam\PirateCam-Setup-x64.exe");

        assert!(should_run_uninstall_mode(Some(uninst), &[]));
        assert!(!should_run_uninstall_mode(Some(setup), &[]));
        assert!(should_run_uninstall_mode(
            Some(setup),
            &["--uninstall".to_string()]
        ));
        assert!(!should_run_uninstall_mode(
            Some(uninst),
            &["--install".to_string()]
        ));
    }

    #[test]
    fn uninstall_file_list_respects_virtual_camera_checkbox() {
        let with_vcam = files_to_remove_on_uninstall(true);
        assert!(with_vcam.contains(&"PirateCam.exe"));
        assert!(with_vcam.contains(&"freecam_vcam.dll"));

        let keep_vcam = files_to_remove_on_uninstall(false);
        assert!(keep_vcam.contains(&"PirateCam.exe"));
        assert!(!keep_vcam.contains(&"freecam_vcam.dll"));
    }

    #[test]
    fn self_cleanup_cmd_preserves_install_dir_when_keeping_vcam() {
        let dir = Path::new(r"C:\Program Files\PirateCam");
        let uninst = Path::new(r"C:\Program Files\PirateCam\Uninstall-PirateCam.exe");

        let full = build_self_cleanup_raw_arg(uninst, dir, true);
        assert!(full.contains("del /f /q \"C:\\Program Files\\PirateCam\\Uninstall-PirateCam.exe\""));
        assert!(full.contains("rmdir \"C:\\Program Files\\PirateCam\""));
        assert!(!full.contains("rmdir /s"));

        let keep = build_self_cleanup_raw_arg(uninst, dir, false);
        assert!(keep.contains("del /f /q \"C:\\Program Files\\PirateCam\\Uninstall-PirateCam.exe\""));
        assert!(!keep.contains("rmdir"));
    }
}
