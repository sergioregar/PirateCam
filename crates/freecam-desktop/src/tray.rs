//! Native Win32 System Tray integration & Virtual Camera registration utilities.

/// Pure helper: converts straight RGBA8 pixels to premultiplied BGRA8 for Win32 32bpp ARGB menu bitmaps.
pub(crate) fn premultiply_rgba_to_bgra(rgba: &[u8], dst_bgra: &mut [u8]) {
    for (s, d) in rgba.chunks_exact(4).zip(dst_bgra.chunks_exact_mut(4)) {
        let a = s[3] as u32;
        d[0] = ((s[2] as u32 * a + 127) / 255) as u8;
        d[1] = ((s[1] as u32 * a + 127) / 255) as u8;
        d[2] = ((s[0] as u32 * a + 127) / 255) as u8;
        d[3] = s[3];
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMenuEntry {
    Header(&'static str),
    Separator,
    Quit(&'static str),
}

pub(crate) const TRAY_MENU_LAYOUT: &[TrayMenuEntry] = &[
    TrayMenuEntry::Header("PirateCam"),
    TrayMenuEntry::Separator,
    TrayMenuEntry::Quit("Quit PirateCam"),
];

#[cfg(windows)]
mod win_tray {
    use super::{TRAY_MENU_LAYOUT, TrayMenuEntry, premultiply_rgba_to_bgra};
    use std::collections::VecDeque;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;

    use windows::Win32::Foundation::{BOOL, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
        DeleteObject, HBITMAP,
    };
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Registry::{
        HKEY_CLASSES_ROOT, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegOpenKeyExW,
        RegQueryValueExW,
    };
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
        ShellExecuteW, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
        DestroyMenu, DestroyWindow, DispatchMessageW, EnumWindows, GWLP_USERDATA, GetCursorPos,
        GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GetWindowThreadProcessId, HICON,
        HWND_MESSAGE, ICONINFO, InsertMenuItemW, IsIconic, MENUINFO, MENUITEMINFOW, MFS_DISABLED,
        MFS_ENABLED, MFS_GRAYED, MFT_SEPARATOR, MIIM_BITMAP, MIIM_FTYPE, MIIM_ID, MIIM_STATE,
        MIIM_STRING, MIM_STYLE, MNS_CHECKORBMP, MSG, PostMessageW, PostQuitMessage,
        RegisterClassW, SM_CXSMICON, SW_HIDE, SW_RESTORE, SW_SHOW, SetForegroundWindow,
        SetMenuInfo, SetWindowLongPtrW, ShowWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY,
        TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WINDOW_EX_STYLE, WINDOW_STYLE,
        WM_CONTEXTMENU, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WM_USER, WNDCLASSW,
    };
    use windows_core::{PCSTR, PCWSTR, PWSTR, w};

    const WM_TRAYICON: u32 = WM_USER + 42;
    const WM_TRAY_SHUTDOWN: u32 = WM_USER + 43;
    const TRAY_CMD_HEADER: u32 = 1000;
    const TRAY_CMD_QUIT: u32 = 1003;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum TrayAction {
        ShowWindow,
        QuitApp,
    }

    fn wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    /// Enables native Windows 10/11 dark-mode rounded popup menus (matching Discord's tray menu).
    fn enable_win_dark_menus() {
        unsafe {
            if let Ok(uxtheme) = LoadLibraryW(w!("uxtheme.dll")) {
                // Ordinal 135: SetPreferredAppMode(ForceDark = 2)
                if let Some(proc_fn) = GetProcAddress(uxtheme, PCSTR(135usize as *const u8)) {
                    let set_preferred: extern "system" fn(i32) -> i32 = std::mem::transmute(proc_fn);
                    let _ = set_preferred(2);
                }
                // Ordinal 136: FlushMenuThemes()
                if let Some(proc_fn) = GetProcAddress(uxtheme, PCSTR(136usize as *const u8)) {
                    let flush: extern "system" fn() = std::mem::transmute(proc_fn);
                    flush();
                }
            }
        }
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
            unsafe {
                let _ = DeleteObject(hbm_color);
            }
            return None;
        }

        let px_count = (width as usize) * (height as usize);
        let dst = unsafe { std::slice::from_raw_parts_mut(bits as *mut u8, px_count * 4) };
        for (s, d) in rgba[..px_count * 4]
            .chunks_exact(4)
            .zip(dst.chunks_exact_mut(4))
        {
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

    /// Creates a 32bpp premultiplied ARGB `HBITMAP` for crisp transparent icons inside Win32 menus.
    fn create_premultiplied_hbitmap_from_rgba(
        rgba: &[u8],
        width: u32,
        height: u32,
    ) -> Option<HBITMAP> {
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
        let hbm: HBITMAP = unsafe {
            CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?
        };
        if bits.is_null() {
            unsafe {
                let _ = DeleteObject(hbm);
            }
            return None;
        }
        let px_count = (width as usize) * (height as usize);
        let dst = unsafe { std::slice::from_raw_parts_mut(bits as *mut u8, px_count * 4) };
        premultiply_rgba_to_bgra(&rgba[..px_count * 4], dst);
        Some(hbm)
    }

    struct TrayWindowState {
        actions: Arc<Mutex<VecDeque<TrayAction>>>,
        repaint_ctx: Option<egui::Context>,
        hbm_menu_icon: Option<HBITMAP>,
        menu_open: AtomicBool,
    }

    impl TrayWindowState {
        fn push_action(&self, action: TrayAction) {
            if let Ok(mut q) = self.actions.lock() {
                q.push_back(action);
            }
            if let Some(ref ctx) = self.repaint_ctx {
                ctx.request_repaint();
            }
        }
    }

    fn show_quit_context_menu(hwnd: HWND, state: &TrayWindowState) {
        if state.menu_open.swap(true, Ordering::SeqCst) {
            return;
        }
        unsafe {
            let Ok(hmenu) = CreatePopupMenu() else {
                state.menu_open.store(false, Ordering::SeqCst);
                return;
            };

            // Collapse checkmark + bitmap gutter into one crisp column (matches Discord's tray menu)
            let mi = MENUINFO {
                cbSize: std::mem::size_of::<MENUINFO>() as u32,
                fMask: MIM_STYLE,
                dwStyle: MNS_CHECKORBMP,
                ..Default::default()
            };
            let _ = SetMenuInfo(hmenu, &mi);

            let mut wide_buffers: Vec<Vec<u16>> = Vec::with_capacity(TRAY_MENU_LAYOUT.len());
            for (idx, entry) in TRAY_MENU_LAYOUT.iter().enumerate() {
                match *entry {
                    TrayMenuEntry::Header(label) => {
                        wide_buffers.push(wide_null(label));
                        let buf = wide_buffers.last_mut().unwrap();
                        let mut fmask = MIIM_ID | MIIM_STRING | MIIM_STATE;
                        if state.hbm_menu_icon.is_some() {
                            fmask |= MIIM_BITMAP;
                        }
                        let mii = MENUITEMINFOW {
                            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                            fMask: fmask,
                            wID: TRAY_CMD_HEADER,
                            fState: MFS_DISABLED | MFS_GRAYED,
                            dwTypeData: PWSTR(buf.as_mut_ptr()),
                            cch: label.encode_utf16().count() as u32,
                            hbmpItem: state.hbm_menu_icon.unwrap_or_default(),
                            ..Default::default()
                        };
                        let _ = InsertMenuItemW(hmenu, idx as u32, true, &mii);
                    }
                    TrayMenuEntry::Separator => {
                        let mii = MENUITEMINFOW {
                            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                            fMask: MIIM_FTYPE,
                            fType: MFT_SEPARATOR,
                            ..Default::default()
                        };
                        let _ = InsertMenuItemW(hmenu, idx as u32, true, &mii);
                    }
                    TrayMenuEntry::Quit(label) => {
                        wide_buffers.push(wide_null(label));
                        let buf = wide_buffers.last_mut().unwrap();
                        let mii = MENUITEMINFOW {
                            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                            fMask: MIIM_ID | MIIM_STRING | MIIM_STATE,
                            wID: TRAY_CMD_QUIT,
                            fState: MFS_ENABLED,
                            dwTypeData: PWSTR(buf.as_mut_ptr()),
                            cch: label.encode_utf16().count() as u32,
                            ..Default::default()
                        };
                        let _ = InsertMenuItemW(hmenu, idx as u32, true, &mii);
                    }
                }
            }

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                hmenu,
                TPM_LEFTALIGN
                    | TPM_BOTTOMALIGN
                    | TPM_RETURNCMD
                    | TPM_NONOTIFY
                    | TPM_RIGHTBUTTON,
                pt.x,
                pt.y,
                0,
                hwnd,
                None,
            );
            let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(hmenu);
            state.menu_open.store(false, Ordering::SeqCst);

            if cmd.0 as u32 == TRAY_CMD_QUIT {
                state.push_action(TrayAction::QuitApp);
            }
        }
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayWindowState };
        match msg {
            WM_TRAYICON => {
                if !ptr.is_null() {
                    let state = unsafe { &*ptr };
                    let ev = (lparam.0 as u32) & 0xFFFF;
                    match ev {
                        WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                            state.push_action(TrayAction::ShowWindow);
                        }
                        WM_RBUTTONUP | WM_CONTEXTMENU => {
                            show_quit_context_menu(hwnd, state);
                        }
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            WM_TRAY_SHUTDOWN => {
                unsafe {
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    pub struct SystemTray {
        msg_hwnd: Arc<AtomicIsize>,
        actions: Arc<Mutex<VecDeque<TrayAction>>>,
        thread: Option<JoinHandle<()>>,
    }

    impl SystemTray {
        pub fn new(repaint_ctx: Option<egui::Context>) -> Option<Self> {
            let actions = Arc::new(Mutex::new(VecDeque::new()));
            let msg_hwnd = Arc::new(AtomicIsize::new(0));
            let (tx, rx) = std::sync::mpsc::channel::<bool>();

            let actions_bg = Arc::clone(&actions);
            let hwnd_bg = Arc::clone(&msg_hwnd);

            let thread = std::thread::Builder::new()
                .name("piratecam-tray".into())
                .spawn(move || {
                    enable_win_dark_menus();

                    let hmod = match unsafe { GetModuleHandleW(None) } {
                        Ok(h) => h,
                        Err(_) => {
                            let _ = tx.send(false);
                            return;
                        }
                    };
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

                    let hwnd = match unsafe {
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
                    } {
                        Ok(h) => h,
                        Err(_) => {
                            let _ = tx.send(false);
                            return;
                        }
                    };

                    let hicon = crate::ui::decode_piratecam_logo_rgba(32)
                        .and_then(|(rgba, w, h)| create_hicon_from_rgba(&rgba, w, h));

                    let menu_icon_px =
                        (unsafe { GetSystemMetrics(SM_CXSMICON) }).clamp(16, 32) as u32;
                    let hbm_menu_icon = crate::ui::decode_piratecam_logo_rgba(menu_icon_px)
                        .and_then(|(rgba, w, h)| {
                            create_premultiplied_hbitmap_from_rgba(&rgba, w, h)
                        });

                    let state = Box::new(TrayWindowState {
                        actions: actions_bg,
                        repaint_ctx,
                        hbm_menu_icon,
                        menu_open: AtomicBool::new(false),
                    });
                    let state_ptr = Box::into_raw(state);
                    unsafe {
                        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
                    }

                    let mut nid = NOTIFYICONDATAW {
                        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                        hWnd: hwnd,
                        uID: 1,
                        uFlags: NIF_MESSAGE
                            | NIF_TIP
                            | if hicon.is_some() {
                                NIF_ICON
                            } else {
                                Default::default()
                            },
                        uCallbackMessage: WM_TRAYICON,
                        hIcon: hicon.unwrap_or_default(),
                        ..Default::default()
                    };
                    let tip = wide_null("PirateCam — Virtual Camera & Webcam Studio");
                    let copy_len = tip.len().min(nid.szTip.len());
                    nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);

                    let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
                    hwnd_bg.store(hwnd.0 as isize, Ordering::SeqCst);
                    let _ = tx.send(added);

                    if added {
                        let mut msg = MSG::default();
                        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                            unsafe {
                                DispatchMessageW(&msg);
                            }
                        }
                    }

                    // Clean up all Win32/GDI resources on the thread that created them
                    unsafe {
                        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                        if added {
                            let del_nid = NOTIFYICONDATAW {
                                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                                hWnd: hwnd,
                                uID: 1,
                                ..Default::default()
                            };
                            let _ = Shell_NotifyIconW(NIM_DELETE, &del_nid);
                        }
                        if let Some(icon) = hicon {
                            let _ = DestroyIcon(icon);
                        }
                        let boxed_state = Box::from_raw(state_ptr);
                        if let Some(hbm) = boxed_state.hbm_menu_icon {
                            let _ = DeleteObject(hbm);
                        }
                        let _ = DestroyWindow(hwnd);
                    }
                    hwnd_bg.store(0, Ordering::SeqCst);
                })
                .ok()?;

            if rx.recv().unwrap_or(false) {
                Some(Self {
                    msg_hwnd,
                    actions,
                    thread: Some(thread),
                })
            } else {
                let _ = thread.join();
                None
            }
        }

        #[allow(dead_code)]
        pub fn update_tooltip(&self, status_text: &str) {
            let raw = self.msg_hwnd.load(Ordering::SeqCst);
            if raw == 0 {
                return;
            }
            let mut nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: HWND(raw as *mut _),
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

        pub fn poll(&self) -> Option<TrayAction> {
            self.actions.lock().ok()?.pop_front()
        }
    }

    impl Drop for SystemTray {
        fn drop(&mut self) {
            let raw = self.msg_hwnd.load(Ordering::SeqCst);
            if raw != 0 {
                unsafe {
                    let _ = PostMessageW(
                        HWND(raw as *mut _),
                        WM_TRAY_SHUTDOWN,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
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
            let _ = EnumWindows(
                Some(enum_own_window_cb),
                LPARAM(&mut found as *mut isize as isize),
            );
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

    fn read_reg_default_str(
        root: windows::Win32::System::Registry::HKEY,
        subkey: &str,
        value_name: Option<&str>,
    ) -> Option<String> {
        let subkey_w = wide_null(subkey);
        let mut hkey = Default::default();
        let open = unsafe { RegOpenKeyExW(root, PCWSTR(subkey_w.as_ptr()), 0, KEY_READ, &mut hkey) };
        if open.is_err() {
            return None;
        }
        let val_w = value_name.map(wide_null);
        let val_ptr = val_w
            .as_ref()
            .map(|v| PCWSTR(v.as_ptr()))
            .unwrap_or(PCWSTR::null());
        let mut buf = [0u8; 2048];
        let mut len = buf.len() as u32;
        let q = unsafe {
            RegQueryValueExW(
                hkey,
                val_ptr,
                None,
                None,
                Some(buf.as_mut_ptr()),
                Some(&mut len),
            )
        };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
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
            _ => (
                false,
                "Not registered — click Repair to enable in OBS & Discord".into(),
            ),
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
        QuitApp,
    }
    pub struct SystemTray;
    impl SystemTray {
        pub fn new(_: Option<egui::Context>) -> Option<Self> {
            None
        }
        #[allow(dead_code)]
        pub fn update_tooltip(&self, _: &str) {}
        pub fn poll(&self) -> Option<TrayAction> {
            None
        }
    }
    pub fn find_main_hwnd() -> Option<isize> {
        None
    }
    pub fn set_main_window_hidden(_: Option<isize>, _: bool) {}
    pub fn check_vcam_registration() -> (bool, String) {
        (false, "Windows only".into())
    }
    pub fn register_vcam_elevated() -> Result<(), String> {
        Err("Windows only".into())
    }
}

#[cfg(not(windows))]
pub use fallback_tray::*;

#[cfg(test)]
mod tests {
    use super::{TRAY_MENU_LAYOUT, TrayMenuEntry, premultiply_rgba_to_bgra};

    #[test]
    fn tray_menu_contains_header_divider_and_quit_only() {
        assert_eq!(
            TRAY_MENU_LAYOUT,
            &[
                TrayMenuEntry::Header("PirateCam"),
                TrayMenuEntry::Separator,
                TrayMenuEntry::Quit("Quit PirateCam"),
            ]
        );
    }

    #[test]
    fn premultiply_rgba_to_bgra_handles_opaque_transparent_and_half_alpha() {
        let src = [
            255, 100, 50, 255, // opaque
            200, 150, 100, 0,  // fully transparent
            200, 100, 50, 128, // ~50% alpha
        ];
        let mut dst = [0u8; 12];
        premultiply_rgba_to_bgra(&src, &mut dst);

        assert_eq!(&dst[0..4], &[50, 100, 255, 255]);
        assert_eq!(&dst[4..8], &[0, 0, 0, 0]);
        assert_eq!(&dst[8..12], &[25, 50, 100, 128]);
    }
}
