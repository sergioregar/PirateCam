//! Pure Native Win32 GDI User Interface for PirateCam Lite.
//!
//! ZERO OpenGL, ZERO Direct3D, ZERO WebView, ZERO 3D shaders!
//! - Graphite Dark studio aesthetic with crisp custom-drawn Win32 buttons & 1px hairlines.
//! - Responsive resizable layout (WM_SIZE + WM_GETMINMAXINFO).
//! - Companion side-by-side "Camera Settings — PirateCam Lite" OS window.
//! - GPU Usage: ~0.0% - 1.5% with Preview ON, literally 0.0% when Preview is hidden or minimized!

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, COLORONCOLOR, CreateFontW, CreatePen,
    CreateSolidBrush, DIB_RGB_COLORS, DT_CENTER, DT_SINGLELINE, DT_VCENTER, DeleteObject,
    DrawTextW, EndPaint, FW_BOLD, FW_NORMAL, FW_SEMIBOLD, FillRect, HBRUSH, HDC, HFONT,
    HGDIOBJ, HPEN, InvalidateRect, PAINTSTRUCT, PS_SOLID, RoundRect, SRCCOPY, SelectObject,
    SetBkColor, SetBkMode, SetStretchBltMode, SetTextColor, StretchDIBits, TRANSPARENT,
    UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_SELECTED};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BN_CLICKED, BS_AUTOCHECKBOX, BS_OWNERDRAW, CB_ADDSTRING,
    CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWNLIST, CS_HREDRAW,
    CS_VREDRAW, CreateWindowExW, DefWindowProcW, DispatchMessageW, ES_AUTOHSCROLL, ES_PASSWORD,
    GWLP_USERDATA, GetClientRect, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, HMENU, IDC_ARROW, IsIconic, IsWindowVisible, KillTimer,
    LoadCursorW, LoadIconW, MINMAXINFO, MSG, MoveWindow, PostQuitMessage, RegisterClassExW, SM_CXSCREEN,
    SW_HIDE, SW_MINIMIZE, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetTimer,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX,
    WM_CTLCOLORSTATIC, WM_DESTROY, WM_DRAWITEM, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_LBUTTONDOWN,
    WM_PAINT, WM_SETFONT, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_CLIPCHILDREN, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
    WS_VSCROLL,
};
use windows_core::PCWSTR;

use freecam_protocol::camera::{
    CameraCommand, ExposureMode, FocusMode, VideoCodec, WhiteBalanceMode,
};
use freecam_protocol::{DEFAULT_RELAY_PORT, DEFAULT_STREAM_PORT};
use freecam_transport::public_net::generate_room_code;
use freecam_transport::usb::AdbDevice;

use crate::session::{
    ConnectOptions, ConnectTarget, ConnectionStatus, DesktopController, PreviewDib,
    WM_APP_PREVIEW_READY, WM_APP_STATUS_CHANGED, recommended_bitrate_kbps,
};
use crate::video_decoder::{PcCodecSupport, scan_pc_decoder_codecs};

// Control IDs — Main Window
const ID_TAB_WIFI: u16 = 101;
const ID_TAB_USB: u16 = 102;
const ID_TAB_WIFIS: u16 = 103;
const ID_TAB_PUBLIC: u16 = 104;

const ID_BTN_START: u16 = 110;
const ID_BTN_TEST: u16 = 111;
const ID_BTN_SCAN: u16 = 112;
const ID_BTN_SETTINGS: u16 = 113;

const ID_EDIT_IP: u16 = 120;
const ID_EDIT_PORT: u16 = 121;
const ID_COMBO_USB: u16 = 122;
const ID_EDIT_RELAY: u16 = 123;
const ID_EDIT_ROOM: u16 = 124;
const ID_EDIT_PASS: u16 = 125;

const ID_CHK_VIDEO: u16 = 130;
const ID_CHK_AUDIO: u16 = 131;
const ID_BTN_PREVIEW: u16 = 132;

const ID_FPS_24: u16 = 140;
const ID_FPS_30: u16 = 141;
const ID_FPS_60: u16 = 142;
const ID_FPS_120: u16 = 143;

const ID_RES_720: u16 = 150;
const ID_RES_1080: u16 = 151;
const ID_RES_4K: u16 = 152;
const ID_BTN_LENS: u16 = 153;

const ID_PRO_ZOOM_OUT: u16 = 160;
const ID_PRO_ZOOM_IN: u16 = 161;
const ID_PRO_FLASH: u16 = 162;
const ID_PRO_AF: u16 = 163;
const ID_PRO_FLIP: u16 = 164;
const ID_PRO_ROT: u16 = 165;
const ID_PRO_JPG: u16 = 166;
const ID_PRO_VCAM: u16 = 167;

// Control IDs — Companion Camera Settings Window
const ID_SET_BR_500: u16 = 201;
const ID_SET_BR_1000: u16 = 202;
const ID_SET_BR_2500: u16 = 203;
const ID_SET_BR_6000: u16 = 204;
const ID_SET_BR_12000: u16 = 205;
const ID_SET_BR_25000: u16 = 206;
const ID_SET_EDIT_BR: u16 = 207;
const ID_SET_APPLY_BR: u16 = 208;

const ID_SET_CODEC_H264: u16 = 210;
const ID_SET_CODEC_HEVC: u16 = 211;
const ID_SET_CODEC_MJPEG: u16 = 212;

const ID_SET_AF_CONT: u16 = 220;
const ID_SET_AF_SINGLE: u16 = 221;
const ID_SET_AF_MANUAL: u16 = 222;
const ID_SET_AF_INF: u16 = 223;
const ID_SET_FOCUS_FAR: u16 = 224;
const ID_SET_FOCUS_NEAR: u16 = 225;
const ID_SET_FOCUS_0: u16 = 226;
const ID_SET_FOCUS_3: u16 = 227;
const ID_SET_FOCUS_8: u16 = 228;

const ID_SET_AE_AUTO: u16 = 230;
const ID_SET_AE_MAN: u16 = 231;
const ID_SET_EV_MINUS: u16 = 232;
const ID_SET_EV_PLUS: u16 = 233;
const ID_SET_WB_AUTO: u16 = 234;
const ID_SET_WB_DAY: u16 = 235;
const ID_SET_WB_WARM: u16 = 236;
const ID_SET_VCAM: u16 = 237;

const ID_TIPS_HIDE_MIN: u16 = 240;
const ID_TIPS_CLOSE: u16 = 241;

const TIMER_STATUS_ID: usize = 1;
const BST_CHECKED_VAL: usize = 1;

// Midnight Navy/Slate Tokens matching PirateCam Desktop (Win32 COLORREF = 0x00BBGGRR)
const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}
const COL_CANVAS: COLORREF = rgb(17, 20, 28);      // #11141C
const COL_SURFACE: COLORREF = rgb(24, 28, 38);     // #181C26
const COL_CTRL: COLORREF = rgb(33, 39, 53);        // #212735
const COL_CTRL_DOWN: COLORREF = rgb(42, 49, 66);   // #2A3142
const COL_BORDER: COLORREF = rgb(42, 50, 64);      // #2A3240
const COL_WELL: COLORREF = rgb(18, 22, 31);        // #12161F
const COL_INK: COLORREF = rgb(238, 242, 248);      // #EEF2F8
const COL_SEC: COLORREF = rgb(154, 165, 184);      // #9AA5B8
const COL_MUTED: COLORREF = rgb(110, 121, 142);    // #6E798E
const COL_ACCENT: COLORREF = rgb(37, 99, 235);     // #2563EB
const COL_RED: COLORREF = rgb(220, 38, 38);        // #DC2626
const COL_AMBER: COLORREF = rgb(217, 119, 6);      // #D97706

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModeTab {
    Wifi,
    Usb,
    WifiServer,
    PublicNet,
}

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn set_text(hwnd: HWND, text: &str) {
    let w = wide(text);
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
    }
}

fn get_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let got = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..got as usize]).trim().to_string()
    }
}

fn is_checked(hwnd: HWND) -> bool {
    unsafe { SendMessageW(hwnd, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == BST_CHECKED_VAL as isize }
}

fn set_checked(hwnd: HWND, checked: bool) {
    unsafe {
        SendMessageW(
            hwnd,
            BM_SETCHECK,
            WPARAM(if checked { BST_CHECKED_VAL } else { 0 }),
            LPARAM(0),
        );
    }
}

fn show_ctrl(hwnd: HWND, visible: bool) {
    unsafe {
        let _ = ShowWindow(hwnd, if visible { SW_SHOW } else { SW_HIDE });
    }
}

fn apply_font(hwnd: HWND, font: HFONT) {
    unsafe {
        SendMessageW(hwnd, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
    }
}

fn move_ctrl(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
    unsafe {
        let _ = MoveWindow(hwnd, x, y, w.max(1), h.max(1), true);
    }
}

struct PreviewCanvasState {
    ctrl: Arc<DesktopController>,
    preview_dib: Arc<parking_lot::Mutex<PreviewDib>>,
    well_brush: HBRUSH,
    font_ui: HFONT,
}

const PIRATECAM_LOGO_JPG: &[u8] = include_bytes!("../../../assets/piratecam_logo_256.jpg");

/// Decodes and composites the rounded PirateCam logo onto `COL_CANVAS` (#11141C) as top-down BGRA.
fn build_piratecam_logo_bgra(target_size: u32) -> Option<(Vec<u8>, i32, i32)> {
    let img = image::load_from_memory_with_format(PIRATECAM_LOGO_JPG, image::ImageFormat::Jpeg).ok()?;
    let resized = img.resize_exact(
        target_size,
        target_size,
        image::imageops::FilterType::Lanczos3,
    );
    let rgba = resized.to_rgba8();
    let w = rgba.width() as i32;
    let h = rgba.height() as i32;
    let radius = w as f32 * 0.22;
    let cx = (w as f32 - 1.0) * 0.5;
    let cy = (h as f32 - 1.0) * 0.5;
    let half_inner_x = cx - radius;
    let half_inner_y = cy - radius;

    const BG_R: f32 = 17.0;
    const BG_G: f32 = 20.0;
    const BG_B: f32 = 28.0;

    let mut bgra = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..rgba.height() {
        for x in 0..rgba.width() {
            let px = rgba.get_pixel(x, y);
            let dx = (x as f32 - cx).abs() - half_inner_x;
            let dy = (y as f32 - cy).abs() - half_inner_y;
            let dist = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius;
            let cov = (0.5 - dist).clamp(0.0, 1.0) * (px[3] as f32 / 255.0);
            let inv = 1.0 - cov;
            let r = (px[0] as f32 * cov + BG_R * inv).round() as u8;
            let g = (px[1] as f32 * cov + BG_G * inv).round() as u8;
            let b = (px[2] as f32 * cov + BG_B * inv).round() as u8;
            bgra.push(b);
            bgra.push(g);
            bgra.push(r);
            bgra.push(255);
        }
    }
    Some((bgra, w, h))
}

struct AppState {
    ctrl: Arc<DesktopController>,
    hwnd_main: HWND,
    hwnd_preview: HWND,
    hwnd_settings: HWND,
    hwnd_tips: HWND,
    mode: ModeTab,
    target_fps: u32,
    adb_devices: Vec<AdbDevice>,
    notice_text: String,
    handled_connect_session_id: u64,
    pc_codecs: PcCodecSupport,
    was_minimized: bool,
    startup_ticks: u32,
    logo_bgra: Vec<u8>,
    logo_w: i32,
    logo_h: i32,

    // GDI resources
    canvas_brush: HBRUSH,
    surface_brush: HBRUSH,
    ctrl_brush: HBRUSH,
    ctrl_down_brush: HBRUSH,
    well_brush: HBRUSH,
    border_brush: HBRUSH,
    accent_brush: HBRUSH,
    red_brush: HBRUSH,
    amber_brush: HBRUSH,
    border_pen: HPEN,
    accent_pen: HPEN,
    font_brand: HFONT,
    font_ui: HFONT,
    font_bold: HFONT,
    font_small: HFONT,
    font_mono: HFONT,

    // Main Window Controls
    lbl_brand: HWND,
    btn_tab_wifi: HWND,
    btn_tab_usb: HWND,
    btn_tab_wifis: HWND,
    btn_tab_public: HWND,
    btn_start: HWND,
    btn_test: HWND,
    btn_settings: HWND,

    lbl_field1: HWND,
    edit_ip: HWND,
    combo_usb: HWND,
    btn_scan: HWND,
    lbl_field2: HWND,
    edit_port: HWND,
    lbl_field3: HWND,
    edit_relay: HWND,
    edit_room: HWND,
    edit_pass: HWND,

    chk_video: HWND,
    chk_audio: HWND,
    btn_preview: HWND,
    lbl_preview_note: HWND,

    lbl_fps: HWND,
    btn_fps_24: HWND,
    btn_fps_30: HWND,
    btn_fps_60: HWND,
    btn_fps_120: HWND,
    lbl_res: HWND,
    btn_res_720: HWND,
    btn_res_1080: HWND,
    btn_res_4k: HWND,
    btn_lens: HWND,

    lbl_controls: HWND,
    btn_zoom_out: HWND,
    btn_zoom_in: HWND,
    btn_flash: HWND,
    btn_af: HWND,
    btn_flip: HWND,
    btn_rot: HWND,
    btn_jpg: HWND,
    btn_vcam: HWND,

    lbl_lcd_status: HWND,

    // Settings Companion Window Controls
    set_lbl_br_live: HWND,
    set_edit_br: HWND,
    set_lbl_focus: HWND,
    set_lbl_exp: HWND,
    set_btn_vcam: HWND,
    set_btn_codec_h264: HWND,
    set_btn_codec_hevc: HWND,
    set_btn_codec_mjpeg: HWND,
    set_btn_af_cont: HWND,
    set_btn_af_single: HWND,
    set_btn_af_manual: HWND,
    set_btn_af_inf: HWND,
    set_btn_ae_auto: HWND,
    set_btn_ae_man: u16_or_hwnd!(),
}

// Helper macro to keep struct field list clean
macro_rules! u16_or_hwnd {
    () => {
        HWND
    };
}
use u16_or_hwnd;

impl AppState {
    fn layout_main_controls(&self, cw: i32, ch: i32) {
        let pad = 12;
        let gap = 6;
        let top_h = 32;
        let bottom_lcd_h = 84;
        let ctrl_row_h = 30;
        let preview_btn_h = 28;
        let note_h = 18;

        // Top Bar (y = 10)
        move_ctrl(self.lbl_brand, pad + 34, 15, 118, 22);
        let mut tx = pad + 158;
        move_ctrl(self.btn_tab_wifi, tx, 10, 56, top_h); tx += 56 + 4;
        move_ctrl(self.btn_tab_usb, tx, 10, 50, top_h); tx += 50 + 4;
        move_ctrl(self.btn_tab_wifis, tx, 10, 62, top_h); tx += 62 + 4;
        move_ctrl(self.btn_tab_public, tx, 10, 58, top_h);

        let btn_set_w = 130;
        let btn_test_w = 98;
        let btn_start_w = (cw - pad - btn_set_w - gap - btn_test_w - gap - (tx + 58 + 10)).clamp(84, 130);
        let right_edge = cw - pad;
        move_ctrl(self.btn_settings, right_edge - btn_set_w, 10, btn_set_w, top_h);
        move_ctrl(self.btn_test, right_edge - btn_set_w - gap - btn_test_w, 10, btn_test_w, top_h);
        move_ctrl(
            self.btn_start,
            right_edge - btn_set_w - gap - btn_test_w - gap - btn_start_w,
            10,
            btn_start_w,
            top_h,
        );

        // Bottom LCD & Controls Strip positions from bottom up
        let lcd_y = ch - pad - bottom_lcd_h;
        let ctrl_y = lcd_y - 8 - ctrl_row_h;
        move_ctrl(self.lbl_lcd_status, pad, lcd_y, cw - 2 * pad, bottom_lcd_h);

        // Bottom Quick Controls Strip
        let strip_y = ctrl_y;
        let btn_specs = [
            (self.btn_zoom_out, 68),
            (self.btn_zoom_in, 68),
            (self.btn_flash, 72),
            (self.btn_af, 48),
            (self.btn_flip, 56),
            (self.btn_rot, 74),
            (self.btn_jpg, 78),
            (self.btn_vcam, 96),
        ];
        let total_btns_w: i32 = btn_specs.iter().map(|(_, w)| *w).sum::<i32>() + 7 * gap;
        let avail_strip = cw - 2 * pad;
        let scale = if avail_strip < total_btns_w {
            (avail_strip as f32) / (total_btns_w as f32)
        } else {
            1.0
        };
        let mut sx = pad;
        for (hw, w) in btn_specs {
            let sw = ((w as f32) * scale).round() as i32;
            move_ctrl(hw, sx, strip_y, sw, ctrl_row_h);
            sx += sw + gap;
        }
        // Keep lbl_controls hidden in compact strip (buttons speak for themselves!)
        show_ctrl(self.lbl_controls, false);

        // Right Sidebar Width (adaptive 268..310px)
        let right_w = (cw * 35 / 100).clamp(268, 312);
        let right_x = cw - pad - right_w;

        // Left Viewfinder area
        let prev_top = 52;
        let prev_max_h = (ctrl_y - 10 - preview_btn_h - 4 - note_h - prev_top).max(160);
        let prev_w = (right_x - 12 - pad).max(280);
        let prev_h = prev_max_h;
        move_ctrl(self.hwnd_preview, pad, prev_top, prev_w, prev_h);

        let btn_prev_y = prev_top + prev_h + 6;
        move_ctrl(self.btn_preview, pad, btn_prev_y, 136, preview_btn_h);
        move_ctrl(self.lbl_preview_note, pad, btn_prev_y + preview_btn_h + 4, right_x - 12 - pad, note_h);

        // Right Control Column
        let rx = right_x;
        let rw = right_w;
        let scan_w = 72;
        let field_w = rw - scan_w - 6;

        move_ctrl(self.lbl_field1, rx, 52, 160, 18);
        move_ctrl(self.edit_ip, rx, 72, field_w, 26);
        move_ctrl(self.combo_usb, rx, 72, field_w, 160);
        move_ctrl(self.btn_scan, rx + field_w + 6, 72, scan_w, 26);

        move_ctrl(self.lbl_field2, rx, 106, 44, 20);
        move_ctrl(self.edit_port, rx + 48, 104, 88, 24);

        move_ctrl(self.edit_relay, rx, 72, field_w, 26);
        move_ctrl(self.lbl_field3, rx, 102, 100, 18);
        let room_w = (rw * 38 / 100).max(96);
        move_ctrl(self.edit_room, rx, 122, room_w, 24);
        move_ctrl(self.edit_pass, rx + room_w + 6, 122, rw - room_w - 6, 24);

        move_ctrl(self.chk_video, rx, 154, 78, 22);
        move_ctrl(self.chk_audio, rx + 86, 154, 78, 22);

        // Video FPS row aligned cleanly with Resolution row
        let lbl_col_w = 84;
        let row_x = rx + lbl_col_w;
        let fps_btn_w = ((rw - lbl_col_w - 3 * 4) / 4).max(38);
        move_ctrl(self.lbl_fps, rx, 186, lbl_col_w, 20);
        move_ctrl(self.btn_fps_24, row_x, 182, fps_btn_w, 28);
        move_ctrl(self.btn_fps_30, row_x + fps_btn_w + 4, 182, fps_btn_w, 28);
        move_ctrl(self.btn_fps_60, row_x + 2 * (fps_btn_w + 4), 182, fps_btn_w, 28);
        move_ctrl(self.btn_fps_120, row_x + 3 * (fps_btn_w + 4), 182, fps_btn_w, 28);

        let res_btn_w = ((rw - lbl_col_w - 2 * 4) / 3).max(52);
        move_ctrl(self.lbl_res, rx, 222, lbl_col_w, 20);
        move_ctrl(self.btn_res_720, row_x, 218, res_btn_w, 28);
        move_ctrl(self.btn_res_1080, row_x + res_btn_w + 4, 218, res_btn_w, 28);
        move_ctrl(self.btn_res_4k, row_x + 2 * (res_btn_w + 4), 218, res_btn_w, 28);

        move_ctrl(self.btn_lens, rx, 256, rw, 30);
    }

    fn toggle_settings_window(&mut self) {
        let visible = unsafe { IsWindowVisible(self.hwnd_settings).as_bool() };
        if visible {
            show_ctrl(self.hwnd_settings, false);
            set_text(self.btn_settings, "Camera Settings");
        } else {
            // Place side-by-side next to main window (or on left if near screen right edge)
            let mut rc = RECT::default();
            unsafe {
                let _ = GetWindowRect(self.hwnd_main, &mut rc);
            }
            let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
            let win_w = 348;
            let win_h = (rc.bottom - rc.top).clamp(450, 680);
            let mut x = rc.right + 8;
            let y = rc.top.max(8);
            if screen_w > 0 && x + win_w > screen_w - 8 {
                x = (rc.left - win_w - 8).max(8);
            }
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd_settings,
                    None,
                    x,
                    y,
                    win_w,
                    win_h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            self.refresh_settings_window();
            show_ctrl(self.hwnd_settings, true);
            set_text(self.btn_settings, "[Camera Settings]");
        }
        unsafe {
            let _ = InvalidateRect(self.btn_settings, None, false);
        }
    }

    fn sync_mode_visibility(&self) {
        set_text(
            self.btn_tab_wifi,
            if self.mode == ModeTab::Wifi { "[Wi-Fi]" } else { "Wi-Fi" },
        );
        set_text(
            self.btn_tab_usb,
            if self.mode == ModeTab::Usb { "[USB]" } else { "USB" },
        );
        set_text(
            self.btn_tab_wifis,
            if self.mode == ModeTab::WifiServer { "[Wi-Fi S]" } else { "Wi-Fi S" },
        );
        set_text(
            self.btn_tab_public,
            if self.mode == ModeTab::PublicNet { "[Public]" } else { "Public" },
        );

        let is_wifi = self.mode == ModeTab::Wifi;
        let is_usb = self.mode == ModeTab::Usb;
        let is_wifis = self.mode == ModeTab::WifiServer;
        let is_pub = self.mode == ModeTab::PublicNet;

        show_ctrl(self.edit_ip, is_wifi || is_wifis);
        show_ctrl(self.combo_usb, is_usb);
        show_ctrl(self.btn_scan, is_wifi || is_usb || is_pub);
        show_ctrl(self.lbl_field2, is_wifi || is_usb || is_wifis);
        show_ctrl(self.edit_port, is_wifi || is_usb || is_wifis);
        show_ctrl(self.lbl_field3, is_pub);
        show_ctrl(self.edit_relay, is_pub);
        show_ctrl(self.edit_room, is_pub);
        show_ctrl(self.edit_pass, is_pub);

        match self.mode {
            ModeTab::Wifi => {
                set_text(self.lbl_field1, "Device IP (Wi-Fi):");
                set_text(self.lbl_field2, "Port:");
                set_text(self.btn_scan, "Scan");
                unsafe {
                    SendMessageW(self.edit_ip, 0x00CF, WPARAM(0), LPARAM(0));
                }
            }
            ModeTab::Usb => {
                set_text(self.lbl_field1, "USB Phone (ADB):");
                set_text(self.lbl_field2, "Port:");
                set_text(self.btn_scan, "Refresh");
            }
            ModeTab::WifiServer => {
                set_text(self.lbl_field1, "PC Server IP:");
                set_text(self.lbl_field2, "Port:");
                set_text(self.edit_ip, &self.ctrl.local_pc_ip());
                unsafe {
                    SendMessageW(self.edit_ip, 0x00CF, WPARAM(1), LPARAM(0));
                }
            }
            ModeTab::PublicNet => {
                set_text(self.lbl_field1, "Relay Server:");
                set_text(self.lbl_field3, "Room / Pass:");
                set_text(self.btn_scan, "Random");
            }
        }
    }

    fn sync_fps_buttons(&self, active_fps: u32) {
        set_text(self.btn_fps_24, if active_fps == 24 { "[24]" } else { "24" });
        set_text(self.btn_fps_30, if active_fps == 30 { "[30]" } else { "30" });
        set_text(self.btn_fps_60, if active_fps == 60 { "[60]" } else { "60" });
        set_text(self.btn_fps_120, if active_fps == 120 { "[120]" } else { "120" });
    }

    fn sync_res_buttons(&self, w: u32) {
        set_text(self.btn_res_720, if w == 1280 { "[720p]" } else { "720p" });
        set_text(self.btn_res_1080, if w == 1920 { "[1080p]" } else { "1080p" });
        set_text(self.btn_res_4k, if w >= 3840 { "[4K]" } else { "4K" });
    }

    fn sync_preview_button(&self) {
        let on = self.ctrl.ui_notify.preview_enabled.load(Ordering::Relaxed);
        set_text(
            self.btn_preview,
            if on { "Hide Preview" } else { "Show Preview" },
        );
    }

    fn refresh_usb_list(&mut self) {
        unsafe {
            SendMessageW(self.combo_usb, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        }
        match self.ctrl.scan_adb_devices() {
            Ok(list) => {
                self.adb_devices = list;
                if self.adb_devices.is_empty() {
                    let msg = wide("(No USB phone detected)");
                    unsafe {
                        SendMessageW(self.combo_usb, CB_ADDSTRING, WPARAM(0), LPARAM(msg.as_ptr() as isize));
                        SendMessageW(self.combo_usb, CB_SETCURSEL, WPARAM(0), LPARAM(0));
                    }
                    self.notice_text = "No USB phone detected (enable USB Debugging)".into();
                } else {
                    for dev in &self.adb_devices {
                        let label = wide(&format!("{} ({})", dev.model, dev.serial));
                        unsafe {
                            SendMessageW(self.combo_usb, CB_ADDSTRING, WPARAM(0), LPARAM(label.as_ptr() as isize));
                        }
                    }
                    unsafe {
                        SendMessageW(self.combo_usb, CB_SETCURSEL, WPARAM(0), LPARAM(0));
                    }
                    self.notice_text = format!("{} USB phone(s) ready", self.adb_devices.len());
                }
            }
            Err(e) => {
                self.adb_devices.clear();
                let msg = wide("(ADB not found)");
                unsafe {
                    SendMessageW(self.combo_usb, CB_ADDSTRING, WPARAM(0), LPARAM(msg.as_ptr() as isize));
                    SendMessageW(self.combo_usb, CB_SETCURSEL, WPARAM(0), LPARAM(0));
                }
                self.notice_text = format!("ADB error: {e}");
            }
        }
    }

    fn scan_wifi_phones(&mut self) {
        let phones = self.ctrl.discovered_wifi_phones();
        if let Some(p) = phones.first() {
            set_text(self.edit_ip, &p.ip.to_string());
            set_text(self.edit_port, &p.port.to_string());
            self.notice_text = format!("Phone found: {} ({})", p.device_name, p.ip);
        } else {
            self.notice_text = "No Wi-Fi phone discovered yet".into();
        }
    }

    fn parsed_port(&self) -> u16 {
        get_text(self.edit_port)
            .parse::<u16>()
            .unwrap_or(DEFAULT_STREAM_PORT)
    }

    fn connect_options(&self) -> ConnectOptions {
        ConnectOptions {
            video_enabled: is_checked(self.chk_video),
            audio_enabled: is_checked(self.chk_audio),
            target_fps: self.target_fps.clamp(24, 120),
        }
    }

    fn start_or_stop(&mut self) {
        let is_busy = {
            let st = self.ctrl.shared.lock();
            matches!(
                st.status,
                ConnectionStatus::Connected { .. } | ConnectionStatus::Connecting(_)
            )
        };
        if is_busy {
            self.ctrl.disconnect();
            self.notice_text = "Stopped".into();
            self.refresh_status_lcd();
            return;
        }

        let opts = self.connect_options();
        let port = self.parsed_port();

        match self.mode {
            ModeTab::Wifi => {
                let ip = get_text(self.edit_ip);
                if ip.is_empty() {
                    self.notice_text = "Enter phone IP address".into();
                    return;
                }
                let addr = if ip.contains(':') { ip } else { format!("{ip}:{port}") };
                self.ctrl.connect(
                    ConnectTarget::WifiDirectOrLan {
                        addr,
                        passphrase: String::new(),
                        e2ee: true,
                    },
                    opts,
                );
            }
            ModeTab::Usb => {
                let idx = unsafe { SendMessageW(self.combo_usb, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 };
                if idx < 0 || (idx as usize) >= self.adb_devices.len() {
                    self.refresh_usb_list();
                    if self.adb_devices.is_empty() {
                        return;
                    }
                }
                let serial = self
                    .adb_devices
                    .get(idx.max(0) as usize)
                    .or_else(|| self.adb_devices.first())
                    .map(|d| d.serial.clone())
                    .unwrap_or_default();
                if serial.is_empty() {
                    self.notice_text = "Select a USB phone first".into();
                    return;
                }
                self.ctrl.connect(
                    ConnectTarget::Usb {
                        serial,
                        local_port: port,
                        remote_port: port,
                    },
                    opts,
                );
            }
            ModeTab::WifiServer => {
                self.ctrl.connect(
                    ConnectTarget::WifiServer {
                        port,
                        passphrase: String::new(),
                        e2ee: true,
                    },
                    opts,
                );
            }
            ModeTab::PublicNet => {
                let relay = get_text(self.edit_relay);
                let room = get_text(self.edit_room).to_uppercase();
                let pass = get_text(self.edit_pass);
                if relay.is_empty() || room.is_empty() {
                    self.notice_text = "Enter Relay Server and Room Code".into();
                    return;
                }
                self.ctrl.connect(
                    ConnectTarget::PublicNetwork {
                        relay_addr: relay,
                        room_code: room,
                        passphrase: pass,
                    },
                    opts,
                );
            }
        }
        self.refresh_status_lcd();
    }

    fn set_fps(&mut self, fps: u32) {
        let clamped = fps.clamp(24, 120);
        let (is_conn, w, h, codec, warn_msg) = {
            let st = self.ctrl.shared.lock();
            let is_conn = matches!(st.status, ConnectionStatus::Connected { .. });
            let warn_msg = if is_conn {
                st.capabilities
                    .as_ref()
                    .and_then(|c| {
                        c.cameras
                            .iter()
                            .find(|l| {
                                l.camera_id == st.camera_state.camera_id
                                    && l.physical_id == st.camera_state.physical_id
                            })
                            .or_else(|| c.cameras.first())
                    })
                    .and_then(|lens| {
                        let max_f = lens
                            .max_fps_for_resolution(st.camera_state.width, st.camera_state.height)
                            .unwrap_or_else(|| lens.max_fps_overall());
                        if clamped > max_f {
                            Some("Warning: Only select devices support this FPS.".to_string())
                        } else {
                            None
                        }
                    })
            } else {
                None
            };
            (
                is_conn,
                st.camera_state.width,
                st.camera_state.height,
                st.camera_state.codec,
                warn_msg,
            )
        };
        self.target_fps = clamped;
        if is_conn {
            let manual = self.ctrl.manual_bitrate_kbps.load(Ordering::Relaxed);
            let kbps = if manual > 0 {
                manual
            } else {
                recommended_bitrate_kbps(w, h, clamped)
            };
            self.ctrl.send_command(CameraCommand::SetStreamProfile {
                width: w,
                height: h,
                fps: clamped,
                codec,
                bitrate_kbps: kbps,
            });
            self.notice_text = match warn_msg {
                Some(w_msg) => format!("{w_msg} ({kbps} kbps)"),
                None => format!("Target FPS: {clamped} ({kbps} kbps)"),
            };
        } else if let Some(w_msg) = warn_msg {
            self.notice_text = w_msg;
        }
        self.sync_fps_buttons(clamped);
        self.refresh_status_lcd();
    }

    fn set_resolution(&mut self, w: u32, h: u32) {
        let (is_conn, fps, codec, clamped_or_err) = {
            let st = self.ctrl.shared.lock();
            let is_conn = matches!(st.status, ConnectionStatus::Connected { .. });
            let err = if is_conn {
                st.capabilities
                    .as_ref()
                    .and_then(|c| {
                        c.cameras
                            .iter()
                            .find(|l| {
                                l.camera_id == st.camera_state.camera_id
                                    && l.physical_id == st.camera_state.physical_id
                            })
                            .or_else(|| c.cameras.first())
                    })
                    .and_then(|lens| {
                        if !lens.supports_resolution(w, h) {
                            let (mw, mh) = lens.max_resolution();
                            Some(format!(
                                "{w}x{h} not supported on this lens (Max {mw}x{mh})"
                            ))
                        } else {
                            None
                        }
                    })
            } else {
                None
            };
            (
                is_conn,
                st.camera_state.fps,
                st.camera_state.codec,
                err,
            )
        };
        if let Some(msg) = clamped_or_err {
            self.notice_text = msg;
            self.refresh_status_lcd();
            return;
        }
        let eff_fps = if is_conn { fps } else { self.target_fps }.clamp(24, 120);
        if is_conn {
            let hw_max = {
                let st = self.ctrl.shared.lock();
                st.capabilities
                    .as_ref()
                    .and_then(|c| {
                        c.cameras
                            .iter()
                            .find(|l| {
                                l.camera_id == st.camera_state.camera_id
                                    && l.physical_id == st.camera_state.physical_id
                            })
                            .or_else(|| c.cameras.first())
                    })
                    .and_then(|l| l.max_fps_for_resolution(w, h))
            };
            let manual = self.ctrl.manual_bitrate_kbps.load(Ordering::Relaxed);
            let kbps = if manual > 0 {
                manual
            } else {
                recommended_bitrate_kbps(w, h, eff_fps)
            };
            self.ctrl.send_command(CameraCommand::SetStreamProfile {
                width: w,
                height: h,
                fps: eff_fps,
                codec,
                bitrate_kbps: kbps,
            });
            self.notice_text = match hw_max {
                Some(max_f) if eff_fps > max_f => {
                    "Warning: Only select devices support this FPS.".to_string()
                }
                _ => format!("Resolution: {w}x{h} @ {eff_fps} fps"),
            };
            self.sync_fps_buttons(eff_fps);
        }
        self.sync_res_buttons(w);
        self.refresh_status_lcd();
    }

    fn set_bitrate(&mut self, kbps: u32) {
        let clamped = kbps.clamp(250, 50_000);
        set_text(self.set_edit_br, &clamped.to_string());
        self.ctrl
            .send_command(CameraCommand::SetBitrate { bitrate_kbps: clamped });
        self.notice_text = format!("Bitrate set: {clamped} kbps");
        self.refresh_settings_window();
    }

    fn step_focus(&mut self, delta: f32, abs: Option<f32>) {
        let (cur_d, max_d) = {
            let st = self.ctrl.shared.lock();
            let max_d = st
                .capabilities
                .as_ref()
                .and_then(|c| {
                    c.cameras
                        .iter()
                        .find(|l| l.camera_id == st.camera_state.camera_id && l.physical_id == st.camera_state.physical_id)
                        .or_else(|| c.cameras.first())
                })
                .map(|l| l.min_focus_distance_diopters)
                .unwrap_or(10.0)
                .max(0.0);
            (st.camera_state.manual_focus_diopters, max_d)
        };
        if max_d <= 0.01 {
            self.notice_text = "Selected lens is fixed-focus (switch to Back camera)".into();
            self.refresh_settings_window();
            return;
        }
        let next = abs.unwrap_or(cur_d + delta).clamp(0.0, max_d);
        self.ctrl
            .send_command(CameraCommand::SetManualFocus { diopters: next });
        self.notice_text = format!("Manual Focus: {next:.1} D");
        self.refresh_settings_window();
    }

    fn show_tips_dialog(&self) {
        let mut r_main = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd_main, &mut r_main);
            let tw = 386;
            let th = 196;
            let cx = r_main.left + ((r_main.right - r_main.left) - tw) / 2;
            let cy = r_main.top + ((r_main.bottom - r_main.top) - th) / 2;
            let _ = SetWindowPos(
                self.hwnd_tips,
                None,
                cx.max(20),
                cy.max(20),
                tw,
                th,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        show_ctrl(self.hwnd_tips, true);
    }

    fn refresh_status_lcd(&mut self) {
        self.startup_ticks = self.startup_ticks.saturating_add(1);
        if self.startup_ticks == 5 {
            crate::session::trim_working_set();
        }

        let (
            session_id,
            status,
            cam,
            tel,
            caps,
            rx_fps,
            out_fps,
            rx_kbps,
            rtt_ms,
            backend,
            vcam_active,
        ) = {
            let st = self.ctrl.shared.lock();
            (
                st.session_id,
                st.status.clone(),
                st.camera_state.clone(),
                st.telemetry.clone(),
                st.capabilities.clone(),
                st.rx_fps,
                st.out_fps,
                st.rx_bitrate_kbps,
                st.rtt_ms,
                st.decoder_backend.clone(),
                st.vcam_active,
            )
        };

        let is_conn = matches!(status, ConnectionStatus::Connected { .. });
        if is_conn && session_id != 0 && session_id != self.handled_connect_session_id {
            self.handled_connect_session_id = session_id;
            self.show_tips_dialog();
        } else if !is_conn && !matches!(status, ConnectionStatus::Connecting(_)) {
            show_ctrl(self.hwnd_tips, false);
        }

        let is_busy = matches!(
            status,
            ConnectionStatus::Connected { .. } | ConnectionStatus::Connecting(_)
        );
        set_text(self.btn_start, if is_busy { "Stop" } else { "Start" });

        let active_lens = caps.as_ref().and_then(|c| {
            c.cameras
                .iter()
                .find(|l| l.camera_id == cam.camera_id && l.physical_id == cam.physical_id)
                .or_else(|| c.cameras.first())
        });
        let lens_label = active_lens.map(|l| l.label.as_str()).unwrap_or("Standby");

        if matches!(status, ConnectionStatus::Connected { .. }) {
            if let Some(lens) = active_lens {
                let s720 = lens.supports_resolution(1280, 720);
                let s1080 = lens.supports_resolution(1920, 1080);
                let s4k = lens.supports_resolution(3840, 2160);
                unsafe {
                    let _ = EnableWindow(self.btn_res_720, s720);
                    let _ = EnableWindow(self.btn_res_1080, s1080);
                    let _ = EnableWindow(self.btn_res_4k, s4k);
                    let _ = EnableWindow(self.btn_fps_24, true);
                    let _ = EnableWindow(self.btn_fps_30, true);
                    let _ = EnableWindow(self.btn_fps_60, true);
                    let _ = EnableWindow(self.btn_fps_120, true);
                }
            }
        } else {
            unsafe {
                let _ = EnableWindow(self.btn_res_720, true);
                let _ = EnableWindow(self.btn_res_1080, true);
                let _ = EnableWindow(self.btn_res_4k, true);
                let _ = EnableWindow(self.btn_fps_24, true);
                let _ = EnableWindow(self.btn_fps_30, true);
                let _ = EnableWindow(self.btn_fps_60, true);
                let _ = EnableWindow(self.btn_fps_120, true);
            }
        }

        let status_head = match &status {
            ConnectionStatus::Connected { peer_name, mode_badge, .. } => {
                format!("{mode_badge}: {peer_name}")
            }
            ConnectionStatus::Connecting(m) => m.clone(),
            ConnectionStatus::Error(e) => format!("ERROR: {e}"),
            ConnectionStatus::Disconnected => "Standby".into(),
        };

        let eff_kbps = if rx_kbps > 0 { rx_kbps } else { tel.bitrate_kbps };
        let vcam_on = self.ctrl.vcam_enabled.load(Ordering::Relaxed);
        let preview_on = self.ctrl.ui_notify.preview_enabled.load(Ordering::Relaxed);

        set_text(
            self.btn_flash,
            if cam.torch_enabled { "Flash On" } else { "Flash" },
        );
        set_text(
            self.btn_flip,
            if cam.mirror_horizontal { "[Flip]" } else { "Flip" },
        );
        set_text(self.btn_rot, &format!("Rot {}°", cam.rotation_deg));
        set_text(
            self.btn_vcam,
            if !vcam_on {
                "VCam: OFF"
            } else if vcam_active {
                "VCam: LIVE"
            } else {
                "VCam: ON"
            },
        );
        let active_fps = if matches!(status, ConnectionStatus::Connected { .. }) {
            cam.fps
        } else {
            self.target_fps
        };
        self.sync_fps_buttons(active_fps);
        self.sync_res_buttons(cam.width);

        let note = if !self.notice_text.is_empty() {
            format!(" | {}", self.notice_text)
        } else {
            String::new()
        };

        let (disp_w, disp_h) = if cam.rotation_deg % 180 == 90 {
            (cam.height, cam.width)
        } else {
            (cam.width, cam.height)
        };
        let hw_scan_note = active_lens
            .map(|l| format!(" | HW: {}", l.hardware_summary()))
            .unwrap_or_default();
        let shown_fps = if out_fps > 0.1 { out_fps } else { rx_fps };
        let cam_fps = if tel.actual_fps > 0.1 { tel.actual_fps } else { rx_fps };
        let lcd = format!(
            "{status_head}{note}{hw_scan_note}\r\n{disp_w}x{disp_h} @ {:.1} fps (Cam {:.1} / Cap {active_fps}) | {:.2} Mbps | {:.1} ms | {backend}\r\n{lens_label} | Zoom {:.1}x | ISO {} | Bat {}% ({:.0}C) | Preview: {}",
            shown_fps,
            cam_fps,
            (eff_kbps as f32) / 1000.0,
            rtt_ms,
            tel.current_zoom,
            tel.current_iso,
            tel.battery_percent,
            tel.thermal_celsius,
            if preview_on { "On" } else { "Hidden" },
        );
        set_text(self.lbl_lcd_status, &lcd);

        if unsafe { IsWindowVisible(self.hwnd_settings).as_bool() } {
            self.refresh_settings_window();
        }
    }

    fn refresh_settings_window(&self) {
        let (cam, tel, caps, rx_kbps, vcam_on) = {
            let st = self.ctrl.shared.lock();
            (
                st.camera_state.clone(),
                st.telemetry.clone(),
                st.capabilities.clone(),
                st.rx_bitrate_kbps,
                self.ctrl.vcam_enabled.load(Ordering::Relaxed),
            )
        };
        let live_kbps = if rx_kbps > 0 { rx_kbps } else { tel.bitrate_kbps };
        set_text(
            self.set_lbl_br_live,
            &format!("Live Bitrate: {:.2} Mbps", (live_kbps as f32) / 1000.0),
        );
        set_text(
            self.set_lbl_focus,
            &format!(
                "Distance: {:.1} D | Lens: {:.1} D ({:?})",
                cam.manual_focus_diopters, tel.current_focus_diopters, cam.focus_mode
            ),
        );
        set_text(
            self.set_lbl_exp,
            &format!(
                "Mode: {:?} | EV: {} | ISO: {} | WB: {:?}",
                cam.exposure_mode, cam.ev_compensation, tel.current_iso, cam.white_balance_mode
            ),
        );

        let _ = caps;
        unsafe {
            let _ = EnableWindow(self.set_btn_codec_h264, true);
            let _ = EnableWindow(self.set_btn_codec_hevc, true);
            let _ = EnableWindow(self.set_btn_codec_mjpeg, true);
        }

        set_text(self.set_btn_codec_h264, if cam.codec == VideoCodec::H264 { "[H.264]" } else { "H.264" });
        set_text(self.set_btn_codec_hevc, if cam.codec == VideoCodec::H265 { "[HEVC]" } else { "HEVC" });
        set_text(self.set_btn_codec_mjpeg, if cam.codec == VideoCodec::Mjpeg { "[MJPEG]" } else { "MJPEG" });

        set_text(self.set_btn_af_cont, if cam.focus_mode == FocusMode::ContinuousVideo { "[AF-C]" } else { "AF-C" });
        set_text(self.set_btn_af_single, if cam.focus_mode == FocusMode::Auto { "[AF-S]" } else { "AF-S" });
        set_text(self.set_btn_af_manual, if cam.focus_mode == FocusMode::Manual { "[Manual]" } else { "Manual" });
        set_text(self.set_btn_af_inf, if cam.focus_mode == FocusMode::Infinity { "[Infinity]" } else { "Infinity" });

        set_text(self.set_btn_ae_auto, if cam.exposure_mode == ExposureMode::Auto { "[Auto AE]" } else { "Auto AE" });
        set_text(self.set_btn_ae_man, if cam.exposure_mode == ExposureMode::Manual { "[Manual]" } else { "Manual" });
        set_text(self.set_btn_vcam, if vcam_on { "Virtual Camera: Enabled" } else { "Virtual Camera: Disabled" });
    }

    fn handle_command(&mut self, ctrl_id: u16, notify_code: u16) {
        if ctrl_id == ID_COMBO_USB && notify_code as u32 == CBN_SELCHANGE {
            return;
        }
        if notify_code as u32 != BN_CLICKED && ctrl_id != ID_CHK_VIDEO && ctrl_id != ID_CHK_AUDIO {
            return;
        }

        match ctrl_id {
            ID_TAB_WIFI => {
                self.mode = ModeTab::Wifi;
                self.sync_mode_visibility();
            }
            ID_TAB_USB => {
                self.mode = ModeTab::Usb;
                self.refresh_usb_list();
                self.sync_mode_visibility();
            }
            ID_TAB_WIFIS => {
                self.mode = ModeTab::WifiServer;
                self.sync_mode_visibility();
            }
            ID_TAB_PUBLIC => {
                self.mode = ModeTab::PublicNet;
                self.sync_mode_visibility();
            }
            ID_BTN_START => self.start_or_stop(),
            ID_BTN_TEST => {
                let is_busy = {
                    let st = self.ctrl.shared.lock();
                    matches!(st.status, ConnectionStatus::Connected { .. })
                };
                if is_busy {
                    self.ctrl.disconnect();
                } else {
                    self.ctrl.connect(ConnectTarget::Simulator, self.connect_options());
                }
                self.refresh_status_lcd();
            }
            ID_BTN_SETTINGS => self.toggle_settings_window(),
            ID_BTN_SCAN => match self.mode {
                ModeTab::Wifi => self.scan_wifi_phones(),
                ModeTab::Usb => self.refresh_usb_list(),
                ModeTab::PublicNet => set_text(self.edit_room, &generate_room_code()),
                ModeTab::WifiServer => {}
            },
            ID_CHK_VIDEO | ID_CHK_AUDIO => {
                let aud = is_checked(self.chk_audio);
                self.ctrl.send_command(CameraCommand::SetAudioEnabled { enabled: aud });
            }
            ID_BTN_PREVIEW => {
                let cur = self.ctrl.ui_notify.preview_enabled.load(Ordering::Relaxed);
                let next = !cur;
                self.ctrl.ui_notify.preview_enabled.store(next, Ordering::Relaxed);
                if !next {
                    let mut dib = self.ctrl.preview_dib.lock();
                    dib.width = 0;
                    dib.height = 0;
                    dib.bgra.clear();
                    dib.bgra.shrink_to_fit();
                    drop(dib);
                    crate::session::trim_working_set();
                }
                self.ctrl.ui_notify.notify_preview_ready();
                self.sync_preview_button();
                self.notice_text = if next { "Preview shown".into() } else { "Preview hidden".into() };
                self.refresh_status_lcd();
            }
            ID_TIPS_HIDE_MIN => {
                self.ctrl.ui_notify.preview_enabled.store(false, Ordering::Relaxed);
                {
                    let mut dib = self.ctrl.preview_dib.lock();
                    dib.width = 0;
                    dib.height = 0;
                    dib.bgra.clear();
                    dib.bgra.shrink_to_fit();
                }
                self.ctrl.ui_notify.notify_preview_ready();
                self.sync_preview_button();
                self.notice_text = "Preview hidden & minimized".into();
                show_ctrl(self.hwnd_tips, false);
                crate::session::trim_working_set();
                unsafe {
                    let _ = ShowWindow(self.hwnd_main, SW_MINIMIZE);
                }
                self.refresh_status_lcd();
            }
            ID_TIPS_CLOSE => {
                show_ctrl(self.hwnd_tips, false);
            }
            ID_FPS_24 => self.set_fps(24),
            ID_FPS_30 => self.set_fps(30),
            ID_FPS_60 => self.set_fps(60),
            ID_FPS_120 => self.set_fps(120),
            ID_RES_720 => self.set_resolution(1280, 720),
            ID_RES_1080 => self.set_resolution(1920, 1080),
            ID_RES_4K => self.set_resolution(3840, 2160),
            ID_BTN_LENS => {
                self.ctrl.switch_next_lens();
                self.notice_text = "Switching phone lens".into();
                self.refresh_status_lcd();
            }
            ID_PRO_ZOOM_OUT => {
                let z = (self.ctrl.shared.lock().camera_state.zoom_ratio - 0.5).max(0.5);
                self.ctrl.send_command(CameraCommand::SetZoom { ratio: z });
            }
            ID_PRO_ZOOM_IN => {
                let z = (self.ctrl.shared.lock().camera_state.zoom_ratio + 0.5).min(10.0);
                self.ctrl.send_command(CameraCommand::SetZoom { ratio: z });
            }
            ID_PRO_FLASH => {
                let (on, strength) = {
                    let st = self.ctrl.shared.lock();
                    (st.camera_state.torch_enabled, st.camera_state.torch_strength.max(2))
                };
                self.ctrl.send_command(CameraCommand::SetTorch { enabled: !on, strength });
                self.refresh_status_lcd();
            }
            ID_PRO_AF => {
                self.ctrl.send_command(CameraCommand::TapToFocus { norm_x: 0.5, norm_y: 0.5 });
                self.notice_text = "Auto-Focus triggered".into();
                self.refresh_status_lcd();
            }
            ID_PRO_FLIP => {
                let (rot, mh, mv) = {
                    let st = self.ctrl.shared.lock();
                    (st.camera_state.rotation_deg, st.camera_state.mirror_horizontal, st.camera_state.mirror_vertical)
                };
                self.ctrl.send_command(CameraCommand::SetTransform {
                    rotation_deg: rot,
                    mirror_horizontal: !mh,
                    mirror_vertical: mv,
                });
                self.refresh_status_lcd();
            }
            ID_PRO_ROT => {
                let (rot, mh, mv) = {
                    let st = self.ctrl.shared.lock();
                    ((st.camera_state.rotation_deg + 90) % 360, st.camera_state.mirror_horizontal, st.camera_state.mirror_vertical)
                };
                self.ctrl.send_command(CameraCommand::SetTransform {
                    rotation_deg: rot,
                    mirror_horizontal: mh,
                    mirror_vertical: mv,
                });
                self.refresh_status_lcd();
            }
            ID_PRO_JPG => match self.ctrl.save_snapshot_jpg() {
                Ok(p) => {
                    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("snapshot.jpg");
                    self.notice_text = format!("Saved Pictures\\PirateCam\\{name}");
                    self.refresh_status_lcd();
                }
                Err(e) => {
                    self.notice_text = e;
                    self.refresh_status_lcd();
                }
            },
            ID_PRO_VCAM | ID_SET_VCAM => {
                let next = !self.ctrl.vcam_enabled.load(Ordering::Relaxed);
                self.ctrl.vcam_enabled.store(next, Ordering::Relaxed);
                self.refresh_status_lcd();
            }

            // Companion Camera Settings Window Commands
            ID_SET_BR_500 => self.set_bitrate(500),
            ID_SET_BR_1000 => self.set_bitrate(1_000),
            ID_SET_BR_2500 => self.set_bitrate(2_500),
            ID_SET_BR_6000 => self.set_bitrate(6_000),
            ID_SET_BR_12000 => self.set_bitrate(12_000),
            ID_SET_BR_25000 => self.set_bitrate(25_000),
            ID_SET_APPLY_BR => {
                if let Ok(val) = get_text(self.set_edit_br).parse::<u32>() {
                    self.set_bitrate(val);
                }
            }
            ID_SET_CODEC_H264 | ID_SET_CODEC_HEVC | ID_SET_CODEC_MJPEG => {
                let (codec, label) = match ctrl_id {
                    ID_SET_CODEC_HEVC => (VideoCodec::H265, "HEVC"),
                    ID_SET_CODEC_MJPEG => (VideoCodec::Mjpeg, "MJPEG"),
                    _ => (VideoCodec::H264, "H.264"),
                };
                let (w, h, fps, br, supported) = {
                    let st = self.ctrl.shared.lock();
                    let avail = self
                        .pc_codecs
                        .intersect(st.capabilities.as_ref().map(|c| c.supported_codecs.as_slice()));
                    (
                        st.camera_state.width,
                        st.camera_state.height,
                        st.camera_state.fps,
                        st.camera_state.bitrate_kbps,
                        avail.contains(&codec),
                    )
                };
                self.ctrl.send_command(CameraCommand::SetStreamProfile {
                    width: w,
                    height: h,
                    fps,
                    codec,
                    bitrate_kbps: br,
                });
                self.notice_text = if supported {
                    format!("Codec: {label}")
                } else {
                    "Warning: Selected codec may not be supported by this device/PC.".into()
                };
                self.refresh_status_lcd();
            }
            ID_SET_AF_CONT => {
                self.ctrl.send_command(CameraCommand::SetFocusMode { mode: FocusMode::ContinuousVideo });
                self.refresh_status_lcd();
            }
            ID_SET_AF_SINGLE => {
                self.ctrl.send_command(CameraCommand::SetFocusMode { mode: FocusMode::Auto });
                self.refresh_status_lcd();
            }
            ID_SET_AF_MANUAL => {
                self.ctrl.send_command(CameraCommand::SetFocusMode { mode: FocusMode::Manual });
                self.refresh_status_lcd();
            }
            ID_SET_AF_INF => {
                self.ctrl.send_command(CameraCommand::SetFocusMode { mode: FocusMode::Infinity });
                self.refresh_status_lcd();
            }
            ID_SET_FOCUS_FAR => self.step_focus(-0.5, None),
            ID_SET_FOCUS_NEAR => self.step_focus(0.5, None),
            ID_SET_FOCUS_0 => self.step_focus(0.0, Some(0.0)),
            ID_SET_FOCUS_3 => self.step_focus(0.0, Some(3.0)),
            ID_SET_FOCUS_8 => self.step_focus(0.0, Some(8.0)),
            ID_SET_AE_AUTO => {
                self.ctrl.send_command(CameraCommand::SetExposureMode { mode: ExposureMode::Auto });
                self.refresh_status_lcd();
            }
            ID_SET_AE_MAN => {
                self.ctrl.send_command(CameraCommand::SetExposureMode { mode: ExposureMode::Manual });
                self.refresh_status_lcd();
            }
            ID_SET_EV_MINUS | ID_SET_EV_PLUS => {
                let delta = if ctrl_id == ID_SET_EV_MINUS { -2 } else { 2 };
                let ev = (self.ctrl.shared.lock().camera_state.ev_compensation + delta).clamp(-12, 12);
                self.ctrl.send_command(CameraCommand::SetExposureCompensation { ev_steps: ev });
                self.refresh_status_lcd();
            }
            ID_SET_WB_AUTO => {
                self.ctrl.send_command(CameraCommand::SetWhiteBalance { mode: WhiteBalanceMode::Auto, kelvin: None });
                self.refresh_status_lcd();
            }
            ID_SET_WB_DAY => {
                self.ctrl.send_command(CameraCommand::SetWhiteBalance { mode: WhiteBalanceMode::Daylight, kelvin: None });
                self.refresh_status_lcd();
            }
            ID_SET_WB_WARM => {
                self.ctrl.send_command(CameraCommand::SetWhiteBalance { mode: WhiteBalanceMode::Incandescent, kelvin: None });
                self.refresh_status_lcd();
            }
            _ => {}
        }
    }

    unsafe fn draw_owner_button(&self, dis: &DRAWITEMSTRUCT) {
        let hdc = dis.hDC;
        let rc = dis.rcItem;
        let id = dis.CtlID as u16;
        let label = get_text(dis.hwndItem);
        let disabled = (dis.itemState.0 & ODS_DISABLED.0) != 0;
        let selected = (dis.itemState.0 & ODS_SELECTED.0) != 0;
        let is_active = label.starts_with('[') && label.ends_with(']');
        let display_label = if is_active && label.len() >= 2 {
            &label[1..label.len() - 1]
        } else {
            &label
        };

        let bg_brush = if disabled {
            self.well_brush
        } else if selected {
            self.ctrl_down_brush
        } else if id == ID_BTN_START {
            if display_label == "Stop" { self.red_brush } else { self.accent_brush }
        } else if id == ID_BTN_LENS || id == ID_TIPS_HIDE_MIN {
            self.accent_brush
        } else if id == ID_PRO_FLASH && display_label.contains("On") {
            self.amber_brush
        } else if is_active || (id == ID_BTN_PREVIEW && display_label == "Show Preview") {
            self.accent_brush
        } else {
            self.ctrl_brush
        };

        let use_accent_pen = !disabled && (is_active || id == ID_BTN_LENS || (id == ID_BTN_PREVIEW && display_label == "Show Preview"));

        unsafe {
            let outer_brush = if id >= 200 { self.surface_brush } else { self.canvas_brush };
            FillRect(hdc, &rc, outer_brush);
            let old_brush = SelectObject(hdc, HGDIOBJ(bg_brush.0));
            let pen = if use_accent_pen { self.accent_pen } else { self.border_pen };
            let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
            let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, 8, 8);
            SelectObject(hdc, old_pen);
            SelectObject(hdc, old_brush);
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, if disabled { COL_MUTED } else { COL_INK });
            let use_font = if is_active || id == ID_BTN_START || id == ID_BTN_LENS {
                self.font_bold
            } else {
                self.font_ui
            };
            let old = SelectObject(hdc, HGDIOBJ(use_font.0));
            let mut text_w = wide(display_label);
            let mut rcopy = rc;
            let _ = DrawTextW(
                hdc,
                &mut text_w,
                &mut rcopy,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            SelectObject(hdc, old);
        }
    }
}

pub fn run_win32_app() {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap().into();

        let canvas_brush = CreateSolidBrush(COL_CANVAS);
        let surface_brush = CreateSolidBrush(COL_SURFACE);
        let ctrl_brush = CreateSolidBrush(COL_CTRL);
        let ctrl_down_brush = CreateSolidBrush(COL_CTRL_DOWN);
        let well_brush = CreateSolidBrush(COL_WELL);
        let border_brush = CreateSolidBrush(COL_BORDER);
        let accent_brush = CreateSolidBrush(COL_ACCENT);
        let red_brush = CreateSolidBrush(COL_RED);
        let amber_brush = CreateSolidBrush(COL_AMBER);
        let border_pen = CreatePen(PS_SOLID, 1, COL_BORDER);
        let accent_pen = CreatePen(PS_SOLID, 1, COL_ACCENT);

        let make_font = |size: i32, weight: i32, face: &str| -> HFONT {
            let f = wide(face);
            CreateFontW(
                size, 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, PCWSTR(f.as_ptr()),
            )
        };
        let font_brand = make_font(-16, FW_BOLD.0 as i32, "Segoe UI");
        let font_ui = make_font(-14, FW_NORMAL.0 as i32, "Segoe UI");
        let font_bold = make_font(-14, FW_SEMIBOLD.0 as i32, "Segoe UI");
        let font_small = make_font(-12, FW_NORMAL.0 as i32, "Segoe UI");
        let font_mono = make_font(-13, FW_NORMAL.0 as i32, "Consolas");

        let app_icon = LoadIconW(hinst, PCWSTR(1usize as *const u16)).unwrap_or_default();

        let main_class = wide("PirateCamLiteMainWnd");
        let wc_main = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(main_wnd_proc),
            hInstance: hinst,
            hIcon: app_icon,
            hIconSm: app_icon,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: canvas_brush,
            lpszClassName: PCWSTR(main_class.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc_main);

        let preview_class = wide("PirateCamLitePreviewWnd");
        let wc_preview = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(preview_wnd_proc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: well_brush,
            lpszClassName: PCWSTR(preview_class.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc_preview);

        let settings_class = wide("PirateCamLiteSettingsWnd");
        let wc_settings = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(settings_wnd_proc),
            hInstance: hinst,
            hIcon: app_icon,
            hIconSm: app_icon,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: surface_brush,
            lpszClassName: PCWSTR(settings_class.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc_settings);

        let tips_class = wide("PirateCamLiteTipsWnd");
        let wc_tips = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(tips_wnd_proc),
            hInstance: hinst,
            hIcon: app_icon,
            hIconSm: app_icon,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: surface_brush,
            lpszClassName: PCWSTR(tips_class.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc_tips);

        let title = wide("PirateCam Lite");
        let hwnd_main = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(main_class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            100,
            70,
            840,
            536,
            None,
            None,
            hinst,
            None,
        )
        .expect("CreateWindowExW main failed");

        let settings_title = wide("Camera Settings — PirateCam Lite");
        let hwnd_settings = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            PCWSTR(settings_class.as_ptr()),
            PCWSTR(settings_title.as_ptr()),
            WINDOW_STYLE(WS_CAPTION.0 | WS_SYSMENU.0 | WS_CLIPCHILDREN.0),
            948,
            70,
            348,
            536,
            hwnd_main,
            None,
            hinst,
            None,
        )
        .expect("CreateWindowExW settings failed");

        let tips_title = wide("Performance Tip — PirateCam Lite");
        let hwnd_tips = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            PCWSTR(tips_class.as_ptr()),
            PCWSTR(tips_title.as_ptr()),
            WINDOW_STYLE(WS_CAPTION.0 | WS_SYSMENU.0 | WS_CLIPCHILDREN.0),
            260,
            200,
            386,
            196,
            hwnd_main,
            None,
            hinst,
            None,
        )
        .expect("CreateWindowExW tips failed");

        let ctrl = Arc::new(DesktopController::new());

        let make_btn = |parent: HWND, text: &str, id: u16| -> HWND {
            let cls = wide("BUTTON");
            let t = wide(text);
            let hw = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(cls.as_ptr()),
                PCWSTR(t.as_ptr()),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                0, 0, 40, 28,
                parent,
                HMENU(id as usize as *mut core::ffi::c_void),
                hinst,
                None,
            )
            .unwrap();
            apply_font(hw, font_ui);
            hw
        };

        let make_chk = |parent: HWND, text: &str, id: u16, checked: bool| -> HWND {
            let cls = wide("BUTTON");
            let t = wide(text);
            let hw = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(cls.as_ptr()),
                PCWSTR(t.as_ptr()),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                0, 0, 78, 22,
                parent,
                HMENU(id as usize as *mut core::ffi::c_void),
                hinst,
                None,
            )
            .unwrap();
            apply_font(hw, font_ui);
            set_checked(hw, checked);
            hw
        };

        let make_lbl = |parent: HWND, text: &str, font: HFONT| -> HWND {
            let cls = wide("STATIC");
            let t = wide(text);
            let hw = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(cls.as_ptr()),
                PCWSTR(t.as_ptr()),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0x0080),
                0, 0, 80, 20,
                parent,
                None,
                hinst,
                None,
            )
            .unwrap();
            apply_font(hw, font);
            hw
        };

        let make_lbl_id = |parent: HWND, text: &str, id: u16, font: HFONT| -> HWND {
            let cls = wide("STATIC");
            let t = wide(text);
            let hw = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(cls.as_ptr()),
                PCWSTR(t.as_ptr()),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0x0080),
                0, 0, 80, 20,
                parent,
                HMENU(id as usize as *mut core::ffi::c_void),
                hinst,
                None,
            )
            .unwrap();
            apply_font(hw, font);
            hw
        };

        let make_edit = |parent: HWND, text: &str, id: u16, extra: u32| -> HWND {
            let cls = wide("EDIT");
            let t = wide(text);
            let hw = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(cls.as_ptr()),
                PCWSTR(t.as_ptr()),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32 | extra),
                0, 0, 100, 26,
                parent,
                HMENU(id as usize as *mut core::ffi::c_void),
                hinst,
                None,
            )
            .unwrap();
            apply_font(hw, font_ui);
            hw
        };

        // Main Window Controls
        let lbl_brand = make_lbl(hwnd_main, "PirateCam Lite", font_brand);
        let btn_tab_wifi = make_btn(hwnd_main, "[Wi-Fi]", ID_TAB_WIFI);
        let btn_tab_usb = make_btn(hwnd_main, "USB", ID_TAB_USB);
        let btn_tab_wifis = make_btn(hwnd_main, "Wi-Fi S", ID_TAB_WIFIS);
        let btn_tab_public = make_btn(hwnd_main, "Public", ID_TAB_PUBLIC);

        let btn_start = make_btn(hwnd_main, "Start", ID_BTN_START);
        let btn_test = make_btn(hwnd_main, "Test Camera", ID_BTN_TEST);
        let btn_settings = make_btn(hwnd_main, "Camera Settings", ID_BTN_SETTINGS);

        let hwnd_preview = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(preview_class.as_ptr()),
            PCWSTR(wide("").as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_BORDER,
            12, 52, 480, 270,
            hwnd_main,
            None,
            hinst,
            None,
        )
        .expect("CreateWindowExW preview failed");

        let preview_state = Box::new(PreviewCanvasState {
            ctrl: ctrl.clone(),
            preview_dib: ctrl.preview_dib.clone(),
            well_brush,
            font_ui,
        });
        SetWindowLongPtrW(
            hwnd_preview,
            GWLP_USERDATA,
            Box::into_raw(preview_state) as isize,
        );

        let btn_preview = make_btn(hwnd_main, "Hide Preview", ID_BTN_PREVIEW);
        let lbl_preview_note = make_lbl_id(
            hwnd_main,
            "Hiding preview lowers GPU usage while Virtual Camera keeps streaming at full FPS.",
            998,
            font_small,
        );

        let lbl_field1 = make_lbl(hwnd_main, "Device IP (Wi-Fi):", font_ui);
        let edit_ip = make_edit(hwnd_main, "192.168.0.100", ID_EDIT_IP, 0);

        let combo_cls = wide("COMBOBOX");
        let combo_usb = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(combo_cls.as_ptr()),
            PCWSTR(wide("").as_ptr()),
            WS_CHILD | WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32),
            0, 0, 200, 160,
            hwnd_main,
            HMENU(ID_COMBO_USB as usize as *mut core::ffi::c_void),
            hinst,
            None,
        )
        .unwrap();
        apply_font(combo_usb, font_ui);

        let btn_scan = make_btn(hwnd_main, "Scan", ID_BTN_SCAN);
        let lbl_field2 = make_lbl(hwnd_main, "Port:", font_ui);
        let edit_port = make_edit(hwnd_main, &DEFAULT_STREAM_PORT.to_string(), ID_EDIT_PORT, 0);

        let edit_relay = make_edit(hwnd_main, &format!("127.0.0.1:{DEFAULT_RELAY_PORT}"), ID_EDIT_RELAY, 0);
        let lbl_field3 = make_lbl(hwnd_main, "Room / Pass:", font_ui);
        let edit_room = make_edit(hwnd_main, &generate_room_code(), ID_EDIT_ROOM, 0);
        let edit_pass = make_edit(hwnd_main, "", ID_EDIT_PASS, ES_PASSWORD as u32);

        let chk_video = make_chk(hwnd_main, "Video", ID_CHK_VIDEO, true);
        let chk_audio = make_chk(hwnd_main, "Audio", ID_CHK_AUDIO, true);

        let lbl_fps = make_lbl(hwnd_main, "Video FPS:", font_bold);
        let btn_fps_24 = make_btn(hwnd_main, "24", ID_FPS_24);
        let btn_fps_30 = make_btn(hwnd_main, "30", ID_FPS_30);
        let btn_fps_60 = make_btn(hwnd_main, "[60]", ID_FPS_60);
        let btn_fps_120 = make_btn(hwnd_main, "120", ID_FPS_120);

        let lbl_res = make_lbl(hwnd_main, "Resolution:", font_bold);
        let btn_res_720 = make_btn(hwnd_main, "720p", ID_RES_720);
        let btn_res_1080 = make_btn(hwnd_main, "[1080p]", ID_RES_1080);
        let btn_res_4k = make_btn(hwnd_main, "4K", ID_RES_4K);
        let btn_lens = make_btn(hwnd_main, "Switch Lens (Front / Back)", ID_BTN_LENS);

        let lbl_controls = make_lbl(hwnd_main, "Controls:", font_bold);
        let btn_zoom_out = make_btn(hwnd_main, "Zoom -", ID_PRO_ZOOM_OUT);
        let btn_zoom_in = make_btn(hwnd_main, "Zoom +", ID_PRO_ZOOM_IN);
        let btn_flash = make_btn(hwnd_main, "Flash", ID_PRO_FLASH);
        let btn_af = make_btn(hwnd_main, "AF", ID_PRO_AF);
        let btn_flip = make_btn(hwnd_main, "Flip", ID_PRO_FLIP);
        let btn_rot = make_btn(hwnd_main, "Rot 0°", ID_PRO_ROT);
        let btn_jpg = make_btn(hwnd_main, "Snapshot", ID_PRO_JPG);
        let btn_vcam = make_btn(hwnd_main, "VCam: ON", ID_PRO_VCAM);

        let lbl_lcd_status = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(wide("STATIC").as_ptr()),
            PCWSTR(wide("Standby").as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(0x0080),
            12, 400, 800, 84,
            hwnd_main,
            HMENU(999usize as *mut core::ffi::c_void),
            hinst,
            None,
        )
        .unwrap();
        apply_font(lbl_lcd_status, font_mono);

        // Populate Companion "Camera Settings" Tool Window
        let sw = 308;
        let sx = 12;
        let place = |hw: HWND, x: i32, y: i32, w: i32, h: i32| {
            move_ctrl(hw, x, y, w, h);
        };

        let s_title1 = make_lbl(hwnd_settings, "Stream Bitrate & Codec", font_bold);
        place(s_title1, sx, 12, sw, 20);
        let set_lbl_br_live = make_lbl_id(hwnd_settings, "Live Bitrate: 0.00 Mbps", 997, font_mono);
        place(set_lbl_br_live, sx, 34, sw, 18);

        let bw = 48;
        place(make_btn(hwnd_settings, "500k", ID_SET_BR_500), sx, 58, bw, 26);
        place(make_btn(hwnd_settings, "1M", ID_SET_BR_1000), sx + 52, 58, bw, 26);
        place(make_btn(hwnd_settings, "2.5M", ID_SET_BR_2500), sx + 104, 58, bw, 26);
        place(make_btn(hwnd_settings, "6M", ID_SET_BR_6000), sx + 156, 58, bw, 26);
        place(make_btn(hwnd_settings, "12M", ID_SET_BR_12000), sx + 208, 58, bw, 26);
        place(make_btn(hwnd_settings, "25M", ID_SET_BR_25000), sx + 260, 58, bw, 26);

        let s_lbl_cust = make_lbl(hwnd_settings, "Custom kbps:", font_ui);
        place(s_lbl_cust, sx, 94, 92, 20);
        let set_edit_br = make_edit(hwnd_settings, "10000", ID_SET_EDIT_BR, 0);
        place(set_edit_br, sx + 96, 91, 108, 24);
        place(make_btn(hwnd_settings, "Apply", ID_SET_APPLY_BR), sx + 210, 90, 98, 26);

        let set_btn_codec_h264 = make_btn(hwnd_settings, "[H.264]", ID_SET_CODEC_H264);
        let set_btn_codec_hevc = make_btn(hwnd_settings, "HEVC", ID_SET_CODEC_HEVC);
        let set_btn_codec_mjpeg = make_btn(hwnd_settings, "MJPEG", ID_SET_CODEC_MJPEG);
        place(set_btn_codec_h264, sx, 124, 98, 26);
        place(set_btn_codec_hevc, sx + 105, 124, 98, 26);
        place(set_btn_codec_mjpeg, sx + 210, 124, 98, 26);

        let s_title2 = make_lbl(hwnd_settings, "Focus Distance", font_bold);
        place(s_title2, sx, 166, sw, 20);
        let set_lbl_focus = make_lbl_id(hwnd_settings, "Target: 0.0 D | Lens: 0.0 D", 996, font_mono);
        place(set_lbl_focus, sx, 188, sw, 18);

        let set_btn_af_cont = make_btn(hwnd_settings, "[AF-C]", ID_SET_AF_CONT);
        let set_btn_af_single = make_btn(hwnd_settings, "AF-S", ID_SET_AF_SINGLE);
        let set_btn_af_manual = make_btn(hwnd_settings, "Manual", ID_SET_AF_MANUAL);
        let set_btn_af_inf = make_btn(hwnd_settings, "Infinity", ID_SET_AF_INF);
        place(set_btn_af_cont, sx, 212, 74, 26);
        place(set_btn_af_single, sx + 78, 212, 74, 26);
        place(set_btn_af_manual, sx + 156, 212, 74, 26);
        place(set_btn_af_inf, sx + 234, 212, 74, 26);

        place(make_btn(hwnd_settings, "Far -0.5", ID_SET_FOCUS_FAR), sx, 244, 74, 26);
        place(make_btn(hwnd_settings, "0 D (Inf)", ID_SET_FOCUS_0), sx + 78, 244, 74, 26);
        place(make_btn(hwnd_settings, "3 D", ID_SET_FOCUS_3), sx + 156, 244, 35, 26);
        place(make_btn(hwnd_settings, "8 D", ID_SET_FOCUS_8), sx + 195, 244, 35, 26);
        place(make_btn(hwnd_settings, "Near +", ID_SET_FOCUS_NEAR), sx + 234, 244, 74, 26);

        let s_title3 = make_lbl(hwnd_settings, "Exposure & White Balance", font_bold);
        place(s_title3, sx, 286, sw, 20);
        let set_lbl_exp = make_lbl_id(hwnd_settings, "Mode: Auto | EV: 0 | WB: Auto", 995, font_mono);
        place(set_lbl_exp, sx, 308, sw, 18);

        let set_btn_ae_auto = make_btn(hwnd_settings, "[Auto AE]", ID_SET_AE_AUTO);
        let set_btn_ae_man = make_btn(hwnd_settings, "Manual", ID_SET_AE_MAN);
        place(set_btn_ae_auto, sx, 332, 92, 26);
        place(set_btn_ae_man, sx + 96, 332, 82, 26);
        place(make_btn(hwnd_settings, "EV -", ID_SET_EV_MINUS), sx + 184, 332, 60, 26);
        place(make_btn(hwnd_settings, "EV +", ID_SET_EV_PLUS), sx + 248, 332, 60, 26);

        place(make_btn(hwnd_settings, "WB Auto", ID_SET_WB_AUTO), sx, 364, 98, 26);
        place(make_btn(hwnd_settings, "Daylight", ID_SET_WB_DAY), sx + 105, 364, 98, 26);
        place(make_btn(hwnd_settings, "Tungsten", ID_SET_WB_WARM), sx + 210, 364, 98, 26);

        let set_btn_vcam = make_btn(hwnd_settings, "Virtual Camera: Enabled", ID_SET_VCAM);
        place(set_btn_vcam, sx, 406, sw, 30);

        // Populate Performance Tip Dialog
        let tips_w = 346;
        place(
            make_lbl(hwnd_tips, "Device connected & streaming to Virtual Camera.", font_bold),
            14, 14, tips_w, 20,
        );
        place(
            make_lbl(hwnd_tips, "For the lowest CPU, GPU, and RAM usage:", font_ui),
            14, 42, tips_w, 18,
        );
        place(
            make_lbl(hwnd_tips, "• Click Hide Preview to stop preview rendering.", font_ui),
            14, 64, tips_w, 18,
        );
        place(
            make_lbl(hwnd_tips, "• Minimize PirateCam Lite while streaming in the background.", font_ui),
            14, 84, tips_w, 18,
        );
        place(make_btn(hwnd_tips, "Hide Preview & Minimize", ID_TIPS_HIDE_MIN), 14, 118, 224, 30);
        place(make_btn(hwnd_tips, "Close", ID_TIPS_CLOSE), 246, 118, 114, 30);

        ctrl.ui_notify.main_hwnd.store(hwnd_main.0 as isize, Ordering::Release);
        ctrl.ui_notify.preview_hwnd.store(hwnd_preview.0 as isize, Ordering::Release);

        let (logo_bgra, logo_w, logo_h) =
            build_piratecam_logo_bgra(28).unwrap_or_else(|| (Vec::new(), 0, 0));

        let mut app = Box::new(AppState {
            ctrl,
            hwnd_main,
            hwnd_preview,
            hwnd_settings,
            hwnd_tips,
            mode: ModeTab::Usb,
            target_fps: 60,
            adb_devices: Vec::new(),
            notice_text: String::new(),
            handled_connect_session_id: 0,
            pc_codecs: scan_pc_decoder_codecs(),
            was_minimized: false,
            startup_ticks: 0,
            logo_bgra,
            logo_w,
            logo_h,
            canvas_brush,
            surface_brush,
            ctrl_brush,
            ctrl_down_brush,
            well_brush,
            border_brush,
            accent_brush,
            red_brush,
            amber_brush,
            border_pen,
            accent_pen,
            font_brand,
            font_ui,
            font_bold,
            font_small,
            font_mono,
            lbl_brand,
            btn_tab_wifi,
            btn_tab_usb,
            btn_tab_wifis,
            btn_tab_public,
            btn_start,
            btn_test,
            btn_settings,
            lbl_field1,
            edit_ip,
            combo_usb,
            btn_scan,
            lbl_field2,
            edit_port,
            lbl_field3,
            edit_relay,
            edit_room,
            edit_pass,
            chk_video,
            chk_audio,
            btn_preview,
            lbl_preview_note,
            lbl_fps,
            btn_fps_24,
            btn_fps_30,
            btn_fps_60,
            btn_fps_120,
            lbl_res,
            btn_res_720,
            btn_res_1080,
            btn_res_4k,
            btn_lens,
            lbl_controls,
            btn_zoom_out,
            btn_zoom_in,
            btn_flash,
            btn_af,
            btn_flip,
            btn_rot,
            btn_jpg,
            btn_vcam,
            lbl_lcd_status,
            set_lbl_br_live,
            set_edit_br,
            set_lbl_focus,
            set_lbl_exp,
            set_btn_vcam,
            set_btn_codec_h264,
            set_btn_codec_hevc,
            set_btn_codec_mjpeg,
            set_btn_af_cont,
            set_btn_af_single,
            set_btn_af_manual,
            set_btn_af_inf,
            set_btn_ae_auto,
            set_btn_ae_man,
        });

        let mut client = RECT::default();
        let _ = GetClientRect(hwnd_main, &mut client);
        app.layout_main_controls(client.right - client.left, client.bottom - client.top);
        app.sync_mode_visibility();
        app.refresh_status_lcd();

        let app_ptr = Box::into_raw(app);
        SetWindowLongPtrW(hwnd_main, GWLP_USERDATA, app_ptr as isize);
        SetWindowLongPtrW(hwnd_settings, GWLP_USERDATA, app_ptr as isize);
        SetWindowLongPtrW(hwnd_tips, GWLP_USERDATA, app_ptr as isize);
        let _ = SetTimer(hwnd_main, TIMER_STATUS_ID, 500, None);

        let _ = ShowWindow(hwnd_main, SW_SHOW);
        let _ = UpdateWindow(hwnd_main);

        {
            let app_ref = &mut *app_ptr;
            app_ref.refresh_usb_list();
            if app_ref.adb_devices.is_empty() {
                app_ref.mode = ModeTab::Wifi;
                app_ref.sync_mode_visibility();
            }
            app_ref.refresh_status_lcd();
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut AppState;

    match msg {
        WM_GETMINMAXINFO => {
            let mmi = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
            mmi.ptMinTrackSize.x = 760;
            mmi.ptMinTrackSize.y = 440;
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            if !ptr.is_null() {
                let app = unsafe { &*ptr };
                if app.logo_w > 0 && app.logo_h > 0 && !app.logo_bgra.is_empty() {
                    let bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: app.logo_w,
                            biHeight: -app.logo_h,
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB.0,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    unsafe {
                        let _ = StretchDIBits(
                            hdc,
                            12,
                            12,
                            app.logo_w,
                            app.logo_h,
                            0,
                            0,
                            app.logo_w,
                            app.logo_h,
                            Some(app.logo_bgra.as_ptr() as *const core::ffi::c_void),
                            &bmi,
                            DIB_RGB_COLORS,
                            SRCCOPY,
                        );
                    }
                }
            }
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_DRAWITEM => {
            if !ptr.is_null() {
                let app = unsafe { &*ptr };
                let dis = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
                unsafe { app.draw_owner_button(dis) };
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_COMMAND => {
            if !ptr.is_null() {
                let app = unsafe { &mut *ptr };
                let ctrl_id = (wparam.0 & 0xFFFF) as u16;
                let notify_code = ((wparam.0 >> 16) & 0xFFFF) as u16;
                app.handle_command(ctrl_id, notify_code);
            }
            LRESULT(0)
        }
        WM_TIMER | WM_APP_STATUS_CHANGED => {
            if !ptr.is_null() {
                let app = unsafe { &mut *ptr };
                app.refresh_status_lcd();
            }
            LRESULT(0)
        }
        WM_SIZE => {
            if !ptr.is_null() {
                let app = unsafe { &mut *ptr };
                let minimized = unsafe { IsIconic(hwnd) }.as_bool();
                app.ctrl.ui_notify.minimized.store(minimized, Ordering::Relaxed);
                if minimized {
                    if !app.was_minimized {
                        app.was_minimized = true;
                        show_ctrl(app.hwnd_tips, false);
                        crate::session::trim_working_set();
                    }
                } else {
                    app.was_minimized = false;
                    let cw = (lparam.0 & 0xFFFF) as i16 as i32;
                    let ch = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    if cw > 100 && ch > 100 {
                        app.layout_main_controls(cw, ch);
                    }
                }
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            if !ptr.is_null() {
                let app = unsafe { &*ptr };
                let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
                let ctrl_hwnd = HWND(lparam.0 as *mut core::ffi::c_void);
                if ctrl_hwnd == app.lbl_lcd_status {
                    unsafe {
                        SetTextColor(hdc, COL_SEC);
                        SetBkColor(hdc, COL_WELL);
                    }
                    return LRESULT(app.well_brush.0 as isize);
                } else if ctrl_hwnd == app.lbl_preview_note {
                    unsafe {
                        SetTextColor(hdc, COL_MUTED);
                        SetBkMode(hdc, TRANSPARENT);
                    }
                    return LRESULT(app.canvas_brush.0 as isize);
                } else {
                    unsafe {
                        SetTextColor(hdc, COL_INK);
                        SetBkMode(hdc, TRANSPARENT);
                    }
                    return LRESULT(app.canvas_brush.0 as isize);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            if !ptr.is_null() {
                let app = unsafe { &*ptr };
                let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
                unsafe {
                    SetTextColor(hdc, COL_INK);
                    SetBkColor(hdc, COL_CTRL);
                }
                return LRESULT(app.ctrl_brush.0 as isize);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CLOSE => {
            if !ptr.is_null() {
                let app = unsafe { &mut *ptr };
                app.ctrl.disconnect();
                let _ = unsafe { KillTimer(hwnd, TIMER_STATUS_ID) };
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_DESTROY => {
            if !ptr.is_null() {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let app = Box::from_raw(ptr);
                    let _ = DeleteObject(HGDIOBJ(app.canvas_brush.0));
                    let _ = DeleteObject(HGDIOBJ(app.surface_brush.0));
                    let _ = DeleteObject(HGDIOBJ(app.ctrl_brush.0));
                    let _ = DeleteObject(HGDIOBJ(app.ctrl_down_brush.0));
                    let _ = DeleteObject(HGDIOBJ(app.well_brush.0));
                    let _ = DeleteObject(HGDIOBJ(app.border_brush.0));
                    let _ = DeleteObject(HGDIOBJ(app.accent_brush.0));
                    let _ = DeleteObject(HGDIOBJ(app.red_brush.0));
                    let _ = DeleteObject(HGDIOBJ(app.amber_brush.0));
                    let _ = DeleteObject(HGDIOBJ(app.border_pen.0));
                    let _ = DeleteObject(HGDIOBJ(app.accent_pen.0));
                    let _ = DeleteObject(HGDIOBJ(app.font_brand.0));
                    let _ = DeleteObject(HGDIOBJ(app.font_ui.0));
                    let _ = DeleteObject(HGDIOBJ(app.font_bold.0));
                    let _ = DeleteObject(HGDIOBJ(app.font_small.0));
                    let _ = DeleteObject(HGDIOBJ(app.font_mono.0));
                }
            }
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut AppState;

    match msg {
        WM_DRAWITEM => {
            if !ptr.is_null() {
                let app = unsafe { &*ptr };
                let dis = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
                unsafe { app.draw_owner_button(dis) };
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_COMMAND => {
            if !ptr.is_null() {
                let app = unsafe { &mut *ptr };
                let ctrl_id = (wparam.0 & 0xFFFF) as u16;
                let notify_code = ((wparam.0 >> 16) & 0xFFFF) as u16;
                app.handle_command(ctrl_id, notify_code);
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            if !ptr.is_null() {
                let app = unsafe { &*ptr };
                let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
                let ctrl_hwnd = HWND(lparam.0 as *mut core::ffi::c_void);
                let col = if ctrl_hwnd == app.set_lbl_br_live
                    || ctrl_hwnd == app.set_lbl_focus
                    || ctrl_hwnd == app.set_lbl_exp
                {
                    COL_SEC
                } else {
                    COL_INK
                };
                unsafe {
                    SetTextColor(hdc, col);
                    SetBkMode(hdc, TRANSPARENT);
                }
                return LRESULT(app.surface_brush.0 as isize);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CTLCOLOREDIT => {
            if !ptr.is_null() {
                let app = unsafe { &*ptr };
                let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
                unsafe {
                    SetTextColor(hdc, COL_INK);
                    SetBkColor(hdc, COL_CTRL);
                }
                return LRESULT(app.ctrl_brush.0 as isize);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CLOSE => {
            if !ptr.is_null() {
                let app = unsafe { &*ptr };
                show_ctrl(hwnd, false);
                set_text(app.btn_settings, "Camera Settings");
                unsafe {
                    let _ = InvalidateRect(app.btn_settings, None, false);
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn tips_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut AppState;

    match msg {
        WM_DRAWITEM => {
            if !ptr.is_null() {
                let app = unsafe { &*ptr };
                let dis = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
                unsafe { app.draw_owner_button(dis) };
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_COMMAND => {
            if !ptr.is_null() {
                let app = unsafe { &mut *ptr };
                let ctrl_id = (wparam.0 & 0xFFFF) as u16;
                let notify_code = ((wparam.0 >> 16) & 0xFFFF) as u16;
                app.handle_command(ctrl_id, notify_code);
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            if !ptr.is_null() {
                let app = unsafe { &*ptr };
                let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
                unsafe {
                    SetTextColor(hdc, COL_INK);
                    SetBkMode(hdc, TRANSPARENT);
                }
                return LRESULT(app.surface_brush.0 as isize);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CLOSE => {
            show_ctrl(hwnd, false);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn preview_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut PreviewCanvasState;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_APP_PREVIEW_READY => {
            unsafe {
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if !ptr.is_null() {
                let st = unsafe { &*ptr };
                let mut rc = RECT::default();
                let _ = unsafe { GetClientRect(hwnd, &mut rc) };
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let nx = (x / (rc.right.max(1) as f32)).clamp(0.0, 1.0);
                let ny = (y / (rc.bottom.max(1) as f32)).clamp(0.0, 1.0);
                st.ctrl.send_command(CameraCommand::TapToFocus {
                    norm_x: nx,
                    norm_y: ny,
                });
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut rc = RECT::default();
            let _ = unsafe { GetClientRect(hwnd, &mut rc) };

            if !ptr.is_null() {
                let st = unsafe { &*ptr };
                let preview_on = st.ctrl.ui_notify.preview_enabled.load(Ordering::Relaxed);
                let dib = st.preview_dib.lock();

                if preview_on
                    && dib.width > 0
                    && dib.height > 0
                    && dib.bgra.len() >= (dib.width as usize * dib.height as usize * 4)
                {
                    let dst_w = rc.right - rc.left;
                    let dst_h = rc.bottom - rc.top;
                    let src_aspect = (dib.width as f32) / (dib.height as f32);
                    let dst_aspect = (dst_w as f32) / (dst_h.max(1) as f32);
                    let (fit_w, fit_h) = if src_aspect > dst_aspect {
                        (dst_w, ((dst_w as f32) / src_aspect) as i32)
                    } else {
                        (((dst_h as f32) * src_aspect) as i32, dst_h)
                    };
                    let ox = (dst_w - fit_w) / 2;
                    let oy = (dst_h - fit_h) / 2;

                    if ox > 0 || oy > 0 {
                        unsafe { FillRect(hdc, &rc, st.well_brush) };
                    }

                    let bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: dib.width as i32,
                            biHeight: -(dib.height as i32),
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB.0,
                            biSizeImage: dib.bgra.len() as u32,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    unsafe {
                        SetStretchBltMode(hdc, COLORONCOLOR);
                        StretchDIBits(
                            hdc,
                            ox,
                            oy,
                            fit_w,
                            fit_h,
                            0,
                            0,
                            dib.width as i32,
                            dib.height as i32,
                            Some(dib.bgra.as_ptr() as *const core::ffi::c_void),
                            &bmi,
                            DIB_RGB_COLORS,
                            SRCCOPY,
                        );
                    }
                } else {
                    unsafe {
                        FillRect(hdc, &rc, st.well_brush);
                        if preview_on {
                            SetBkMode(hdc, TRANSPARENT);
                            SetTextColor(hdc, COL_MUTED);
                            let old_font = SelectObject(hdc, HGDIOBJ(st.font_ui.0));
                            let mut text_w = wide("No signal");
                            let _ = DrawTextW(
                                hdc,
                                &mut text_w,
                                &mut rc,
                                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                            );
                            SelectObject(hdc, old_font);
                        }
                    }
                }
            }
            unsafe {
                let _ = EndPaint(hwnd, &mut ps);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if !ptr.is_null() {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(ptr));
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
