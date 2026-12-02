//! Native Win32 System Tray integration & Virtual Camera registration utilities.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMenuEntry {
    Quit(&'static str),
}

pub(crate) const TRAY_MENU_LAYOUT: &[TrayMenuEntry] = &[TrayMenuEntry::Quit("Quit")];

/// Pure helper: clamps the popup rectangle inside a monitor work area so it never clips off-screen.
pub(crate) fn clamp_popup_origin(
    cursor_x: i32,
    cursor_y: i32,
    win_w: i32,
    win_h: i32,
    work_left: i32,
    work_top: i32,
    work_right: i32,
    work_bottom: i32,
) -> (i32, i32) {
    let margin = 6;
    let max_x = (work_right - win_w - margin).max(work_left + margin);
    let max_y = (work_bottom - win_h - margin).max(work_top + margin);
    let x = cursor_x.clamp(work_left + margin, max_x);
    let y = (cursor_y - win_h - 6).clamp(work_top + margin, max_y);
    (x, y)
}

/// Returns true when `cover` completely covers `target` (within 2px window border tolerance).
pub(crate) fn rect_covers_target(
    cover: (i32, i32, i32, i32),
    target: (i32, i32, i32, i32),
) -> bool {
    let (cl, ct, cr, cb) = cover;
    let (tl, tt, tr, tb) = target;
    if cr <= cl || cb <= ct || tr <= tl || tb <= tt {
        return false;
    }
    cl <= tl + 2 && ct <= tt + 2 && cr >= tr - 2 && cb >= tb - 2
}

#[cfg(windows)]
mod win_tray {
    use super::{TRAY_MENU_LAYOUT, TrayMenuEntry, clamp_popup_origin, rect_covers_target};
    use std::collections::VecDeque;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::{Arc, Mutex};

    use windows::Win32::Foundation::{
        BOOL, COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
    };
    use windows::Win32::Graphics::Dwm::{
        DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_USE_IMMERSIVE_DARK_MODE,
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmGetWindowAttribute, DwmSetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
        CreateBitmap, CreateDIBSection, CreateFontW, CreatePen, CreateSolidBrush, DIB_RGB_COLORS,
        DEFAULT_CHARSET, DEFAULT_PITCH, DT_LEFT, DT_SINGLELINE, DT_VCENTER, DeleteObject,
        DrawTextW, EndPaint, FF_SWISS, FillRect, GetMonitorInfoW, HBITMAP, HFONT, InvalidateRect,
        MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
        PS_SOLID, RoundRect, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Registry::{
        HKEY_CLASSES_ROOT, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegOpenKeyExW,
        RegQueryValueExW,
    };
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::Controls::WM_MOUSELEAVE;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE, VK_RETURN, VK_SPACE,
    };
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
        ShellExecuteW, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CS_DROPSHADOW, CreateIconIndirect, CreateWindowExW, DefWindowProcW, DestroyIcon,
        DestroyWindow, DispatchMessageW, EnumWindows, GW_HWNDPREV, GWL_EXSTYLE, GWLP_USERDATA,
        GetClientRect, GetCursorPos, GetLayeredWindowAttributes, GetMessageW, GetSystemMetrics,
        GetWindow, GetWindowLongPtrW, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId,
        HICON, HWND_MESSAGE, ICONINFO, IDC_ARROW, IsIconic, IsWindowVisible,
        LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA, LWA_COLORKEY, LoadCursorW, MSG, PostMessageW,
        PostQuitMessage, RegisterClassW, SM_CXSCREEN, SM_CYSCREEN, SW_HIDE, SW_RESTORE, SW_SHOW,
        SetForegroundWindow, SetWindowLongPtrW, ShowWindow, ShowWindowAsync, WA_INACTIVE,
        WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY,
        WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT,
        WM_RBUTTONUP, WM_USER, WNDCLASSW, WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };
    use windows_core::{PCWSTR, w};

    const WM_TRAYICON: u32 = WM_USER + 42;
    const WM_TRAY_SHUTDOWN: u32 = WM_USER + 43;

    // BGR COLORREF values matching Windows 11 / Discord dark floating menu
    const MENU_BG: u32 = 0x0022_1F1F; // #1F1F22
    const MENU_HOVER: u32 = 0x0037_3131; // #313137
    const MENU_PRESSED: u32 = 0x0044_3D3D; // #3D3D44
    const MENU_TEXT: u32 = 0x00FF_FFFF; // #FFFFFF

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum TrayAction {
        ShowWindow,
        QuitApp,
    }

    fn wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    fn wide_chars(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().collect()
    }

    fn scale_px(px: i32, dpi: u32) -> i32 {
        (px * dpi as i32 + 48) / 96
    }

    fn delete_tray_icon_once(hwnd_raw: isize, icon_removed: &AtomicBool) {
        if hwnd_raw == 0 || icon_removed.swap(true, Ordering::SeqCst) {
            return;
        }
        let del_nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: HWND(hwnd_raw as *mut _),
            uID: 1,
            ..Default::default()
        };
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &del_nid);
        }
    }

    fn make_menu_font(dpi: u32) -> HFONT {
        let height = -((10 * dpi as i32) / 72);
        let face = wide_null("Segoe UI");
        unsafe {
            CreateFontW(
                height,
                0,
                0,
                0,
                400,
                0,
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

    struct TrayWindowState {
        msg_hwnd: isize,
        actions: Arc<Mutex<VecDeque<TrayAction>>>,
        quit_requested: Arc<AtomicBool>,
        icon_removed: Arc<AtomicBool>,
        repaint_ctx: Option<egui::Context>,
        hinst: HINSTANCE,
        popup_hwnd: AtomicIsize,
    }

    impl TrayWindowState {
        fn push_show_window(&self) {
            if let Ok(mut q) = self.actions.lock() {
                q.push_back(TrayAction::ShowWindow);
            }
            if let Some(ref ctx) = self.repaint_ctx {
                ctx.request_repaint();
            }
            // Use ShowWindowAsync (never blocking cross-thread ShowWindow) so tray thread cannot deadlock
            if let Some(raw) = find_main_hwnd() {
                let hwnd = HWND(raw as *mut _);
                unsafe {
                    let _ = ShowWindowAsync(hwnd, SW_SHOW);
                    if IsIconic(hwnd).as_bool() {
                        let _ = ShowWindowAsync(hwnd, SW_RESTORE);
                    }
                    let _ = SetForegroundWindow(hwnd);
                }
            }
        }

        /// Must be called ONLY AFTER the popup window has already been destroyed,
        /// so no synchronous cross-thread WM_ACTIVATE message can collide with app shutdown.
        fn trigger_quit(&self) {
            delete_tray_icon_once(self.msg_hwnd, &self.icon_removed);
            self.quit_requested.store(true, Ordering::SeqCst);
            if let Ok(mut q) = self.actions.lock() {
                q.push_back(TrayAction::QuitApp);
            }
            if let Some(ref ctx) = self.repaint_ctx {
                ctx.request_repaint();
            }
            if let Some(raw) = find_main_hwnd() {
                unsafe {
                    let _ = PostMessageW(HWND(raw as *mut _), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            unsafe {
                PostQuitMessage(0);
            }
        }

        fn close_popup(&self) {
            let raw = self.popup_hwnd.swap(0, Ordering::SeqCst);
            if raw != 0 {
                unsafe {
                    let _ = DestroyWindow(HWND(raw as *mut _));
                }
            }
        }
    }

    struct PopupMenuState {
        tray_state: *const TrayWindowState,
        dpi: u32,
        font: HFONT,
        hovered: AtomicBool,
        pressed: AtomicBool,
        closing: AtomicBool,
    }

    fn quit_item_rect(client: &RECT, dpi: u32) -> RECT {
        let pad = scale_px(5, dpi);
        RECT {
            left: client.left + pad,
            top: client.top + pad,
            right: client.right - pad,
            bottom: client.bottom - pad,
        }
    }

    fn pt_in_rect(rc: &RECT, x: i32, y: i32) -> bool {
        x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
    }

    /// Safely destroys the popup first (guarding against recursive WM_ACTIVATE), then optionally triggers Quit.
    fn dismiss_popup(hwnd: HWND, pstate: &PopupMenuState, should_quit: bool) {
        if pstate.closing.swap(true, Ordering::SeqCst) {
            return;
        }
        let tray_state_ptr = pstate.tray_state;
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        // `pstate` is freed by WM_DESTROY inside DestroyWindow above — do not touch `pstate` below.
        if should_quit && !tray_state_ptr.is_null() {
            unsafe {
                (*tray_state_ptr).trigger_quit();
            }
        }
    }

    unsafe extern "system" fn popup_menu_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PopupMenuState };
        match msg {
            WM_PAINT => {
                if ptr.is_null() {
                    return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
                }
                let pstate = unsafe { &*ptr };
                let mut ps = PAINTSTRUCT::default();
                let mut client = RECT::default();
                unsafe {
                    let _ = GetClientRect(hwnd, &mut client);
                    let hdc = BeginPaint(hwnd, &mut ps);

                    let bg_brush = CreateSolidBrush(COLORREF(MENU_BG));
                    FillRect(hdc, &client, bg_brush);
                    let _ = DeleteObject(bg_brush);

                    let item_rc = quit_item_rect(&client, pstate.dpi);
                    let is_hovered = pstate.hovered.load(Ordering::SeqCst);
                    let is_pressed = pstate.pressed.load(Ordering::SeqCst);
                    if is_hovered || is_pressed {
                        let fill_col = if is_pressed { MENU_PRESSED } else { MENU_HOVER };
                        let pill_brush = CreateSolidBrush(COLORREF(fill_col));
                        let pill_pen = CreatePen(PS_SOLID, 1, COLORREF(fill_col));
                        let ob = SelectObject(hdc, pill_brush);
                        let op = SelectObject(hdc, pill_pen);
                        let r = scale_px(6, pstate.dpi);
                        let _ = RoundRect(
                            hdc,
                            item_rc.left,
                            item_rc.top,
                            item_rc.right,
                            item_rc.bottom,
                            r,
                            r,
                        );
                        SelectObject(hdc, ob);
                        SelectObject(hdc, op);
                        let _ = DeleteObject(pill_brush);
                        let _ = DeleteObject(pill_pen);
                    }

                    let old_f = SelectObject(hdc, pstate.font);
                    SetBkMode(hdc, TRANSPARENT);
                    SetTextColor(hdc, COLORREF(MENU_TEXT));
                    let label = match TRAY_MENU_LAYOUT.first() {
                        Some(TrayMenuEntry::Quit(s)) => *s,
                        None => "Quit",
                    };
                    let mut w_label = wide_chars(label);
                    let mut text_rc = RECT {
                        left: item_rc.left + scale_px(14, pstate.dpi),
                        top: item_rc.top,
                        right: item_rc.right - scale_px(10, pstate.dpi),
                        bottom: item_rc.bottom,
                    };
                    DrawTextW(
                        hdc,
                        &mut w_label,
                        &mut text_rc,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                    );
                    SelectObject(hdc, old_f);
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                if !ptr.is_null() {
                    let pstate = unsafe { &*ptr };
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    let mut client = RECT::default();
                    unsafe {
                        let _ = GetClientRect(hwnd, &mut client);
                    }
                    let item_rc = quit_item_rect(&client, pstate.dpi);
                    let inside = pt_in_rect(&item_rc, x, y);
                    let prev = pstate.hovered.swap(inside, Ordering::SeqCst);
                    if inside && !prev {
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        unsafe {
                            let _ = TrackMouseEvent(&mut tme);
                        }
                    }
                    if inside != prev {
                        unsafe {
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                if !ptr.is_null() {
                    let pstate = unsafe { &*ptr };
                    let was_h = pstate.hovered.swap(false, Ordering::SeqCst);
                    let was_p = pstate.pressed.swap(false, Ordering::SeqCst);
                    if was_h || was_p {
                        unsafe {
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                if !ptr.is_null() {
                    let pstate = unsafe { &*ptr };
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    let mut client = RECT::default();
                    unsafe {
                        let _ = GetClientRect(hwnd, &mut client);
                    }
                    let item_rc = quit_item_rect(&client, pstate.dpi);
                    if pt_in_rect(&item_rc, x, y) {
                        pstate.pressed.store(true, Ordering::SeqCst);
                        unsafe {
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONUP | WM_RBUTTONUP => {
                if !ptr.is_null() {
                    let pstate = unsafe { &*ptr };
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    let mut client = RECT::default();
                    unsafe {
                        let _ = GetClientRect(hwnd, &mut client);
                    }
                    let item_rc = quit_item_rect(&client, pstate.dpi);
                    let clicked_quit = pt_in_rect(&item_rc, x, y);
                    dismiss_popup(hwnd, pstate, clicked_quit);
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                if vk == VK_ESCAPE.0 && !ptr.is_null() {
                    let pstate = unsafe { &*ptr };
                    dismiss_popup(hwnd, pstate, false);
                    return LRESULT(0);
                }
                if (vk == VK_RETURN.0 || vk == VK_SPACE.0) && !ptr.is_null() {
                    let pstate = unsafe { &*ptr };
                    dismiss_popup(hwnd, pstate, true);
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_ACTIVATE => {
                if (wparam.0 & 0xFFFF) == WA_INACTIVE as usize && !ptr.is_null() {
                    let pstate = unsafe { &*ptr };
                    dismiss_popup(hwnd, pstate, false);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                if !ptr.is_null() {
                    let pstate = unsafe { Box::from_raw(ptr) };
                    if !pstate.tray_state.is_null() {
                        let tstate = unsafe { &*pstate.tray_state };
                        let _ = tstate.popup_hwnd.compare_exchange(
                            hwnd.0 as isize,
                            0,
                            Ordering::SeqCst,
                            Ordering::SeqCst,
                        );
                    }
                    unsafe {
                        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                        let _ = DeleteObject(pstate.font);
                    }
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn show_quit_context_menu(state: &TrayWindowState) {
        state.close_popup();

        let cls_name = w!("PirateCamTrayPopupMenuWnd");
        unsafe {
            let wc = WNDCLASSW {
                style: CS_DROPSHADOW,
                lpfnWndProc: Some(popup_menu_wnd_proc),
                hInstance: state.hinst,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: cls_name,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);

            let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let work = if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                mi.rcWork
            } else {
                RECT {
                    left: 0,
                    top: 0,
                    right: GetSystemMetrics(SM_CXSCREEN),
                    bottom: GetSystemMetrics(SM_CYSCREEN),
                }
            };

            // Create offscreen first to query exact per-monitor DPI, then position cleanly
            let Ok(popup) = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                cls_name,
                w!(""),
                WS_POPUP | WS_CLIPSIBLINGS,
                0,
                0,
                140,
                44,
                None,
                None,
                state.hinst,
                None,
            ) else {
                return;
            };

            let dpi = {
                let d = GetDpiForWindow(popup);
                if d == 0 { 96 } else { d }
            };
            let win_w = scale_px(136, dpi);
            let win_h = scale_px(44, dpi);
            let (x, y) = clamp_popup_origin(
                pt.x,
                pt.y,
                win_w,
                win_h,
                work.left,
                work.top,
                work.right,
                work.bottom,
            );

            // Windows 11 native dark rounded corners + dark DWM border
            let dark_mode: BOOL = BOOL(1);
            let _ = DwmSetWindowAttribute(
                popup,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark_mode as *const _ as *const _,
                std::mem::size_of_val(&dark_mode) as u32,
            );
            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                popup,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as *const _,
                std::mem::size_of_val(&corner) as u32,
            );

            let pstate = Box::new(PopupMenuState {
                tray_state: state as *const TrayWindowState,
                dpi,
                font: make_menu_font(dpi),
                hovered: AtomicBool::new(false),
                pressed: AtomicBool::new(false),
                closing: AtomicBool::new(false),
            });
            SetWindowLongPtrW(popup, GWLP_USERDATA, Box::into_raw(pstate) as isize);
            state.popup_hwnd.store(popup.0 as isize, Ordering::SeqCst);

            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                popup,
                None,
                x,
                y,
                win_w,
                win_h,
                windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
            );
            let _ = ShowWindow(popup, SW_SHOW);
            let _ = SetForegroundWindow(popup);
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
                            state.close_popup();
                            state.push_show_window();
                        }
                        WM_RBUTTONUP | WM_CONTEXTMENU => {
                            show_quit_context_menu(state);
                        }
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            WM_TRAY_SHUTDOWN => {
                if !ptr.is_null() {
                    let state = unsafe { &*ptr };
                    state.close_popup();
                }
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
        quit_requested: Arc<AtomicBool>,
        icon_removed: Arc<AtomicBool>,
    }

    impl SystemTray {
        pub fn new(repaint_ctx: Option<egui::Context>) -> Option<Self> {
            let actions = Arc::new(Mutex::new(VecDeque::new()));
            let quit_requested = Arc::new(AtomicBool::new(false));
            let icon_removed = Arc::new(AtomicBool::new(false));
            let msg_hwnd = Arc::new(AtomicIsize::new(0));
            let (tx, rx) = std::sync::mpsc::channel::<bool>();

            let actions_bg = Arc::clone(&actions);
            let quit_bg = Arc::clone(&quit_requested);
            let removed_bg = Arc::clone(&icon_removed);
            let hwnd_bg = Arc::clone(&msg_hwnd);

            let spawn_ok = std::thread::Builder::new()
                .name("piratecam-tray".into())
                .spawn(move || {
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

                    let state = Box::new(TrayWindowState {
                        msg_hwnd: hwnd.0 as isize,
                        actions: actions_bg,
                        quit_requested: quit_bg,
                        icon_removed: Arc::clone(&removed_bg),
                        repaint_ctx,
                        hinst,
                        popup_hwnd: AtomicIsize::new(0),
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

                    hwnd_bg.store(0, Ordering::SeqCst);
                    if added {
                        delete_tray_icon_once(hwnd.0 as isize, &removed_bg);
                    }
                    unsafe {
                        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                        if let Some(icon) = hicon {
                            let _ = DestroyIcon(icon);
                        }
                        let boxed_state = Box::from_raw(state_ptr);
                        boxed_state.close_popup();
                        let _ = DestroyWindow(hwnd);
                    }
                })
                .is_ok();

            if spawn_ok && rx.recv().unwrap_or(false) {
                Some(Self {
                    msg_hwnd,
                    actions,
                    quit_requested,
                    icon_removed,
                })
            } else {
                None
            }
        }

        pub fn is_quit_requested(&self) -> bool {
            self.quit_requested.load(Ordering::SeqCst)
        }

        #[allow(dead_code)]
        pub fn update_tooltip(&self, status_text: &str) {
            let raw = self.msg_hwnd.load(Ordering::SeqCst);
            if raw == 0 || self.icon_removed.load(Ordering::SeqCst) {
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
            // Remove the tray icon immediately without ever calling thread::join()
            // on the main Win32 UI thread (which would deadlock with cross-thread DestroyWindow).
            let raw = self.msg_hwnd.swap(0, Ordering::SeqCst);
            if raw != 0 {
                delete_tray_icon_once(raw, &self.icon_removed);
                unsafe {
                    let _ = PostMessageW(
                        HWND(raw as *mut _),
                        WM_TRAY_SHUTDOWN,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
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

    pub fn is_main_window_visible(hwnd_raw: Option<isize>) -> bool {
        let Some(raw) = hwnd_raw.or_else(find_main_hwnd) else {
            return false;
        };
        unsafe { IsWindowVisible(HWND(raw as *mut _)).as_bool() }
    }

    pub fn is_main_window_minimized(hwnd_raw: Option<isize>) -> bool {
        let Some(raw) = hwnd_raw else {
            return false;
        };
        let hwnd = HWND(raw as *mut _);
        unsafe { !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() }
    }

    fn effective_window_rect(hwnd: HWND) -> Option<RECT> {
        let mut rect = RECT::default();
        let got_dwm = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut rect as *mut RECT).cast(),
                std::mem::size_of::<RECT>() as u32,
            )
            .is_ok()
        };
        if !got_dwm && unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
            return None;
        }
        Some(rect)
    }

    pub fn is_main_window_occluded(hwnd_raw: Option<isize>) -> bool {
        let Some(raw) = hwnd_raw else {
            return false;
        };
        let hwnd = HWND(raw as *mut _);
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return true;
            }
            let Some(target_rc) = effective_window_rect(hwnd) else {
                return false;
            };
            if target_rc.right <= target_rc.left || target_rc.bottom <= target_rc.top {
                return true;
            }
            let target = (
                target_rc.left,
                target_rc.top,
                target_rc.right,
                target_rc.bottom,
            );

            let mut cur_opt = GetWindow(hwnd, GW_HWNDPREV).ok();
            for _ in 0..256 {
                let Some(cur) = cur_opt else {
                    break;
                };
                if cur.0.is_null() {
                    break;
                }
                let next_opt = GetWindow(cur, GW_HWNDPREV).ok();
                if IsWindowVisible(cur).as_bool() && !IsIconic(cur).as_bool() {
                    let ex = GetWindowLongW(cur, GWL_EXSTYLE) as u32;
                    let skip_style =
                        (ex & (WS_EX_TOOLWINDOW.0 | WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0)) != 0;
                    if !skip_style {
                        let mut skip_layered = false;
                        if (ex & WS_EX_LAYERED.0) != 0 {
                            let mut alpha = 0u8;
                            let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
                            if GetLayeredWindowAttributes(cur, None, Some(&mut alpha), Some(&mut flags))
                                .is_err()
                                || (flags.0 & LWA_COLORKEY.0) != 0
                                || (flags.0 & LWA_ALPHA.0) == 0
                                || alpha < 255
                            {
                                skip_layered = true;
                            }
                        }
                        if !skip_layered {
                            let mut cloaked = 0u32;
                            let is_cloaked = DwmGetWindowAttribute(
                                cur,
                                DWMWA_CLOAKED,
                                (&mut cloaked as *mut u32).cast(),
                                std::mem::size_of::<u32>() as u32,
                            )
                            .is_ok()
                                && cloaked != 0;
                            if !is_cloaked {
                                if let Some(r) = effective_window_rect(cur) {
                                    if rect_covers_target((r.left, r.top, r.right, r.bottom), target) {
                                        return true;
                                    }
                                }
                            }
                        }
                    }
                }
                cur_opt = next_opt;
            }
        }
        false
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
    SystemTray, TrayAction, check_vcam_registration, find_main_hwnd, is_main_window_minimized,
    is_main_window_occluded, is_main_window_visible, register_vcam_elevated,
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
        pub fn is_quit_requested(&self) -> bool {
            false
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
    pub fn is_main_window_visible(_: Option<isize>) -> bool {
        true
    }
    pub fn is_main_window_minimized(_: Option<isize>) -> bool {
        false
    }
    pub fn is_main_window_occluded(_: Option<isize>) -> bool {
        false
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
    use super::{TRAY_MENU_LAYOUT, TrayMenuEntry, clamp_popup_origin, rect_covers_target};

    #[test]
    fn tray_menu_contains_only_quit() {
        assert_eq!(TRAY_MENU_LAYOUT, &[TrayMenuEntry::Quit("Quit")]);
    }

    #[test]
    fn popup_origin_clamps_inside_monitor_work_area() {
        let (x, y) = clamp_popup_origin(1915, 1070, 136, 44, 0, 0, 1920, 1040);
        assert_eq!(x, 1920 - 136 - 6);
        assert_eq!(y, 1040 - 44 - 6);

        let (x2, y2) = clamp_popup_origin(2, 10, 136, 44, 0, 0, 1920, 1040);
        assert_eq!(x2, 6);
        assert_eq!(y2, 6);
    }

    #[test]
    fn rect_covers_target_handles_exact_tolerance_and_partial_overlap() {
        let target = (100, 100, 1380, 840);
        assert!(rect_covers_target((0, 0, 1920, 1040), target));
        assert!(rect_covers_target((102, 102, 1378, 838), target));
        assert!(!rect_covers_target((110, 100, 1380, 840), target));
        assert!(!rect_covers_target((100, 100, 900, 840), target));
        assert!(!rect_covers_target((0, 0, 0, 0), target));
    }
}
