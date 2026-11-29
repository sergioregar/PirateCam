//! Native Win32 System Tray integration & Virtual Camera registration utilities.

#[cfg(windows)]
mod win_tray {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;

    use windows::Win32::Foundation::{BOOL, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
        DeleteObject, HBITMAP,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW};
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
        ShellExecuteW, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyIcon, DestroyMenu, DestroyWindow, EnumWindows, GetCursorPos, GetWindowThreadProcessId,
        HICON, HWND_MESSAGE, ICONINFO, IsIconic, MF_GRAYED, MF_SEPARATOR, MF_STRING, PM_REMOVE,
        PeekMessageW, PostMessageW, RegisterClassW, SW_HIDE, SW_RESTORE, SW_SHOW,
        SetForegroundWindow, ShowWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY,
        TPM_RETURNCMD, TrackPopupMenu, WINDOW_EX_STYLE, WINDOW_STYLE, WM_LBUTTONDBLCLK,
        WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WM_USER, WNDCLASSW,
    };
    use windows_core::{PCWSTR, w};

    const WM_TRAYICON: u32 = WM_USER + 42;
    const TRAY_CMD_TOGGLE_WIN: usize = 1001;
    const TRAY_CMD_STOP_STREAM: usize = 1002;
    const TRAY_CMD_QUIT: usize = 1003;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum TrayAction {
        ShowWindow,
        HideWindow,
        StopStream,
        QuitApp,
    }

    fn wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn create_hicon_from_rgba(rgba: &[u8], width: u32, height: u32) -> Option<HICON> {
        if width == 0 || height == 0 || rgba.len() < (width as usize) * (height as usize) * 4 {
            return None;
        }
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = width as i32;
        bmi.bmiHeader.biHeight = -(height as i32); // top-down DIB
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;

        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbm_color: HBITMAP = unsafe {
            CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?
        };
        if bits.is_null() {
            unsafe { let _ = DeleteObject(hbm_color); }
            return None;
        }

        let px_count = (width as usize) * (height as usize);
        let dst = unsafe { std::slice::from_raw_parts_mut(bits as *mut u8, px_count * 4) };
        for (s, d) in rgba[..px_count * 4].chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = s[3];
        }

        let hbm_mask: HBITMAP = unsafe { CreateBitmap(width as i32, height as i32, 1, 1, None) };
        let ii = ICONINFO {
            fIcon: BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let icon = unsafe { CreateIconIndirect(&ii) }.ok();
        unsafe {
            let _ = DeleteObject(hbm_color);
            if !hbm_mask.0.is_null() {
                let _ = DeleteObject(hbm_mask);
            }
        }
        icon
    }

    pub struct SystemTray {
        msg_hwnd: HWND,
        hicon: Option<HICON>,
        added: bool,
    }

    impl SystemTray {
        pub fn new() -> Option<Self> {
            let hmod = unsafe { GetModuleHandleW(None).ok()? };
            let hinst = HINSTANCE(hmod.0);
            let cls_name = w!("PirateCamTrayMsgWnd");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(tray_wnd_proc),
                hInstance: hinst,
                lpszClassName: cls_name,
                ..Default::default()
            };
            unsafe {
                let _ = RegisterClassW(&wc);
            }
            let hwnd = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    cls_name,
                    w!("PirateCamTray"),
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    None,
                    hinst,
                    None,
                )
            }
            .ok()?;

            let hicon = crate::ui::decode_piratecam_logo_rgba(32)
                .and_then(|(rgba, w, h)| create_hicon_from_rgba(&rgba, w, h));

            let mut nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: 1,
                uFlags: NIF_MESSAGE | NIF_TIP | if hicon.is_some() { NIF_ICON } else { Default::default() },
                uCallbackMessage: WM_TRAYICON,
                hIcon: hicon.unwrap_or_default(),
                ..Default::default()
            };
            let tip = wide_null("PirateCam — Virtual Camera & Webcam Studio");
            let copy_len = tip.len().min(nid.szTip.len());
            nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);

            let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
            Some(Self {
                msg_hwnd: hwnd,
                hicon,
                added,
            })
        }

        pub fn update_tooltip(&self, status_text: &str) {
            if !self.added {
                return;
            }
            let mut nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.msg_hwnd,
                uID: 1,
                uFlags: NIF_TIP,
                ..Default::default()
            };
            let tip = wide_null(status_text);
            let copy_len = tip.len().min(nid.szTip.len());
            nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
            }
        }

        pub fn poll(&self, window_hidden: bool, is_streaming: bool) -> Option<TrayAction> {
            let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
            let mut open_menu = false;
            let mut left_clicked = false;

            unsafe {
                while PeekMessageW(&mut msg, self.msg_hwnd, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_TRAYICON {
                        let ev = (msg.lParam.0 as u32) & 0xFFFF;
                        match ev {
                            WM_LBUTTONUP | WM_LBUTTONDBLCLK => left_clicked = true,
                            WM_RBUTTONUP => open_menu = true,
                            _ => {}
                        }
                    }
                }
            }

            if left_clicked {
                return Some(if window_hidden {
                    TrayAction::ShowWindow
                } else {
                    TrayAction::ShowWindow
                });
            }

            if open_menu {
                if let Some(act) = self.show_context_menu(window_hidden, is_streaming) {
                    return Some(act);
                }
            }
            None
        }

        fn show_context_menu(&self, window_hidden: bool, is_streaming: bool) -> Option<TrayAction> {
            unsafe {
                let hmenu = CreatePopupMenu().ok()?;
                let toggle_label = if window_hidden {
                    w!("Open PirateCam")
                } else {
                    w!("Hide to System Tray")
                };
                let _ = AppendMenuW(hmenu, MF_STRING, TRAY_CMD_TOGGLE_WIN, toggle_label);
                let stop_flags = if is_streaming {
                    MF_STRING
                } else {
                    MF_STRING | MF_GRAYED
                };
                let _ = AppendMenuW(hmenu, stop_flags, TRAY_CMD_STOP_STREAM, w!("Stop Camera Stream"));
                let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(hmenu, MF_STRING, TRAY_CMD_QUIT, w!("Quit PirateCam"));

                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = SetForegroundWindow(self.msg_hwnd);
                let cmd = TrackPopupMenu(
                    hmenu,
                    TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD | TPM_NONOTIFY,
                    pt.x,
                    pt.y,
                    0,
                    self.msg_hwnd,
                    None,
                );
                let _ = PostMessageW(self.msg_hwnd, WM_NULL, WPARAM(0), LPARAM(0));
                let _ = DestroyMenu(hmenu);

                match cmd.0 as usize {
                    TRAY_CMD_TOGGLE_WIN => Some(if window_hidden {
                        TrayAction::ShowWindow
                    } else {
                        TrayAction::HideWindow
                    }),
                    TRAY_CMD_STOP_STREAM => Some(TrayAction::StopStream),
                    TRAY_CMD_QUIT => Some(TrayAction::QuitApp),
                    _ => None,
                }
            }
        }
    }

    impl Drop for SystemTray {
        fn drop(&mut self) {
            unsafe {
                if self.added {
                    let nid = NOTIFYICONDATAW {
                        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                        hWnd: self.msg_hwnd,
                        uID: 1,
                        ..Default::default()
                    };
                    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                }
                if let Some(icon) = self.hicon.take() {
                    let _ = DestroyIcon(icon);
                }
                let _ = DestroyWindow(self.msg_hwnd);
            }
        }
    }

    unsafe extern "system" fn enum_own_window_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == unsafe { GetCurrentProcessId() } {
            let mut title = [0u16; 64];
            let len = unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(hwnd, &mut title)
            };
            if len > 0 {
                let s = String::from_utf16_lossy(&title[..len as usize]);
                if s.contains("PirateCam") && !s.contains("Tray") {
                    let out = lparam.0 as *mut isize;
                    unsafe { *out = hwnd.0 as isize };
                    return BOOL(0);
                }
            }
        }
        BOOL(1)
    }

    pub fn find_main_hwnd() -> Option<isize> {
        let mut found: isize = 0;
        unsafe {
            let _ = EnumWindows(Some(enum_own_window_cb), LPARAM(&mut found as *mut isize as isize));
        }
        if found != 0 { Some(found) } else { None }
    }

    pub fn set_main_window_hidden(hwnd_raw: Option<isize>, hide: bool) {
        let raw = hwnd_raw.or_else(find_main_hwnd);
        let Some(raw) = raw else { return };
        let hwnd = HWND(raw as *mut _);
        unsafe {
            if hide {
                let _ = ShowWindow(hwnd, SW_HIDE);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOW);
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }

    fn read_reg_default_str(root: windows::Win32::System::Registry::HKEY, subkey: &str, value_name: Option<&str>) -> Option<String> {
        let subkey_w = wide_null(subkey);
        let mut hkey = Default::default();
        let open = unsafe { RegOpenKeyExW(root, PCWSTR(subkey_w.as_ptr()), 0, KEY_READ, &mut hkey) };
        if open.is_err() {
            return None;
        }
        let val_w = value_name.map(wide_null);
        let val_ptr = val_w.as_ref().map(|v| PCWSTR(v.as_ptr())).unwrap_or(PCWSTR::null());
        let mut buf = [0u8; 2048];
        let mut len = buf.len() as u32;
        let q = unsafe { RegQueryValueExW(hkey, val_ptr, None, None, Some(buf.as_mut_ptr()), Some(&mut len)) };
        unsafe { let _ = RegCloseKey(hkey); }
        if q.is_err() || len < 2 {
            return None;
        }
        let u16_len = (len as usize) / 2;
        let words: Vec<u16> = buf[..u16_len * 2]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&w| w != 0)
            .collect();
        Some(String::from_utf16_lossy(&words))
    }

    pub fn check_vcam_registration() -> (bool, String) {
        let dll = read_reg_default_str(
            HKEY_LOCAL_MACHINE,
            "Software\\Classes\\CLSID\\{F4EEC44D-81A2-4C9B-B771-465245454341}\\InprocServer32",
            None,
        )
        .or_else(|| {
            read_reg_default_str(
                HKEY_CLASSES_ROOT,
                "CLSID\\{F4EEC44D-81A2-4C9B-B771-465245454341}\\InprocServer32",
                None,
            )
        });
        let inst = read_reg_default_str(
            HKEY_LOCAL_MACHINE,
            "Software\\Classes\\CLSID\\{860BB310-5D01-11d0-BD3B-00A0C911CE86}\\Instance\\PirateCam",
            Some("FriendlyName"),
        )
        .or_else(|| {
            read_reg_default_str(
                HKEY_CLASSES_ROOT,
                "CLSID\\{860BB310-5D01-11d0-BD3B-00A0C911CE86}\\Instance\\PirateCam",
                Some("FriendlyName"),
            )
        });

        match (dll, inst) {
            (Some(p), Some(fn_name)) if std::path::Path::new(&p).exists() => {
                (true, format!("Registered as \"{fn_name}\" (YUY2 + RGB32)"))
            }
            (Some(p), _) => (false, format!("DLL missing at {p} — click Repair")),
            _ => (false, "Not registered — click Repair to enable in OBS & Discord".into()),
        }
    }

    pub fn register_vcam_elevated() -> Result<(), String> {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("."));
        let candidates = [
            exe_dir.join("freecam_vcam.dll"),
            PathBuf::from("G:\\Software\\PirateCam\\freecam_vcam.dll"),
            PathBuf::from("dist\\windows\\freecam_vcam.dll"),
            PathBuf::from("target\\build_out\\release\\freecam_vcam.dll"),
        ];
        let dll_path = candidates
            .into_iter()
            .find(|p| p.exists())
            .ok_or_else(|| "freecam_vcam.dll not found next to PirateCam.exe".to_string())?;
        let args = wide_null(&format!("/s \"{}\"", dll_path.display()));
        let res = unsafe {
            ShellExecuteW(
                None,
                w!("runas"),
                w!("regsvr32.exe"),
                PCWSTR(args.as_ptr()),
                None,
                SW_HIDE,
            )
        };
        if (res.0 as isize) <= 32 {
            return Err("UAC elevation was cancelled or failed".into());
        }
        Ok(())
    }
}

#[cfg(windows)]
pub use win_tray::{
    SystemTray, TrayAction, check_vcam_registration, find_main_hwnd, register_vcam_elevated,
    set_main_window_hidden,
};

#[cfg(not(windows))]
mod fallback_tray {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum TrayAction {
        ShowWindow,
        HideWindow,
        StopStream,
        QuitApp,
    }
    pub struct SystemTray;
    impl SystemTray {
        pub fn new() -> Option<Self> { None }
        pub fn update_tooltip(&self, _: &str) {}
        pub fn poll(&self, _: bool, _: bool) -> Option<TrayAction> { None }
    }
    pub fn find_main_hwnd() -> Option<isize> { None }
    pub fn set_main_window_hidden(_: Option<isize>, _: bool) {}
    pub fn check_vcam_registration() -> (bool, String) { (false, "Windows only".into()) }
    pub fn register_vcam_elevated() -> Result<(), String> { Err("Windows only".into()) }
}

#[cfg(not(windows))]
pub use fallback_tray::*;
