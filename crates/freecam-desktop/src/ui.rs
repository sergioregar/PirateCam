//! PirateCam Desktop — Obsidian Black / Pirate Crimson Red / Pure White Studio UI.
//!
//! Layout:
//! - Frameless integrated titlebar: Brand mark + Connect / Test Camera (or Stop) + window caption controls
//! - Left column: Aspect-preserving live viewfinder (+ crimson/white No Signal backdrop) & compact centered quick-controls dock
//! - Right column (always open): Segmented tabs (Video & Lens / Focus & Exp / VCam & Audio)
//!   with collapsible hide/show sections (all open by default).

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use egui::{
    Align, Align2, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Frame, Layout, Margin,
    Pos2, Rect, ResizeDirection, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextStyle,
    TextureHandle, TextureOptions, Ui, Vec2, ViewportCommand,
};

use freecam_protocol::camera::{
    CameraCommand, ExposureMode, FocusMode, StabilizationMode, VideoCodec, WhiteBalanceMode,
};
use freecam_protocol::{DEFAULT_RELAY_PORT, DEFAULT_STREAM_PORT};
use freecam_transport::public_net::generate_room_code;
use freecam_transport::usb::AdbDevice;

use crate::profiles::{
    AdaptedProfilePlan, ProfileSettings, ProfileStore, adapt_profile_to_capabilities,
    diff_profile_settings, is_optics_default, optics_reset_commands, validate_profile_name,
};
use crate::session::{
    ConnectOptions, ConnectTarget, ConnectionStatus, DesktopController, recommended_bitrate_kbps,
};
use crate::ui_widgets::{
    ACCENT, ACCENT_BRIGHT, ACCENT_SUBTLE, AMBER_SUBTLE, CANVAS_BG, CTRL_BG, CaptionButton,
    GREEN_SUBTLE, HAIRLINE, INK_MUTED, INK_PRIMARY, INK_SECONDARY, IconKind, LED_AMBER, LED_GREEN,
    LED_RED, PANEL_BG, TOPBAR_BG, WELL_BG, collapsible_section_header, crimson_slider_f32,
    crimson_slider_u32, format_with_commas, icon_pill_button, paint_icon,
    paint_no_signal_backdrop, paint_no_signal_overlay, radio_lens_row, segmented_tabs_3,
    toggle_switch, window_caption_button,
};
use crate::updater::{CURRENT_VERSION, UpdateController, UpdateState};
use crate::video_decoder::{PcCodecSupport, scan_pc_decoder_codecs};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectModeTab {
    WifiLan,
    Usb,
    WifiServer,
    PublicNet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    LensVideo,
    FocusExposure,
    VcamAudio,
}

const PIRATECAM_LOGO_PNG: &[u8] = include_bytes!("../../../assets/piratecam_logo_256.png");

/// Decodes the embedded transparent PirateCam PNG logo at `target_size` with Lanczos3 sampling.
pub fn decode_piratecam_logo_rgba(target_size: u32) -> Option<(Vec<u8>, u32, u32)> {
    let img = image::load_from_memory_with_format(PIRATECAM_LOGO_PNG, image::ImageFormat::Png).ok()?;
    let resized = if img.width() == target_size && img.height() == target_size {
        img
    } else {
        img.resize_exact(
            target_size,
            target_size,
            image::imageops::FilterType::Lanczos3,
        )
    };
    let rgba = resized.to_rgba8();
    let w = rgba.width();
    let h = rgba.height();
    Some((rgba.into_raw(), w, h))
}

pub struct FreeCamDesktopApp {
    ctrl: DesktopController,
    video_texture: Option<TextureHandle>,
    idle_wave_texture: Option<TextureHandle>,
    brand_logo_texture: Option<TextureHandle>,
    uploaded_seq: u64,
    preview_fps_count: u32,
    preview_fps_window: Instant,
    preview_fps: f32,
    no_signal_fade_t: f32,
    was_simulator_active: bool,

    // Modal & studio panel state
    show_connect_modal: bool,
    handled_connect_session_id: u64,
    show_perf_tips_modal: bool,
    pc_codecs: PcCodecSupport,
    show_preview: bool,
    was_minimized: bool,
    window_occluded: bool,
    last_occlusion_check: Instant,
    tray: Option<crate::tray::SystemTray>,
    main_hwnd: Option<isize>,
    hidden_to_tray: bool,
    close_to_tray: bool,
    quitting: bool,
    vcam_registered: (bool, String),
    started_at: Instant,
    did_startup_trim: bool,
    settings_tab: SettingsTab,
    connect_tab: ConnectModeTab,
    show_grid: bool,
    tap_focus_reticle: Option<(f32, f32, Instant)>,
    action_notice: Option<(String, Instant)>,
    action_notice_is_amber: bool,

    // Persistent Profiles
    profile_store: ProfileStore,
    active_profile_id: Option<String>,
    applied_baseline: Option<ProfileSettings>,
    auto_profile_applied_session_id: u64,
    show_profile_dropdown: bool,
    profile_trigger_rect: Option<Rect>,
    show_save_profile_modal: bool,
    save_profile_name_draft: String,
    save_profile_set_main: bool,
    save_profile_error: Option<String>,
    pending_load_after_save: Option<String>,
    rename_profile_id: Option<String>,
    rename_profile_draft: String,
    rename_profile_error: Option<String>,
    delete_profile_id: Option<String>,
    unsaved_switch_target_id: Option<String>,
    last_adaptation: Option<AdaptedProfilePlan>,
    show_adaptation_modal: bool,

    // Collapsible sections across all tabs (all open by default)
    sec_status_open: bool,
    sec_lenses_open: bool,
    sec_stream_open: bool,
    sec_stab_open: bool,
    sec_focus_open: bool,
    sec_exposure_open: bool,
    sec_wb_open: bool,
    sec_vcam_open: bool,
    sec_audio_open: bool,

    // Live-throttled Bitrate, Focus, Exposure & White Balance sliders
    bitrate_draft_kbps: u32,
    bitrate_last_sent: Option<Instant>,
    bitrate_pending: bool,
    focus_draft_diopters: f32,
    focus_last_sent: Option<Instant>,
    focus_pending: bool,
    ev_draft_steps: i32,
    ev_last_sent: Option<Instant>,
    ev_pending: bool,
    iso_draft: u32,
    shutter_draft_us: u32,
    exp_last_sent: Option<Instant>,
    exp_pending: bool,
    wb_draft_kelvin: u32,
    wb_last_sent: Option<Instant>,
    wb_pending: bool,

    // Connect modal shared options
    port_input: String,
    opt_video: bool,
    opt_audio: bool,
    opt_fps: u32,

    // Wi-Fi (LAN)
    wifi_ip_input: String,
    wifi_passphrase: String,

    // USB (ADB)
    adb_devices: Vec<AdbDevice>,
    selected_adb_serial: String,
    adb_status: String,

    // Create Wi-Fi Server (Reverse Connect)
    pc_local_ip: String,

    // Public Network
    relay_addr_input: String,
    public_room_code: String,
    public_passphrase: String,

    // Local audio controls
    audio_gain: f32,
    audio_muted: bool,

    // In-app updater
    updater: UpdateController,
    show_update_modal: bool,
    update_prompted_version: Option<String>,
}

impl FreeCamDesktopApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        configure_piratecam_theme(&cc.egui_ctx);
        let brand_logo_texture = decode_piratecam_logo_rgba(64).map(|(rgba, width, height)| {
            let color_img =
                egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], &rgba);
            cc.egui_ctx.load_texture(
                "piratecam-brand-logo",
                color_img,
                TextureOptions::LINEAR,
            )
        });
        let (iw, ih, idle_rgba) = crate::simulator::PhoneSimulator::render_idle_silk_frame();
        let idle_img =
            egui::ColorImage::from_rgba_unmultiplied([iw as usize, ih as usize], &idle_rgba);
        let idle_wave_texture = Some(cc.egui_ctx.load_texture(
            "piratecam-idle-wave",
            idle_img,
            TextureOptions::LINEAR,
        ));

        let ctrl = DesktopController::new();
        ctrl.set_repaint_context(cc.egui_ctx.clone());
        let updater = UpdateController::new(cc.egui_ctx.clone());
        updater.start_background_check();
        let pc_local_ip = ctrl.local_pc_ip();
        let (adb_devices, adb_status) = match ctrl.scan_adb_devices() {
            Ok(list) => {
                let msg = if list.is_empty() {
                    "No USB phone detected (enable USB Debugging)".into()
                } else {
                    format!("{} USB phone(s) ready", list.len())
                };
                (list, msg)
            }
            Err(e) => (Vec::new(), e),
        };
        let selected_adb_serial = adb_devices
            .first()
            .map(|d| d.serial.clone())
            .unwrap_or_default();

        Self {
            ctrl,
            video_texture: None,
            idle_wave_texture,
            brand_logo_texture,
            uploaded_seq: 0,
            preview_fps_count: 0,
            preview_fps_window: Instant::now(),
            preview_fps: 0.0,
            no_signal_fade_t: 1.0,
            was_simulator_active: false,
            show_connect_modal: false,
            handled_connect_session_id: 0,
            show_perf_tips_modal: false,
            pc_codecs: scan_pc_decoder_codecs(),
            show_preview: true,
            was_minimized: false,
            window_occluded: false,
            last_occlusion_check: Instant::now(),
            tray: crate::tray::SystemTray::new(Some(cc.egui_ctx.clone())),
            main_hwnd: None,
            hidden_to_tray: false,
            close_to_tray: false,
            quitting: false,
            vcam_registered: crate::tray::check_vcam_registration(),
            started_at: Instant::now(),
            did_startup_trim: false,
            settings_tab: SettingsTab::LensVideo,
            connect_tab: ConnectModeTab::WifiLan,
            show_grid: false,
            tap_focus_reticle: None,
            action_notice: None,
            action_notice_is_amber: false,
            profile_store: ProfileStore::load_default(),
            active_profile_id: None,
            applied_baseline: None,
            auto_profile_applied_session_id: 0,
            show_profile_dropdown: false,
            profile_trigger_rect: None,
            show_save_profile_modal: false,
            save_profile_name_draft: String::new(),
            save_profile_set_main: false,
            save_profile_error: None,
            pending_load_after_save: None,
            rename_profile_id: None,
            rename_profile_draft: String::new(),
            rename_profile_error: None,
            delete_profile_id: None,
            unsaved_switch_target_id: None,
            last_adaptation: None,
            show_adaptation_modal: false,
            sec_status_open: false,
            sec_lenses_open: false,
            sec_stream_open: false,
            sec_stab_open: false,
            sec_focus_open: false,
            sec_exposure_open: false,
            sec_wb_open: false,
            sec_vcam_open: false,
            sec_audio_open: false,
            bitrate_draft_kbps: 10_000,
            bitrate_last_sent: None,
            bitrate_pending: false,
            focus_draft_diopters: 0.0,
            focus_last_sent: None,
            focus_pending: false,
            ev_draft_steps: 0,
            ev_last_sent: None,
            ev_pending: false,
            iso_draft: 400,
            shutter_draft_us: 16_667,
            exp_last_sent: None,
            exp_pending: false,
            wb_draft_kelvin: 5500,
            wb_last_sent: None,
            wb_pending: false,
            port_input: DEFAULT_STREAM_PORT.to_string(),
            opt_video: true,
            opt_audio: true,
            opt_fps: 30,
            wifi_ip_input: "192.168.0.100".into(),
            wifi_passphrase: String::new(),
            adb_devices,
            selected_adb_serial,
            adb_status,
            pc_local_ip,
            relay_addr_input: format!("127.0.0.1:{DEFAULT_RELAY_PORT}"),
            public_room_code: generate_room_code(),
            public_passphrase: String::new(),
            audio_gain: 1.0,
            audio_muted: false,
            updater,
            show_update_modal: false,
            update_prompted_version: None,
        }
    }

    fn parsed_port(&self) -> u16 {
        self.port_input
            .trim()
            .parse::<u16>()
            .unwrap_or(DEFAULT_STREAM_PORT)
    }

    fn connect_options(&self) -> ConnectOptions {
        ConnectOptions {
            video_enabled: self.opt_video,
            audio_enabled: self.opt_audio,
            target_fps: 30,
        }
    }

    fn apply_target_fps(&mut self, state: &freecam_protocol::camera::ActiveCameraState, new_fps: u32) {
        let clamped = new_fps.clamp(24, 120);
        self.opt_fps = clamped;
        let manual = self.ctrl.manual_bitrate_kbps.load(Ordering::Relaxed);
        let bitrate = if manual > 0 {
            manual
        } else {
            recommended_bitrate_kbps(state.width, state.height, clamped)
        };
        self.ctrl.send_command(CameraCommand::SetStreamProfile {
            width: state.width,
            height: state.height,
            fps: clamped,
            codec: state.codec,
            bitrate_kbps: bitrate,
        });
    }

    fn set_notice(&mut self, msg: impl Into<String>) {
        self.action_notice = Some((msg.into(), Instant::now()));
        self.action_notice_is_amber = false;
    }

    fn set_amber_notice(&mut self, msg: impl Into<String>) {
        self.action_notice = Some((msg.into(), Instant::now()));
        self.action_notice_is_amber = true;
    }

    fn capture_current_profile_settings(
        &self,
        state: &freecam_protocol::camera::ActiveCameraState,
    ) -> ProfileSettings {
        let manual_bps = self.ctrl.manual_bitrate_kbps.load(Ordering::Relaxed);
        let active_dev = self.ctrl.audio.lock().active_device_name().to_string();
        let audio_device = if active_dev.is_empty() || active_dev == "System Default" {
            None
        } else {
            Some(active_dev)
        };
        ProfileSettings::from_live(
            state,
            manual_bps,
            self.ctrl.vcam_enabled.load(Ordering::Relaxed),
            self.ctrl.vcam_mirror_h.load(Ordering::Relaxed),
            self.ctrl.vcam_flip_v.load(Ordering::Relaxed),
            audio_device,
            self.audio_gain,
            self.audio_muted,
            self.show_preview,
            self.show_grid,
        )
    }

    fn current_profile_diffs(
        &self,
        state: &freecam_protocol::camera::ActiveCameraState,
    ) -> Vec<String> {
        let current = self.capture_current_profile_settings(state);
        if let Some(ref base) = self.applied_baseline {
            diff_profile_settings(base, &current)
        } else if let Some(ref aid) = self.active_profile_id {
            if let Some(p) = self.profile_store.get(aid) {
                return diff_profile_settings(&p.settings, &current);
            }
            Vec::new()
        } else {
            Vec::new()
        }
    }

    fn persist_profile_store(&mut self) {
        if let Err(e) = self.profile_store.save_default() {
            self.set_notice(e);
        }
    }

    fn apply_adapted_profile(
        &mut self,
        profile_id: &str,
        plan: AdaptedProfilePlan,
        is_auto_main: bool,
    ) {
        let eff = &plan.effective;
        self.opt_fps = eff.camera.fps.clamp(24, 120);
        self.ctrl.manual_bitrate_kbps.store(
            if eff.camera.manual_bitrate {
                eff.camera.bitrate_kbps
            } else {
                0
            },
            Ordering::Relaxed,
        );

        for cmd in &plan.commands {
            self.ctrl.send_command(cmd.clone());
        }

        // Apply desktop Output settings
        self.ctrl
            .vcam_enabled
            .store(eff.output.vcam_enabled, Ordering::Relaxed);
        self.ctrl
            .vcam_mirror_h
            .store(eff.output.vcam_mirror_h, Ordering::Relaxed);
        self.ctrl
            .vcam_flip_v
            .store(eff.output.vcam_flip_v, Ordering::Relaxed);
        self.ctrl.sync_vcam_flags();

        self.opt_audio = eff.output.audio_enabled;
        self.audio_gain = eff.output.audio_gain.clamp(0.0, 2.0);
        self.audio_muted = eff.output.audio_muted;
        {
            let mut eng = self.ctrl.audio.lock();
            eng.set_gain(self.audio_gain);
            eng.set_muted(self.audio_muted);
            let _ = eng.select_device(eff.output.audio_device.as_deref());
        }

        if self.show_preview != eff.output.show_preview {
            self.set_preview_visible(eff.output.show_preview);
        }
        self.show_grid = eff.output.show_grid;

        // Sync live-throttled drafts
        self.bitrate_draft_kbps = eff.camera.bitrate_kbps.clamp(250, 50_000);
        self.bitrate_pending = false;
        self.bitrate_last_sent = None;
        self.focus_draft_diopters = eff.optics.manual_focus_diopters.max(0.0);
        self.focus_pending = false;
        self.focus_last_sent = None;
        self.ev_draft_steps = eff.optics.ev_compensation;
        self.ev_pending = false;
        self.ev_last_sent = None;
        self.iso_draft = eff.optics.manual_iso.max(50);
        self.shutter_draft_us = ((eff.optics.manual_exposure_ns / 1000) as u32).max(50);
        self.exp_pending = false;
        self.exp_last_sent = None;
        self.wb_draft_kelvin = eff.optics.manual_kelvin.clamp(2500, 9000);
        self.wb_pending = false;
        self.wb_last_sent = None;

        self.active_profile_id = Some(profile_id.to_string());
        self.profile_store.last_active_id = Some(profile_id.to_string());
        let saved_ok = self.profile_store.save_default();
        self.applied_baseline = Some(plan.effective.clone());

        if let Err(e) = saved_ok {
            self.set_notice(e);
            return;
        }

        if !plan.adjustments.is_empty() {
            let prefix = if is_auto_main { "Main profile" } else { "Profile" };
            let msg = format!(
                "{prefix} \"{}\" adapted for {} ({}×{} {}fps) — click for details",
                plan.profile_name,
                plan.device_name,
                eff.camera.width,
                eff.camera.height,
                eff.camera.fps
            );
            self.last_adaptation = Some(plan);
            self.set_amber_notice(msg);
        } else {
            self.last_adaptation = None;
            let prefix = if is_auto_main { "Loaded Main profile" } else { "Loaded profile" };
            self.set_notice(format!("{prefix} \"{}\"", plan.profile_name));
        }
    }

    fn load_profile_now(
        &mut self,
        target_id: &str,
        caps: Option<&freecam_protocol::camera::DeviceCapabilities>,
        is_auto_main: bool,
    ) {
        let Some(profile) = self.profile_store.get(target_id).cloned() else {
            return;
        };
        let audio_devices = self.ctrl.audio.lock().available_devices().to_vec();
        let plan =
            adapt_profile_to_capabilities(&profile, caps, &self.pc_codecs, &audio_devices);
        self.apply_adapted_profile(target_id, plan, is_auto_main);
    }

    fn request_load_profile(
        &mut self,
        target_id: &str,
        state: &freecam_protocol::camera::ActiveCameraState,
        caps: Option<&freecam_protocol::camera::DeviceCapabilities>,
    ) {
        self.show_profile_dropdown = false;
        let diffs = self.current_profile_diffs(state);
        if self.active_profile_id.as_deref() == Some(target_id) && diffs.is_empty() {
            return;
        }
        if !diffs.is_empty() {
            self.unsaved_switch_target_id = Some(target_id.to_string());
        } else {
            self.load_profile_now(target_id, caps, false);
        }
    }

    fn open_save_new_profile_modal(&mut self, suggested_name: &str, set_main: bool) {
        self.show_profile_dropdown = false;
        self.show_save_profile_modal = true;
        self.save_profile_name_draft = suggested_name.to_string();
        self.save_profile_set_main = set_main;
        self.save_profile_error = None;
    }

    fn save_active_profile_changes(
        &mut self,
        state: &freecam_protocol::camera::ActiveCameraState,
    ) -> bool {
        let Some(active_id) = self.active_profile_id.clone() else {
            return false;
        };
        let settings = self.capture_current_profile_settings(state);
        let Some(name) = self.profile_store.get(&active_id).map(|p| p.name.clone()) else {
            return false;
        };
        if self.profile_store.update_profile_settings(&active_id, settings.clone()) {
            self.applied_baseline = Some(settings);
            self.persist_profile_store();
            self.set_notice(format!("Saved changes to \"{name}\""));
            true
        } else {
            false
        }
    }

    fn reset_optics_to_default(&mut self) {
        self.focus_draft_diopters = 0.0;
        self.focus_pending = false;
        self.focus_last_sent = None;
        self.ev_draft_steps = 0;
        self.ev_pending = false;
        self.ev_last_sent = None;
        self.iso_draft = 400;
        self.shutter_draft_us = 16_667;
        self.exp_pending = false;
        self.exp_last_sent = None;
        self.wb_draft_kelvin = 5500;
        self.wb_pending = false;
        self.wb_last_sent = None;
        for cmd in optics_reset_commands() {
            self.ctrl.send_command(cmd);
        }
        self.set_notice("Optics reset to default (AF-C · Auto AE · Auto WB)");
    }

    fn set_hidden_to_tray(&mut self, hide: bool, ctx: &egui::Context) {
        if self.main_hwnd.is_none() {
            self.main_hwnd = crate::tray::find_main_hwnd();
        }
        self.hidden_to_tray = hide;
        if !hide {
            self.window_occluded = false;
        }
        self.ctrl
            .window_minimized
            .store(hide, Ordering::Relaxed);
        if hide {
            self.video_texture = None;
            self.uploaded_seq = 0;
            self.preview_fps = 0.0;
            self.preview_fps_count = 0;
            self.ctrl.shared.lock().latest_preview = None;
            crate::session::trim_working_set();
        }
        crate::tray::set_main_window_hidden(self.main_hwnd, hide);
        ctx.request_repaint();
    }

    fn upload_latest_frame(&mut self, ctx: &egui::Context) -> bool {
        let win_minimized = crate::tray::is_main_window_minimized(self.main_hwnd);
        let minimized = self.hidden_to_tray
            || win_minimized
            || (ctx.input(|i| i.viewport().minimized) == Some(true));
        let focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);
        self.ctrl.window_unfocused.store(!focused, Ordering::Relaxed);

        if minimized {
            self.window_occluded = false;
            self.ctrl.window_minimized.store(true, Ordering::Relaxed);
            if !self.was_minimized {
                self.was_minimized = true;
                self.video_texture = None;
                self.uploaded_seq = 0;
                self.preview_fps = 0.0;
                self.preview_fps_count = 0;
                self.ctrl.shared.lock().latest_preview = None;
                crate::session::trim_working_set();
            }
            return false;
        }
        self.was_minimized = false;

        if focused {
            self.window_occluded = false;
        } else if self.last_occlusion_check.elapsed() >= Duration::from_millis(400) {
            self.last_occlusion_check = Instant::now();
            self.window_occluded = crate::tray::is_main_window_occluded(self.main_hwnd);
        }
        self.ctrl
            .window_minimized
            .store(self.window_occluded, Ordering::Relaxed);

        if self.window_occluded {
            self.ctrl.shared.lock().latest_preview = None;
            return false;
        }

        if !self.show_preview {
            if self.video_texture.is_some() {
                self.video_texture = None;
                self.uploaded_seq = 0;
                self.preview_fps = 0.0;
                self.preview_fps_count = 0;
            }
            return false;
        }

        let (is_connected_or_live, new_seq, maybe_preview, latest_seq) = {
            let mut st = self.ctrl.shared.lock();
            let live = matches!(st.status, ConnectionStatus::Connected { .. });
            if !live {
                st.latest_preview = None;
                (false, 0, None, 0)
            } else if st.latest_preview.is_some() {
                (true, st.frame_seq, st.latest_preview.take(), st.frame_seq)
            } else {
                (true, self.uploaded_seq, None, self.uploaded_seq)
            }
        };

        if !is_connected_or_live {
            self.video_texture = None;
            self.uploaded_seq = 0;
            self.preview_fps = 0.0;
            self.preview_fps_count = 0;
            return false;
        }

        if let Some(color_image) = maybe_preview {
            match &mut self.video_texture {
                Some(tex) => tex.set(color_image, TextureOptions::LINEAR),
                None => {
                    self.video_texture = Some(ctx.load_texture(
                        "piratecam-live-feed",
                        color_image,
                        TextureOptions::LINEAR,
                    ));
                }
            }
            self.uploaded_seq = new_seq;
            self.preview_fps_count += 1;
            let elapsed = self.preview_fps_window.elapsed().as_secs_f32();
            if elapsed >= 0.5 {
                self.preview_fps = (self.preview_fps_count as f32) / elapsed;
                self.preview_fps_count = 0;
                self.preview_fps_window = Instant::now();
            }
        }

        latest_seq != self.uploaded_seq
    }

    fn set_preview_visible(&mut self, visible: bool) {
        self.show_preview = visible;
        self.ctrl.preview_visible.store(visible, Ordering::Relaxed);
        if !visible {
            self.video_texture = None;
            self.uploaded_seq = 0;
            self.preview_fps = 0.0;
            self.preview_fps_count = 0;
            self.ctrl.shared.lock().latest_preview = None;
            crate::session::trim_working_set();
        }
    }
}

fn handle_frameless_window_edges(ctx: &egui::Context, is_maximized: bool) {
    if is_maximized {
        return;
    }
    let screen = ctx.screen_rect();
    let (pointer_pos, primary_pressed) = ctx.input(|i| {
        (
            i.pointer.hover_pos().or_else(|| i.pointer.interact_pos()),
            i.pointer.primary_pressed(),
        )
    });
    let Some(pos) = pointer_pos else {
        return;
    };

    let edge_x = 6.0_f32;
    let edge_top = 4.0_f32;
    let edge_bot = 6.0_f32;

    let left = pos.x - screen.left() <= edge_x;
    let right = screen.right() - pos.x <= edge_x;
    let top = pos.y - screen.top() <= edge_top;
    let bottom = screen.bottom() - pos.y <= edge_bot;

    let dir = match (left, right, top, bottom) {
        (true, _, true, _) => Some((ResizeDirection::NorthWest, CursorIcon::ResizeNwSe)),
        (_, true, true, _) => Some((ResizeDirection::NorthEast, CursorIcon::ResizeNeSw)),
        (true, _, _, true) => Some((ResizeDirection::SouthWest, CursorIcon::ResizeNeSw)),
        (_, true, _, true) => Some((ResizeDirection::SouthEast, CursorIcon::ResizeNwSe)),
        (true, _, _, _) => Some((ResizeDirection::West, CursorIcon::ResizeHorizontal)),
        (_, true, _, _) => Some((ResizeDirection::East, CursorIcon::ResizeHorizontal)),
        (_, _, true, _) => Some((ResizeDirection::North, CursorIcon::ResizeVertical)),
        (_, _, _, true) => Some((ResizeDirection::South, CursorIcon::ResizeVertical)),
        _ => None,
    };

    if let Some((resize_dir, cursor)) = dir {
        ctx.set_cursor_icon(cursor);
        if primary_pressed {
            ctx.send_viewport_cmd(ViewportCommand::BeginResize(resize_dir));
        }
    }
}

fn centered_video_rect(bounds: Rect, tex_size: Vec2) -> Rect {
    let aspect = (tex_size.x / tex_size.y.max(1.0)).max(0.2);
    let mut fit_w = bounds.width().max(1.0);
    let mut fit_h = fit_w / aspect;
    if fit_h > bounds.height().max(1.0) {
        fit_h = bounds.height().max(1.0);
        fit_w = fit_h * aspect;
    }
    Rect::from_center_size(bounds.center(), Vec2::new(fit_w, fit_h))
}

/// Maps a normalized click position `(dx, dy)` in the displayed viewfinder back to the
/// unrotated/unmirrored raw camera sensor frame, matching `transform_rgba_into`.
fn display_norm_to_sensor_norm(
    dx: f32,
    dy: f32,
    rotation_deg: u16,
    mirror_h: bool,
    mirror_v: bool,
) -> (f32, f32) {
    let x = dx.clamp(0.0, 1.0);
    let y = dy.clamp(0.0, 1.0);
    let (mut sx, mut sy) = match rotation_deg % 360 {
        90 => (y, 1.0 - x),
        180 => (1.0 - x, 1.0 - y),
        270 => (1.0 - y, x),
        _ => (x, y),
    };
    if mirror_h {
        sx = 1.0 - sx;
    }
    if mirror_v {
        sy = 1.0 - sy;
    }
    (sx.clamp(0.0, 1.0), sy.clamp(0.0, 1.0))
}

fn poll_live_slider(
    changed: bool,
    dragged: bool,
    last_sent: &mut Option<Instant>,
    pending: &mut bool,
    interval: Duration,
) -> bool {
    if changed {
        *pending = true;
    }
    if !*pending {
        if !dragged {
            *last_sent = None;
        }
        return false;
    }
    if !dragged {
        *pending = false;
        *last_sent = None;
        return true;
    }
    if last_sent.map(|t| t.elapsed() >= interval).unwrap_or(true) {
        *pending = false;
        *last_sent = Some(Instant::now());
        return true;
    }
    false
}

impl eframe::App for FreeCamDesktopApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.main_hwnd.is_none() {
            self.main_hwnd = crate::tray::find_main_hwnd();
        }
        if self.hidden_to_tray && crate::tray::is_main_window_visible(self.main_hwnd) {
            self.hidden_to_tray = false;
            self.ctrl.window_minimized.store(false, Ordering::Relaxed);
        }
        if !self.did_startup_trim && self.started_at.elapsed() >= Duration::from_millis(2500) {
            self.did_startup_trim = true;
            crate::session::trim_working_set();
        }

        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            let tray_quit = self
                .tray
                .as_ref()
                .is_some_and(|t| t.is_quit_requested());
            if self.close_to_tray && !tray_quit && self.tray.is_some() {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.set_hidden_to_tray(true, ctx);
            } else {
                self.quitting = true;
                self.ctrl.disconnect();
                self.tray.take();
            }
        }

        let tray_action = self.tray.as_ref().and_then(|t| t.poll());
        if let Some(action) = tray_action {
            match action {
                crate::tray::TrayAction::ShowWindow => self.set_hidden_to_tray(false, ctx),
                crate::tray::TrayAction::QuitApp => {
                    self.quitting = true;
                    self.ctrl.disconnect();
                    self.tray.take();
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }

        let update_state = self.updater.state();
        match &update_state {
            UpdateState::Available(manifest) => {
                if self.update_prompted_version.as_deref() != Some(manifest.version.as_str()) {
                    self.update_prompted_version = Some(manifest.version.clone());
                    self.show_update_modal = true;
                }
            }
            UpdateState::ReadyToExit(_) => {
                self.quitting = true;
                self.ctrl.stop_session();
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            _ => {}
        }

        let more_frames_pending = self.upload_latest_frame(ctx);

        // When hidden to system tray or minimized, skip 100% of egui widget layout,
        // vector tessellation, and GPU draw calls so background streaming uses ~0% 3D GPU.
        if (self.hidden_to_tray || self.was_minimized) && !self.quitting {
            ctx.request_repaint_after(if self.hidden_to_tray {
                Duration::from_secs(5)
            } else {
                Duration::from_secs(2)
            });
            return;
        }

        let is_maximized = ctx.input(|i| i.viewport().maximized) == Some(true);
        handle_frameless_window_edges(ctx, is_maximized);

        if more_frames_pending {
            ctx.request_repaint();
        }

        let snapshot = {
            let st = self.ctrl.shared.lock();
            (
                st.session_id,
                st.status.clone(),
                st.is_simulator,
                st.sim_stopping,
                st.sim_stop_progress,
                st.capabilities.clone(),
                st.camera_state.clone(),
                st.telemetry.clone(),
                st.rx_fps,
                st.out_fps,
                st.rx_bitrate_kbps,
                st.rtt_ms,
                st.decoder_backend.clone(),
                st.vcam_active,
                st.vcam_error.clone(),
                st.last_log.clone(),
            )
        };
        let (
            session_id,
            status,
            is_simulator,
            sim_stopping,
            sim_stop_progress,
            capabilities,
            cam_state,
            telemetry,
            rx_fps,
            out_fps,
            rx_bitrate_kbps,
            rtt_ms,
            decoder_backend,
            vcam_active,
            vcam_error,
            _last_log,
        ) = snapshot;

        let is_connected = matches!(status, ConnectionStatus::Connected { .. });
        let is_busy = matches!(
            status,
            ConnectionStatus::Connected { .. } | ConnectionStatus::Connecting(_)
        );

        if is_simulator {
            self.was_simulator_active = true;
        } else if self.was_simulator_active && matches!(status, ConnectionStatus::Disconnected) {
            self.was_simulator_active = false;
            self.ctrl.finalize_idle_audio();
        }

        // Smooth opacity crossfade for the centered "No Signal" icon + text
        let frame_dt = ctx.input(|i| i.unstable_dt).clamp(0.001, 0.05);
        let want_no_signal_alpha = if !is_busy {
            1.0
        } else if is_simulator && sim_stopping {
            ((sim_stop_progress - 0.52) / 0.45).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let alpha_step = frame_dt / 0.42;
        if self.no_signal_fade_t < want_no_signal_alpha {
            self.no_signal_fade_t = (self.no_signal_fade_t + alpha_step).min(want_no_signal_alpha);
        } else if self.no_signal_fade_t > want_no_signal_alpha {
            self.no_signal_fade_t = (self.no_signal_fade_t - alpha_step).max(want_no_signal_alpha);
        }

        if update_state.is_busy() {
            ctx.request_repaint_after(Duration::from_millis(33));
        } else if self.bitrate_pending
            || self.focus_pending
            || self.ev_pending
            || self.exp_pending
            || self.wb_pending
        {
            ctx.request_repaint_after(Duration::from_millis(33));
        } else if self.hidden_to_tray || self.was_minimized {
            ctx.request_repaint_after(Duration::from_secs(2));
        } else if self.window_occluded {
            ctx.request_repaint_after(Duration::from_millis(600));
        } else if !self.show_preview {
            ctx.request_repaint_after(Duration::from_millis(500));
        } else if self.tap_focus_reticle.is_some()
            || sim_stopping
            || (self.no_signal_fade_t > 0.005 && self.no_signal_fade_t < 0.995)
        {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if is_connected {
            ctx.request_repaint_after(Duration::from_millis(500));
        } else if is_busy {
            ctx.request_repaint_after(Duration::from_millis(120));
        } else {
            ctx.request_repaint_after(Duration::from_secs(1));
        }

        if self.applied_baseline.is_none() {
            self.applied_baseline = Some(self.capture_current_profile_settings(&cam_state));
        }

        if is_connected && !sim_stopping && session_id != 0 && session_id != self.handled_connect_session_id {
            self.handled_connect_session_id = session_id;
            self.show_connect_modal = false;
            self.show_perf_tips_modal = true;
        } else if sim_stopping || (!is_connected && !matches!(status, ConnectionStatus::Connecting(_))) {
            self.show_perf_tips_modal = false;
            self.handled_connect_session_id = 0;
            self.auto_profile_applied_session_id = 0;
        }

        if is_connected
            && !sim_stopping
            && session_id != 0
            && session_id != self.auto_profile_applied_session_id
            && capabilities.is_some()
        {
            self.auto_profile_applied_session_id = session_id;
            if let Some(main_id) = self.profile_store.main_profile().map(|p| p.id.clone()) {
                self.load_profile_now(&main_id, capabilities.as_ref(), true);
            } else {
                let latest_cam = self.ctrl.shared.lock().camera_state.clone();
                self.active_profile_id = None;
                self.applied_baseline = Some(self.capture_current_profile_settings(&latest_cam));
            }
        }

        let live_cam_for_profile = self.ctrl.shared.lock().camera_state.clone();
        let profile_diffs = self.current_profile_diffs(&live_cam_for_profile);

        if let Some((_, ts)) = &self.action_notice {
            let ttl = if self.action_notice_is_amber {
                Duration::from_secs(8)
            } else {
                Duration::from_secs(4)
            };
            if ts.elapsed() > ttl {
                self.action_notice = None;
                self.action_notice_is_amber = false;
            }
        }

        let screen_w = ctx.screen_rect().width();

        // 1. Unified Frameless Titlebar (modern integrated app header: Brand + Actions + Window Controls)
        let top_h = 54.0_f32;
        let top_resp = egui::TopBottomPanel::top("piratecam_top_bar")
            .exact_height(top_h)
            .frame(Frame::NONE.fill(TOPBAR_BG).inner_margin(Margin::ZERO))
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    ui.add_space(16.0);

                    // Brand logo + title (also acts as draggable window handle)
                    let brand_resp = ui.horizontal_centered(|ui| {
                        ui.spacing_mut().item_spacing.x = 9.0;
                        if let Some(logo_tex) = &self.brand_logo_texture {
                            ui.image(egui::load::SizedTexture::new(
                                logo_tex.id(),
                                Vec2::splat(28.0),
                            ));
                        }
                        ui.label(
                            RichText::new("PirateCam")
                                .font(FontId::proportional(16.0))
                                .strong()
                                .color(INK_PRIMARY),
                        );
                    });
                    let drag_brand = ui.interact(
                        brand_resp.response.rect,
                        ui.id().with("titlebar_brand_drag"),
                        Sense::click_and_drag(),
                    );
                    if drag_brand.drag_started() {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                    if drag_brand.double_clicked() {
                        ctx.send_viewport_cmd(ViewportCommand::Maximized(!is_maximized));
                    }

                    // Crisp vertical separator between brand & action buttons
                    let (sep_r, _) = ui.allocate_exact_size(Vec2::new(6.0, 22.0), Sense::hover());
                    ui.painter().line_segment(
                        [
                            Pos2::new(sep_r.center().x, sep_r.top()),
                            Pos2::new(sep_r.center().x, sep_r.bottom()),
                        ],
                        Stroke::new(1.0_f32, HAIRLINE),
                    );

                    if icon_pill_button(
                        ui,
                        Some(IconKind::Link),
                        "Connect",
                        if self.show_connect_modal {
                            ACCENT
                        } else {
                            Color32::TRANSPARENT
                        },
                        if self.show_connect_modal { Color32::WHITE } else { INK_PRIMARY },
                        if self.show_connect_modal { ACCENT_BRIGHT } else { HAIRLINE },
                        Vec2::new(116.0, 34.0),
                    )
                    .clicked()
                    {
                        self.show_connect_modal = !self.show_connect_modal;
                    }

                    if is_busy && !sim_stopping {
                        if icon_pill_button(
                            ui,
                            Some(IconKind::StopSquare),
                            "Stop",
                            ACCENT,
                            Color32::WHITE,
                            ACCENT_BRIGHT,
                            Vec2::new(96.0, 34.0),
                        )
                        .clicked()
                        {
                            self.ctrl.stop_session();
                        }
                    } else if icon_pill_button(
                        ui,
                        Some(IconKind::Play),
                        "Test Camera",
                        Color32::TRANSPARENT,
                        INK_PRIMARY,
                        HAIRLINE,
                        Vec2::new(140.0, 34.0),
                    )
                    .clicked()
                    {
                        self.ctrl
                            .connect(ConnectTarget::Simulator, self.connect_options());
                    }

                    // Profile Dropdown Trigger right next to Test Camera / Stop
                    {
                        let active_name = self
                            .active_profile_id
                            .as_deref()
                            .and_then(|id| self.profile_store.get(id))
                            .map(|p| p.name.as_str())
                            .unwrap_or("Profiles");
                        let is_dirty = !profile_diffs.is_empty();
                        let trig_open = self.show_profile_dropdown;
                        let trig_fill = if trig_open {
                            ACCENT_SUBTLE
                        } else if is_dirty {
                            AMBER_SUBTLE
                        } else {
                            CTRL_BG
                        };
                        let trig_border = if trig_open {
                            ACCENT_BRIGHT
                        } else if is_dirty {
                            LED_AMBER
                        } else {
                            HAIRLINE
                        };

                        let font = FontId::proportional(14.0);
                        let label_galley = ui.painter().layout_no_wrap(
                            active_name.to_string(),
                            font.clone(),
                            INK_PRIMARY,
                        );
                        let max_avail_trig = (ui.available_width() - 180.0).max(120.0);
                        let trig_w = (label_galley.size().x + 62.0 + if is_dirty { 13.0 } else { 0.0 })
                            .clamp(124.0, max_avail_trig.min(230.0));
                        let (trig_rect, trig_resp) =
                            ui.allocate_exact_size(Vec2::new(trig_w, 34.0), Sense::click());
                        self.profile_trigger_rect = Some(trig_resp.rect);

                        if ui.is_rect_visible(trig_rect) {
                            let p = ui.painter();
                            let hover_fill = if trig_resp.hovered() && !trig_open {
                                crate::ui_widgets::CTRL_HOVER
                            } else {
                                trig_fill
                            };
                            p.rect_filled(trig_rect, CornerRadius::same(5), hover_fill);
                            p.rect_stroke(
                                trig_rect,
                                CornerRadius::same(5),
                                Stroke::new(1.0_f32, trig_border),
                                StrokeKind::Inside,
                            );

                            let left_icon_x = trig_rect.left() + 17.0;
                            paint_icon(
                                p,
                                Pos2::new(left_icon_x, trig_rect.center().y),
                                14.0,
                                IconKind::Layers,
                                INK_PRIMARY,
                            );

                            let right_reserve = if is_dirty { 34.0 } else { 22.0 };
                            let text_clip = Rect::from_min_max(
                                Pos2::new(trig_rect.left() + 29.0, trig_rect.top()),
                                Pos2::new((trig_rect.right() - right_reserve).max(trig_rect.left() + 40.0), trig_rect.bottom()),
                            );
                            p.with_clip_rect(text_clip).galley(
                                Pos2::new(
                                    text_clip.left(),
                                    trig_rect.center().y - label_galley.size().y * 0.5,
                                ),
                                label_galley,
                                INK_PRIMARY,
                            );

                            if is_dirty {
                                p.circle_filled(
                                    Pos2::new(trig_rect.right() - 26.0, trig_rect.center().y),
                                    3.5,
                                    LED_AMBER,
                                );
                            }

                            paint_icon(
                                p,
                                Pos2::new(trig_rect.right() - 13.0, trig_rect.center().y),
                                12.0,
                                if trig_open {
                                    IconKind::ChevronUp
                                } else {
                                    IconKind::ChevronDown
                                },
                                if trig_open { ACCENT_BRIGHT } else { INK_SECONDARY },
                            );
                        }

                        if trig_resp
                            .on_hover_text(if is_dirty {
                                "Profiles (unsaved changes)"
                            } else {
                                "Camera, Optics & Output Profiles"
                            })
                            .clicked()
                        {
                            self.show_profile_dropdown = !self.show_profile_dropdown;
                        }
                    }

                    if let Some(manifest) = update_state.manifest() {
                        let ver_label = format!(
                            "Update v{}",
                            manifest.version.trim_start_matches(['v', 'V'])
                        );
                        let active = self.show_update_modal;
                        if icon_pill_button(
                            ui,
                            Some(IconKind::Download),
                            &ver_label,
                            if active { ACCENT } else { Color32::TRANSPARENT },
                            if active { Color32::WHITE } else { ACCENT_BRIGHT },
                            ACCENT_BRIGHT,
                            Vec2::new(124.0, 34.0),
                        )
                        .clicked()
                        {
                            self.show_update_modal = !self.show_update_modal;
                        }
                    }

                    // Flush right caption buttons (exact alignment, zero overflow) + draggable spacer
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        if window_caption_button(ui, CaptionButton::Close, is_maximized, top_h)
                            .on_hover_text(if self.close_to_tray {
                                "Hide to System Tray (Right-click tray icon to Quit)"
                            } else {
                                "Quit PirateCam"
                            })
                            .clicked()
                        {
                            if self.close_to_tray && self.tray.is_some() {
                                self.set_hidden_to_tray(true, ctx);
                            } else {
                                self.quitting = true;
                                self.ctrl.disconnect();
                                self.tray.take();
                                ctx.send_viewport_cmd(ViewportCommand::Close);
                            }
                        }
                        if window_caption_button(ui, CaptionButton::Maximize, is_maximized, top_h)
                            .clicked()
                        {
                            ctx.send_viewport_cmd(ViewportCommand::Maximized(!is_maximized));
                        }
                        if window_caption_button(ui, CaptionButton::Minimize, is_maximized, top_h)
                            .clicked()
                        {
                            ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                        }
                        if self.tray.is_some()
                            && window_caption_button(ui, CaptionButton::Tray, is_maximized, top_h)
                                .on_hover_text("Minimize to System Tray")
                                .clicked()
                        {
                            self.set_hidden_to_tray(true, ctx);
                        }

                        let drag_w = ui.available_width().max(0.0);
                        if drag_w > 4.0 {
                            let (_, drag_resp) = ui.allocate_exact_size(
                                Vec2::new(drag_w, top_h),
                                Sense::click_and_drag(),
                            );
                            if drag_resp.drag_started() {
                                ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                            }
                            if drag_resp.double_clicked() {
                                ctx.send_viewport_cmd(ViewportCommand::Maximized(!is_maximized));
                            }
                        }
                    });
                });
            });
        {
            let r = top_resp.response.rect;
            let y = (r.bottom() - 1.0).round();
            ctx.layer_painter(top_resp.response.layer_id)
                .with_clip_rect(r)
                .rect_filled(
                    Rect::from_min_max(Pos2::new(r.left(), y), Pos2::new(r.right(), y + 1.0)),
                    CornerRadius::ZERO,
                    HAIRLINE,
                );
        }

        // 2. Right Column: Always-Open Control Panel (Status + Video & Lens / Focus & Exp / VCam & Audio)
        let settings_w = (screen_w * 0.34).clamp(340.0, 464.0).round();
        let settings_resp = egui::SidePanel::right("piratecam_settings_panel")
            .resizable(false)
            .exact_width(settings_w)
            .frame(
                Frame::NONE
                    .fill(PANEL_BG)
                    .inner_margin(Margin::same(14)),
            )
            .show(ctx, |ui| {
                let content_w = ui.available_width();
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 10.0);

                // Top Segmented Tab Switcher (clean single-word representation matching top-down categories)
                segmented_tabs_3(
                    ui,
                    &mut self.settings_tab,
                    content_w,
                    [
                        (SettingsTab::LensVideo, "Camera"),
                        (SettingsTab::FocusExposure, "Optics"),
                        (SettingsTab::VcamAudio, "Output"),
                    ],
                );

                let scroll_inner_w = content_w.max(260.0);
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        Frame::NONE
                            .inner_margin(Margin {
                                left: 0,
                                right: 0,
                                top: 4,
                                bottom: 12,
                            })
                            .show(ui, |ui| {
                                ui.set_width(scroll_inner_w);
                                ui.set_max_width(scroll_inner_w);
                                ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
                                match self.settings_tab {
                                    SettingsTab::LensVideo => self.ui_settings_lens(
                                        ui,
                                        &status,
                                        capabilities.as_ref(),
                                        &cam_state,
                                        &telemetry,
                                        rx_fps,
                                        out_fps,
                                        rx_bitrate_kbps,
                                        rtt_ms,
                                        &decoder_backend,
                                    ),
                                    SettingsTab::FocusExposure => self.ui_settings_focus_exposure(
                                        ui,
                                        capabilities.as_ref(),
                                        &cam_state,
                                        &telemetry,
                                    ),
                                    SettingsTab::VcamAudio => self.ui_settings_vcam_audio(
                                        ui,
                                        &cam_state,
                                        vcam_active,
                                        vcam_error.as_deref(),
                                    ),
                                }
                            });
                    });
            });
        {
            let r = settings_resp.response.rect;
            let x = r.left().round();
            ctx.layer_painter(settings_resp.response.layer_id)
                .with_clip_rect(r)
                .rect_filled(
                    Rect::from_min_max(Pos2::new(x, r.top()), Pos2::new(x + 1.0, r.bottom())),
                    CornerRadius::ZERO,
                    HAIRLINE,
                );
        }

        // 3. Left Column: Full-Bleed Viewfinder + Compact Centered Bottom Quick-Controls Dock
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(WELL_BG).inner_margin(Margin::ZERO))
            .show(ctx, |ui| {
                let avail = ui.available_rect_before_wrap();
                let dock_h = 52.0_f32;
                let vf_rect = Rect::from_min_max(
                    avail.min,
                    Pos2::new(avail.right(), (avail.bottom() - dock_h).max(avail.top() + 160.0)),
                );
                let dock_rect = Rect::from_min_max(
                    Pos2::new(avail.left(), vf_rect.bottom()),
                    avail.max,
                );

                // --- Viewfinder Area ---
                ui.painter().rect_filled(vf_rect, CornerRadius::ZERO, WELL_BG);
                let inner = vf_rect.shrink(4.0);
                if let Some(tex) = &self.video_texture {
                    let video_rect = centered_video_rect(inner, tex.size_vec2());
                    let uv_rect = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));

                    let response = ui.allocate_rect(video_rect, Sense::click());
                    ui.painter().image(
                        tex.id(),
                        video_rect,
                        uv_rect,
                        Color32::WHITE,
                    );

                    if is_simulator && self.no_signal_fade_t > 0.005 {
                        paint_no_signal_overlay(ui.painter(), vf_rect, "", self.no_signal_fade_t);
                    }

                    if self.show_grid {
                        let grid_stroke = Stroke::new(
                            1.0_f32,
                            Color32::from_rgba_unmultiplied(255, 255, 255, 72),
                        );
                        for frac in [1.0 / 3.0, 2.0 / 3.0] {
                            let x = video_rect.left() + video_rect.width() * frac;
                            let y = video_rect.top() + video_rect.height() * frac;
                            ui.painter().line_segment(
                                [Pos2::new(x, video_rect.top()), Pos2::new(x, video_rect.bottom())],
                                grid_stroke,
                            );
                            ui.painter().line_segment(
                                [Pos2::new(video_rect.left(), y), Pos2::new(video_rect.right(), y)],
                                grid_stroke,
                            );
                        }
                    }

                    if response.clicked() {
                        if let Some(pos) = response.interact_pointer_pos() {
                            let local_x =
                                ((pos.x - video_rect.left()) / video_rect.width()).clamp(0.0, 1.0);
                            let local_y =
                                ((pos.y - video_rect.top()) / video_rect.height()).clamp(0.0, 1.0);
                            let (nx, ny) = display_norm_to_sensor_norm(
                                local_x,
                                local_y,
                                cam_state.rotation_deg,
                                cam_state.mirror_horizontal,
                                cam_state.mirror_vertical,
                            );
                            self.tap_focus_reticle = Some((local_x, local_y, Instant::now()));
                            self.ctrl.send_command(CameraCommand::TapToFocus {
                                norm_x: nx,
                                norm_y: ny,
                            });
                        }
                    }

                    if let Some((nx, ny, ts)) = self.tap_focus_reticle {
                        let age = ts.elapsed().as_secs_f32();
                        if age < 1.6 {
                            let alpha = ((1.0 - (age / 1.6)) * 255.0) as u8;
                            let cx = video_rect.left() + nx * video_rect.width();
                            let cy = video_rect.top() + ny * video_rect.height();
                            let half = 28.0 - (age * 6.0).min(8.0);
                            let r = Rect::from_center_size(Pos2::new(cx, cy), Vec2::splat(half * 2.0));
                            ui.painter().rect_stroke(
                                r,
                                CornerRadius::same(4),
                                Stroke::new(
                                    1.8_f32,
                                    Color32::from_rgba_unmultiplied(239, 68, 68, alpha),
                                ),
                                StrokeKind::Middle,
                            );
                        } else {
                            self.tap_focus_reticle = None;
                        }
                    }
                } else if !self.show_preview {
                    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(inner), |ui| {
                        ui.centered_and_justified(|ui| {
                            if icon_pill_button(
                                ui,
                                Some(IconKind::Eye),
                                "Show Preview",
                                ACCENT,
                                Color32::WHITE,
                                ACCENT_BRIGHT,
                                Vec2::new(172.0, 40.0),
                            )
                            .clicked()
                            {
                                self.set_preview_visible(true);
                            }
                        });
                    });
                } else {
                    let sub = match &status {
                        ConnectionStatus::Connecting(msg) | ConnectionStatus::Error(msg) => msg.as_str(),
                        _ => "",
                    };
                    if let Some(idle_tex) = &self.idle_wave_texture {
                        let wave_rect = centered_video_rect(inner, idle_tex.size_vec2());
                        let wave_uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                        ui.painter().image(
                            idle_tex.id(),
                            wave_rect,
                            wave_uv,
                            Color32::WHITE,
                        );
                        paint_no_signal_overlay(ui.painter(), vf_rect, sub, 1.0);
                    } else {
                        paint_no_signal_backdrop(ui.painter(), vf_rect, sub);
                    }
                }

                // Floating action notice pill inside bottom-right of viewfinder
                if let Some((msg, _)) = self.action_notice.clone() {
                    let is_amber = self.action_notice_is_amber;
                    let can_open_adapt = is_amber && self.last_adaptation.is_some();
                    let galley = ui.painter().layout_no_wrap(
                        msg,
                        FontId::proportional(13.0),
                        INK_PRIMARY,
                    );
                    let icon_pad = if is_amber { 22.0 } else { 0.0 };
                    let pill_w = (galley.size().x + 26.0 + icon_pad).min((vf_rect.width() - 24.0).max(160.0));
                    let pill_h = 30.0_f32;
                    let pill_rect = Rect::from_min_size(
                        Pos2::new(vf_rect.right() - pill_w - 12.0, vf_rect.bottom() - pill_h - 12.0),
                        Vec2::new(pill_w, pill_h),
                    );
                    let resp = ui.interact(
                        pill_rect,
                        ui.id().with("vf_action_notice_pill"),
                        if can_open_adapt { Sense::click() } else { Sense::hover() },
                    );
                    ui.painter().rect_filled(pill_rect, CornerRadius::same(5), PANEL_BG);
                    if is_amber {
                        ui.painter().rect_stroke(
                            pill_rect,
                            CornerRadius::same(5),
                            Stroke::new(1.0_f32, HAIRLINE),
                            StrokeKind::Inside,
                        );
                    }
                    ui.painter().rect_filled(
                        Rect::from_min_max(
                            Pos2::new(pill_rect.left() + 1.0, pill_rect.top() + 5.0),
                            Pos2::new(pill_rect.left() + 3.5, pill_rect.bottom() - 5.0),
                        ),
                        CornerRadius::same(1),
                        if is_amber { LED_AMBER } else { ACCENT_BRIGHT },
                    );
                    if is_amber {
                        paint_icon(
                            ui.painter(),
                            Pos2::new(pill_rect.left() + 17.0, pill_rect.center().y),
                            14.0,
                            IconKind::Warning,
                            LED_AMBER,
                        );
                    }
                    let text_clip = Rect::from_min_max(
                        Pos2::new(pill_rect.left() + 10.0 + icon_pad, pill_rect.top()),
                        Pos2::new(pill_rect.right() - 8.0, pill_rect.bottom()),
                    );
                    ui.painter().with_clip_rect(text_clip).galley(
                        Pos2::new(
                            text_clip.left(),
                            pill_rect.center().y - galley.size().y * 0.5,
                        ),
                        galley,
                        INK_PRIMARY,
                    );
                    if can_open_adapt && resp.on_hover_text("Click to inspect adapted settings").clicked() {
                        self.show_adaptation_modal = true;
                    }
                }

                // --- Compact Centered Bottom Quick-Controls Dock ---
                ui.painter().rect_filled(dock_rect, CornerRadius::ZERO, PANEL_BG);
                let dock_y = dock_rect.top().round();
                ui.painter().rect_filled(
                    Rect::from_min_max(
                        Pos2::new(dock_rect.left(), dock_y),
                        Pos2::new(dock_rect.right(), dock_y + 1.0),
                    ),
                    CornerRadius::ZERO,
                    HAIRLINE,
                );

                let dock_inner = dock_rect.shrink2(Vec2::new(12.0, 9.0));
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(dock_inner), |ui| {
                    let avail_w = dock_inner.width().max(240.0);
                    let btn_h = 34.0_f32;
                    let icon_only = avail_w < 468.0;
                    let (mut zoom_cap_w, mut w_flash, mut w_af, mut w_flip, mut w_rot, mut w_snap, gap, sep_gap) =
                        if avail_w >= 600.0 {
                            (110.0_f32, 100.0_f32, 66.0_f32, 76.0_f32, 98.0_f32, 112.0_f32, 6.0_f32, 10.0_f32)
                        } else if !icon_only {
                            (92.0, 78.0, 50.0, 60.0, 76.0, 90.0, 4.0, 8.0)
                        } else {
                            (84.0, 36.0, 36.0, 36.0, 48.0, 36.0, 4.0, 6.0)
                        };

                    let fixed_spacing = sep_gap * 2.0 + gap * 4.0;
                    let raw_btn_sum = zoom_cap_w + w_flash + w_af + w_flip + w_rot + w_snap;
                    if raw_btn_sum + fixed_spacing > avail_w {
                        let scale = ((avail_w - fixed_spacing).max(160.0)) / raw_btn_sum;
                        zoom_cap_w = (zoom_cap_w * scale).floor().max(64.0);
                        w_flash = (w_flash * scale).floor().max(28.0);
                        w_af = (w_af * scale).floor().max(28.0);
                        w_flip = (w_flip * scale).floor().max(28.0);
                        w_rot = (w_rot * scale).floor().max(34.0);
                        w_snap = (w_snap * scale).floor().max(28.0);
                    }
                    let total_group_w =
                        zoom_cap_w + w_flash + w_af + w_flip + w_rot + w_snap + fixed_spacing;
                    let lead = ((avail_w - total_group_w) * 0.5).max(0.0);

                    ui.horizontal_centered(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        if lead > 0.0 {
                            ui.add_space(lead - gap);
                        }

                        let dock_lens = capabilities.as_ref().and_then(|c| {
                            c.cameras
                                .iter()
                                .find(|l| {
                                    l.camera_id == cam_state.camera_id
                                        && l.physical_id == cam_state.physical_id
                                })
                                .or_else(|| c.cameras.first())
                        });
                        let dock_min_zoom = dock_lens.map(|l| l.min_zoom_ratio).unwrap_or(1.0);
                        let dock_max_zoom = dock_lens.map(|l| l.max_zoom_ratio).unwrap_or(10.0).max(dock_min_zoom);
                        let dock_has_flash = dock_lens.map(|l| l.has_flash).unwrap_or(true);
                        let dock_can_focus = dock_lens.map(|l| l.min_focus_distance_diopters > 0.01).unwrap_or(true);

                        // Group 1: Compact Zoom Capsule ([-] 1.0x [+])
                        ui.add_enabled_ui(is_connected, |ui| {
                            let (cap_rect, _) =
                                ui.allocate_exact_size(Vec2::new(zoom_cap_w, btn_h), Sense::hover());
                            ui.painter().rect_filled(cap_rect, CornerRadius::same(5), WELL_BG);

                            let side_w = (zoom_cap_w * 0.29).round().clamp(22.0, 32.0);
                            let mid_w = (zoom_cap_w - side_w * 2.0).max(20.0);
                            let sub_rect = Rect::from_min_size(cap_rect.min, Vec2::new(side_w, btn_h));
                            let lbl_rect = Rect::from_min_size(
                                Pos2::new(cap_rect.left() + side_w, cap_rect.top()),
                                Vec2::new(mid_w, btn_h),
                            );
                            let add_rect = Rect::from_min_size(
                                Pos2::new(cap_rect.left() + side_w + mid_w, cap_rect.top()),
                                Vec2::new(side_w, btn_h),
                            );

                            let sub_resp =
                                ui.interact(sub_rect, ui.id().with("dock_zoom_out"), Sense::click());
                            let add_resp =
                                ui.interact(add_rect, ui.id().with("dock_zoom_in"), Sense::click());

                            if ui.is_rect_visible(cap_rect) {
                                let p = ui.painter();
                                let glyph_col = if is_connected { INK_PRIMARY } else { INK_MUTED };
                                if is_connected && sub_resp.hovered() {
                                    p.rect_filled(sub_rect.shrink(2.0), CornerRadius::same(4), CTRL_BG);
                                }
                                if is_connected && add_resp.hovered() {
                                    p.rect_filled(add_rect.shrink(2.0), CornerRadius::same(4), CTRL_BG);
                                }
                                crate::ui_widgets::paint_icon(
                                    p,
                                    sub_rect.center(),
                                    13.0,
                                    IconKind::ZoomOut,
                                    glyph_col,
                                );
                                p.text(
                                    lbl_rect.center(),
                                    Align2::CENTER_CENTER,
                                    format!("{:.1}x", cam_state.zoom_ratio.clamp(dock_min_zoom, dock_max_zoom)),
                                    FontId::monospace(if icon_only { 12.5 } else { 13.5 }),
                                    if is_connected { INK_PRIMARY } else { INK_MUTED },
                                );
                                crate::ui_widgets::paint_icon(
                                    p,
                                    add_rect.center(),
                                    13.0,
                                    IconKind::ZoomIn,
                                    glyph_col,
                                );
                            }

                            if sub_resp.on_hover_text("Zoom Out").clicked() {
                                let next_z = (cam_state.zoom_ratio - 0.5).clamp(dock_min_zoom, dock_max_zoom);
                                self.ctrl.send_command(CameraCommand::SetZoom { ratio: next_z });
                            }
                            if add_resp.on_hover_text("Zoom In").clicked() {
                                let next_z = (cam_state.zoom_ratio + 0.5).clamp(dock_min_zoom, dock_max_zoom);
                                self.ctrl.send_command(CameraCommand::SetZoom { ratio: next_z });
                            }
                        });

                        // Vertical hairline divider
                        let sep_pad = (sep_gap - gap - 2.0).max(0.0) * 0.5;
                        if sep_pad > 0.0 {
                            ui.add_space(sep_pad);
                        }
                        let (sep1, _) = ui.allocate_exact_size(Vec2::new(2.0, 22.0), Sense::hover());
                        ui.painter().line_segment(
                            [Pos2::new(sep1.center().x, sep1.top()), Pos2::new(sep1.center().x, sep1.bottom())],
                            Stroke::new(1.0_f32, HAIRLINE),
                        );
                        if sep_pad > 0.0 {
                            ui.add_space(sep_pad);
                        }

                        // Group 2: Quick Actions (Flash, AF, Flip, Rot)
                        ui.add_enabled_ui(is_connected, |ui| {
                            let torch_on = cam_state.torch_enabled && dock_has_flash;
                            let flash_lbl = if icon_only {
                                ""
                            } else if torch_on {
                                "Flash On"
                            } else {
                                "Flash"
                            };
                            ui.add_enabled_ui(dock_has_flash, |ui| {
                                if icon_pill_button(
                                    ui,
                                    Some(IconKind::Flash),
                                    flash_lbl,
                                    if torch_on { LED_AMBER } else { CTRL_BG },
                                    if torch_on { Color32::WHITE } else { INK_PRIMARY },
                                    HAIRLINE,
                                    Vec2::new(w_flash, btn_h),
                                )
                                .on_hover_text(if dock_has_flash { "Flash" } else { "Flash not available on this lens" })
                                .clicked()
                                {
                                    let max_t = dock_lens.map(|l| l.max_torch_strength).unwrap_or(1).max(1);
                                    self.ctrl.send_command(CameraCommand::SetTorch {
                                        enabled: !torch_on,
                                        strength: cam_state.torch_strength.clamp(1, max_t),
                                    });
                                }
                            });

                            ui.add_enabled_ui(dock_can_focus, |ui| {
                                if icon_pill_button(
                                    ui,
                                    Some(IconKind::AutoFocus),
                                    if icon_only { "" } else { "AF" },
                                    CTRL_BG,
                                    INK_PRIMARY,
                                    HAIRLINE,
                                    Vec2::new(w_af, btn_h),
                                )
                                .on_hover_text(if dock_can_focus { "Auto Focus (Center)" } else { "Fixed-focus lens" })
                                .clicked()
                                {
                                    self.ctrl.send_command(CameraCommand::TapToFocus {
                                        norm_x: 0.5,
                                        norm_y: 0.5,
                                    });
                                    self.tap_focus_reticle = Some((0.5, 0.5, Instant::now()));
                                }
                            });

                            let mh = cam_state.mirror_horizontal;
                            if icon_pill_button(
                                ui,
                                Some(IconKind::Flip),
                                if icon_only { "" } else { "Flip" },
                                if mh { ACCENT } else { CTRL_BG },
                                if mh { Color32::WHITE } else { INK_PRIMARY },
                                if mh { ACCENT_BRIGHT } else { HAIRLINE },
                                Vec2::new(w_flip, btn_h),
                            )
                            .on_hover_text("Flip Horizontal")
                            .clicked()
                            {
                                self.ctrl.send_command(CameraCommand::SetTransform {
                                    rotation_deg: cam_state.rotation_deg,
                                    mirror_horizontal: !mh,
                                    mirror_vertical: cam_state.mirror_vertical,
                                });
                            }

                            let rot_lbl = if icon_only {
                                format!("{}°", cam_state.rotation_deg)
                            } else {
                                format!("Rot {}°", cam_state.rotation_deg)
                            };
                            if icon_pill_button(
                                ui,
                                if icon_only { None } else { Some(IconKind::Rotate) },
                                &rot_lbl,
                                CTRL_BG,
                                INK_PRIMARY,
                                HAIRLINE,
                                Vec2::new(w_rot, btn_h),
                            )
                            .on_hover_text("Rotate 90°")
                            .clicked()
                            {
                                self.ctrl.send_command(CameraCommand::SetTransform {
                                    rotation_deg: (cam_state.rotation_deg + 90) % 360,
                                    mirror_horizontal: cam_state.mirror_horizontal,
                                    mirror_vertical: cam_state.mirror_vertical,
                                });
                            }
                        });

                        // Vertical hairline divider
                        if sep_pad > 0.0 {
                            ui.add_space(sep_pad);
                        }
                        let (sep2, _) = ui.allocate_exact_size(Vec2::new(2.0, 22.0), Sense::hover());
                        ui.painter().line_segment(
                            [Pos2::new(sep2.center().x, sep2.top()), Pos2::new(sep2.center().x, sep2.bottom())],
                            Stroke::new(1.0_f32, HAIRLINE),
                        );
                        if sep_pad > 0.0 {
                            ui.add_space(sep_pad);
                        }

                        // Group 3: Snapshot
                        ui.add_enabled_ui(is_connected, |ui| {
                            if icon_pill_button(
                                ui,
                                Some(IconKind::Camera),
                                if icon_only { "" } else { "Snapshot" },
                                CTRL_BG,
                                INK_PRIMARY,
                                HAIRLINE,
                                Vec2::new(w_snap, btn_h),
                            )
                            .on_hover_text("Save Snapshot")
                            .clicked()
                            {
                                match self.ctrl.save_snapshot_jpg() {
                                    Ok(p) => {
                                        let name = p
                                            .file_name()
                                            .and_then(|n| n.to_str())
                                            .unwrap_or("snapshot.jpg");
                                        self.set_notice(format!("Saved {name}"));
                                    }
                                    Err(e) => self.set_notice(e),
                                }
                            }
                        });
                    });
                });
            });

        // Subtle outer hairline border for the frameless window when not maximized
        if !is_maximized {
            let sr = ctx.screen_rect();
            ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("frameless_outer_border"),
            ))
            .rect_stroke(
                sr,
                CornerRadius::ZERO,
                Stroke::new(1.0_f32, HAIRLINE),
                StrokeKind::Inside,
            );
        }

        // 4. Profile Dropdown, Connect Modal Dialog, Profile Modals & Update Notification Modal
        if self.show_profile_dropdown {
            self.render_profile_dropdown(
                ctx,
                &live_cam_for_profile,
                capabilities.as_ref(),
                &profile_diffs,
            );
        }
        if self.show_connect_modal {
            self.render_connect_modal(ctx, &status);
        }
        if self.show_save_profile_modal {
            self.render_save_profile_modal(ctx, &live_cam_for_profile, capabilities.as_ref());
        }
        if self.rename_profile_id.is_some() {
            self.render_rename_profile_modal(ctx);
        }
        if self.unsaved_switch_target_id.is_some() {
            self.render_unsaved_confirm_modal(
                ctx,
                &live_cam_for_profile,
                capabilities.as_ref(),
                &profile_diffs,
            );
        }
        if self.delete_profile_id.is_some() {
            self.render_delete_profile_modal(ctx);
        }
        if self.show_adaptation_modal {
            self.render_adaptation_modal(ctx, &live_cam_for_profile);
        }
        if self.show_perf_tips_modal {
            self.render_perf_tips_modal(ctx);
        }
        if self.show_update_modal {
            self.render_update_modal(ctx, &update_state);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.ctrl.disconnect();
        self.tray.take();
    }
}

impl FreeCamDesktopApp {
    fn render_profile_dropdown(
        &mut self,
        ctx: &egui::Context,
        state: &freecam_protocol::camera::ActiveCameraState,
        caps: Option<&freecam_protocol::camera::DeviceCapabilities>,
        profile_diffs: &[String],
    ) {
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.show_profile_dropdown = false;
            return;
        }

        let screen = ctx.screen_rect();
        let dd_w = 360.0_f32.min((screen.width() - 24.0).max(260.0));
        let anchor = self
            .profile_trigger_rect
            .unwrap_or_else(|| Rect::from_min_size(Pos2::new(400.0, 44.0), Vec2::new(160.0, 34.0)));
        let dd_x = anchor
            .left()
            .clamp(screen.left() + 8.0, (screen.right() - dd_w - 8.0).max(screen.left() + 8.0));
        let dd_y = (anchor.bottom() + 6.0).min(screen.bottom() - 120.0);

        let is_dirty = !profile_diffs.is_empty();
        let active_name = self
            .active_profile_id
            .as_deref()
            .and_then(|id| self.profile_store.get(id))
            .map(|p| p.name.clone());

        let mut close_after = false;
        let mut load_target: Option<String> = None;
        let mut toggle_main_target: Option<String> = None;
        let mut rename_target: Option<(String, String)> = None;
        let mut delete_target: Option<String> = None;
        let mut save_current_clicked = false;
        let mut save_new_clicked = false;

        let area_resp = egui::Area::new(egui::Id::new("piratecam_profile_dropdown"))
            .order(egui::Order::Foreground)
            .fixed_pos(Pos2::new(dd_x, dd_y))
            .show(ctx, |ui| {
                Frame::NONE
                    .fill(PANEL_BG)
                    .stroke(Stroke::new(1.0_f32, HAIRLINE))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(14))
                    .show(ui, |ui| {
                        ui.set_min_width(dd_w - 28.0);
                        ui.set_max_width(dd_w - 28.0);
                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 10.0);

                        // Header row: PROFILES + optional Unsaved badge
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("PROFILES")
                                    .font(FontId::monospace(11.0))
                                    .color(INK_MUTED),
                            );
                            if is_dirty {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    Frame::NONE
                                        .fill(AMBER_SUBTLE)
                                        .stroke(Stroke::new(1.0_f32, LED_AMBER))
                                        .corner_radius(CornerRadius::same(4))
                                        .inner_margin(Margin::symmetric(8, 2))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 5.0;
                                                let (dr, _) = ui.allocate_exact_size(
                                                    Vec2::splat(6.0),
                                                    Sense::hover(),
                                                );
                                                ui.painter().circle_filled(dr.center(), 3.0, LED_AMBER);
                                                ui.label(
                                                    RichText::new("Unsaved")
                                                        .font(FontId::proportional(11.5))
                                                        .color(LED_AMBER),
                                                );
                                            });
                                        });
                                });
                            }
                        });

                        if self.profile_store.profiles.is_empty() {
                            Frame::NONE
                                .fill(WELL_BG)
                                .stroke(Stroke::new(1.0_f32, HAIRLINE))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::symmetric(16, 18))
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.vertical_centered(|ui| {
                                        ui.spacing_mut().item_spacing.y = 6.0;
                                        let (ir, _) =
                                            ui.allocate_exact_size(Vec2::splat(28.0), Sense::hover());
                                        paint_icon(
                                            ui.painter(),
                                            ir.center(),
                                            26.0,
                                            IconKind::Layers,
                                            INK_MUTED,
                                        );
                                        ui.label(
                                            RichText::new("No profiles saved yet")
                                                .font(FontId::proportional(14.5))
                                                .strong()
                                                .color(INK_PRIMARY),
                                        );
                                        ui.label(
                                            RichText::new(
                                                "Save your Camera, Optics, and Output setup for one-click loading.",
                                            )
                                            .font(FontId::proportional(12.5))
                                            .color(INK_MUTED),
                                        );
                                    });
                                });

                            if icon_pill_button(
                                ui,
                                None,
                                "+ Create First Profile",
                                ACCENT,
                                Color32::WHITE,
                                ACCENT_BRIGHT,
                                Vec2::new(ui.available_width(), 34.0),
                            )
                            .clicked()
                            {
                                save_new_clicked = true;
                            }
                        } else {
                            let max_list_h = 240.0_f32;
                            ScrollArea::vertical()
                                .max_height(max_list_h)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.y = 6.0;
                                    for profile in &self.profile_store.profiles {
                                        let is_active =
                                            self.active_profile_id.as_deref() == Some(&profile.id);
                                        let row_fill =
                                            if is_active { ACCENT_SUBTLE } else { WELL_BG };
                                        let row_stroke =
                                            if is_active { ACCENT } else { HAIRLINE };
                                        let inner_w = ui.available_width();
                                        let row_resp = Frame::NONE
                                            .fill(row_fill)
                                            .stroke(Stroke::new(1.0_f32, row_stroke))
                                            .corner_radius(CornerRadius::same(6))
                                            .inner_margin(Margin::symmetric(10, 9))
                                            .show(ui, |ui| {
                                                ui.set_min_width((inner_w - 22.0).max(200.0));
                                                ui.horizontal(|ui| {
                                                    let info_w =
                                                        (ui.available_width() - 82.0).max(120.0);
                                                    let info_resp = ui
                                                        .allocate_ui_with_layout(
                                                            Vec2::new(info_w, 34.0),
                                                            Layout::top_down(Align::LEFT),
                                                            |ui| {
                                                                ui.spacing_mut().item_spacing.y = 2.0;
                                                                ui.horizontal(|ui| {
                                                                    ui.spacing_mut().item_spacing.x = 6.0;
                                                                    ui.add(
                                                                        egui::Label::new(
                                                                            RichText::new(&profile.name)
                                                                                .font(FontId::proportional(13.5))
                                                                                .strong()
                                                                                .color(INK_PRIMARY),
                                                                        )
                                                                        .truncate(),
                                                                    );
                                                                    if profile.is_main {
                                                                        Frame::NONE
                                                                            .fill(ACCENT_SUBTLE)
                                                                            .stroke(Stroke::new(1.0_f32, ACCENT))
                                                                            .corner_radius(CornerRadius::same(4))
                                                                            .inner_margin(Margin::symmetric(6, 1))
                                                                            .show(ui, |ui| {
                                                                                ui.label(
                                                                                    RichText::new("★ MAIN")
                                                                                        .font(FontId::monospace(10.0))
                                                                                        .color(ACCENT_BRIGHT),
                                                                                );
                                                                            });
                                                                    }
                                                                });
                                                                ui.add(
                                                                    egui::Label::new(
                                                                        RichText::new(profile.compact_summary())
                                                                            .font(FontId::monospace(11.0))
                                                                            .color(if is_active {
                                                                                INK_SECONDARY
                                                                            } else {
                                                                                INK_MUTED
                                                                            }),
                                                                    )
                                                                    .truncate(),
                                                                );
                                                            },
                                                        )
                                                        .response
                                                        .interact(Sense::click());

                                                    if info_resp
                                                        .on_hover_text(format!("Load profile \"{}\"", profile.name))
                                                        .clicked()
                                                    {
                                                        load_target = Some(profile.id.clone());
                                                    }

                                                    ui.with_layout(
                                                        Layout::right_to_left(Align::Center),
                                                        |ui| {
                                                            ui.spacing_mut().item_spacing.x = 4.0;
                                                            let mut icon_btn =
                                                                |id_tag: &str,
                                                                 kind: IconKind,
                                                                 col: Color32,
                                                                 tip: &str|
                                                                 -> bool {
                                                                    let (r, resp) = ui.allocate_exact_size(
                                                                        Vec2::splat(22.0),
                                                                        Sense::click(),
                                                                    );
                                                                    let _ = id_tag;
                                                                    if resp.hovered() {
                                                                        ui.painter().rect_filled(
                                                                            r,
                                                                            CornerRadius::same(4),
                                                                            crate::ui_widgets::CTRL_HOVER,
                                                                        );
                                                                    }
                                                                    paint_icon(
                                                                        ui.painter(),
                                                                        r.center(),
                                                                        13.0,
                                                                        kind,
                                                                        col,
                                                                    );
                                                                    resp.on_hover_text(tip).clicked()
                                                                };

                                                            if icon_btn(
                                                                "del",
                                                                IconKind::Trash,
                                                                INK_MUTED,
                                                                "Delete Profile",
                                                            ) {
                                                                delete_target = Some(profile.id.clone());
                                                            }
                                                            if icon_btn(
                                                                "ren",
                                                                IconKind::Pencil,
                                                                INK_SECONDARY,
                                                                "Rename Profile",
                                                            ) {
                                                                rename_target = Some((
                                                                    profile.id.clone(),
                                                                    profile.name.clone(),
                                                                ));
                                                            }
                                                            if icon_btn(
                                                                "main",
                                                                if profile.is_main {
                                                                    IconKind::StarFilled
                                                                } else {
                                                                    IconKind::StarOutline
                                                                },
                                                                if profile.is_main {
                                                                    LED_AMBER
                                                                } else {
                                                                    INK_MUTED
                                                                },
                                                                if profile.is_main {
                                                                    "Main (Default) profile — click to unset"
                                                                } else {
                                                                    "Set as Main (Default) profile"
                                                                },
                                                            ) {
                                                                toggle_main_target =
                                                                    Some(profile.id.clone());
                                                            }
                                                        },
                                                    );
                                                });
                                            })
                                            .response;
                                        let _ = row_resp;
                                    }
                                });

                            soft_divider(ui);

                            if let Some(ref aname) = active_name {
                                if is_dirty {
                                    let save_lbl = format!("Save Changes to \"{aname}\"");
                                    if icon_pill_button(
                                        ui,
                                        None,
                                        &save_lbl,
                                        ACCENT,
                                        Color32::WHITE,
                                        ACCENT_BRIGHT,
                                        Vec2::new(ui.available_width(), 34.0),
                                    )
                                    .clicked()
                                    {
                                        save_current_clicked = true;
                                    }
                                }
                            }

                            if icon_pill_button(
                                ui,
                                None,
                                "+ Save as New Profile...",
                                CTRL_BG,
                                INK_PRIMARY,
                                HAIRLINE,
                                Vec2::new(ui.available_width(), 34.0),
                            )
                            .clicked()
                            {
                                save_new_clicked = true;
                            }

                            ui.label(
                                RichText::new("Stores Camera, Optics & Output settings")
                                    .font(FontId::proportional(11.5))
                                    .color(INK_MUTED),
                            );
                        }
                    });
            })
            .response;

        if let Some(tid) = load_target {
            self.request_load_profile(&tid, state, caps);
            return;
        }
        if let Some(mid) = toggle_main_target {
            if let Some(is_main_now) = self.profile_store.toggle_main_profile(&mid) {
                let pname = self
                    .profile_store
                    .get(&mid)
                    .map(|p| p.name.clone())
                    .unwrap_or_default();
                self.persist_profile_store();
                if is_main_now {
                    self.set_notice(format!("\"{pname}\" set as Main profile"));
                } else {
                    self.set_notice(format!("Unset \"{pname}\" as Main profile"));
                }
            }
        }
        if let Some((rid, rname)) = rename_target {
            self.show_profile_dropdown = false;
            self.rename_profile_id = Some(rid);
            self.rename_profile_draft = rname;
            self.rename_profile_error = None;
            return;
        }
        if let Some(did) = delete_target {
            self.show_profile_dropdown = false;
            self.delete_profile_id = Some(did);
            return;
        }
        if save_current_clicked {
            self.save_active_profile_changes(state);
            self.show_profile_dropdown = false;
            return;
        }
        if save_new_clicked {
            let suggested = format!("Profile {}", self.profile_store.profiles.len() + 1);
            let default_main = self.profile_store.main_profile().is_none();
            self.open_save_new_profile_modal(&suggested, default_main);
            return;
        }

        if ctx.input(|i| i.pointer.any_pressed()) {
            if let Some(pos) = ctx.input(|i| i.pointer.interact_pos()) {
                let inside_dd = area_resp.rect.contains(pos);
                let inside_trig = anchor.contains(pos);
                if !inside_dd && !inside_trig {
                    close_after = true;
                }
            }
        }
        if close_after {
            self.show_profile_dropdown = false;
        }
    }

    fn render_save_profile_modal(
        &mut self,
        ctx: &egui::Context,
        state: &freecam_protocol::camera::ActiveCameraState,
        caps: Option<&freecam_protocol::camera::DeviceCapabilities>,
    ) {
        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("piratecam_save_profile_scrim"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(
                    rect,
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(5, 5, 7, 165),
                );
            });

        let modal_w = (screen.width() - 32.0).clamp(360.0, 446.0);
        let snap = self.capture_current_profile_settings(state);
        let mut open = true;
        let mut do_save = false;
        let mut do_cancel = false;

        egui::Window::new("Save New Profile")
            .open(&mut open)
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(modal_w, 0.0))
            .frame(
                Frame::window(&ctx.style())
                    .fill(PANEL_BG)
                    .stroke(Stroke::new(1.0_f32, HAIRLINE))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(14, 12)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 10.0);
                let w = ui.available_width();

                ui.label(
                    RichText::new("Profile Name")
                        .font(FontId::proportional(13.5))
                        .color(INK_SECONDARY),
                );
                let edit_resp = compact_text_input(ui, &mut self.save_profile_name_draft, w, false);
                if edit_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    do_save = true;
                }

                if let Some(ref err) = self.save_profile_error {
                    ui.label(
                        RichText::new(err)
                            .font(FontId::proportional(12.5))
                            .color(LED_RED),
                    );
                }

                ui.horizontal(|ui| {
                    let (cb_r, cb_resp) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::click());
                    ui.painter().rect_filled(
                        cb_r,
                        CornerRadius::same(4),
                        if self.save_profile_set_main { ACCENT } else { WELL_BG },
                    );
                    ui.painter().rect_stroke(
                        cb_r,
                        CornerRadius::same(4),
                        Stroke::new(
                            1.0_f32,
                            if self.save_profile_set_main { ACCENT_BRIGHT } else { HAIRLINE },
                        ),
                        StrokeKind::Inside,
                    );
                    if self.save_profile_set_main {
                        paint_icon(ui.painter(), cb_r.center(), 12.0, IconKind::Check, Color32::WHITE);
                    }
                    let lbl_resp = ui.add(
                        egui::Label::new(
                            RichText::new("Set as Main (Default) profile")
                                .font(FontId::proportional(13.5))
                                .color(INK_PRIMARY),
                        )
                        .sense(Sense::click()),
                    );
                    if cb_resp.clicked() || lbl_resp.clicked() {
                        self.save_profile_set_main = !self.save_profile_set_main;
                    }
                });
                ui.label(
                    RichText::new(
                        "Auto-loads on connect; adapts automatically if a phone doesn't support a setting.",
                    )
                    .font(FontId::proportional(12.0))
                    .color(INK_MUTED),
                );

                Frame::NONE
                    .fill(WELL_BG)
                    .stroke(Stroke::new(1.0_f32, HAIRLINE))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 6.0;
                        ui.label(
                            RichText::new("INCLUDED SETTINGS SNAPSHOT")
                                .font(FontId::monospace(10.5))
                                .color(INK_MUTED),
                        );
                        for (dot_col, cat, val) in [
                            (ACCENT_BRIGHT, "Camera", snap.camera_summary()),
                            (LED_AMBER, "Optics", snap.optics_summary()),
                            (LED_GREEN, "Output", snap.output_summary()),
                        ] {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 7.0;
                                let (dr, _) =
                                    ui.allocate_exact_size(Vec2::splat(7.0), Sense::hover());
                                ui.painter().circle_filled(dr.center(), 3.5, dot_col);
                                ui.label(
                                    RichText::new(cat)
                                        .font(FontId::proportional(12.5))
                                        .strong()
                                        .color(INK_PRIMARY),
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(val)
                                            .font(FontId::monospace(11.0))
                                            .color(INK_SECONDARY),
                                    )
                                    .truncate(),
                                );
                            });
                        }
                    });

                ui.horizontal(|ui| {
                    let cancel_w = 96.0_f32;
                    let save_w = (ui.available_width() - cancel_w - 8.0).max(160.0);
                    if icon_pill_button(
                        ui,
                        None,
                        "Save Profile",
                        ACCENT,
                        Color32::WHITE,
                        ACCENT_BRIGHT,
                        Vec2::new(save_w, 36.0),
                    )
                    .clicked()
                    {
                        do_save = true;
                    }
                    if icon_pill_button(
                        ui,
                        None,
                        "Cancel",
                        CTRL_BG,
                        INK_PRIMARY,
                        HAIRLINE,
                        Vec2::new(cancel_w, 36.0),
                    )
                    .clicked()
                    {
                        do_cancel = true;
                    }
                });
            });

        if !open || do_cancel || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.show_save_profile_modal = false;
            self.pending_load_after_save = None;
            self.save_profile_error = None;
            return;
        }
        if do_save {
            match self.profile_store.add_profile(
                &self.save_profile_name_draft,
                snap.clone(),
                self.save_profile_set_main,
            ) {
                Ok(new_id) => {
                    let saved_name = self
                        .profile_store
                        .get(&new_id)
                        .map(|p| p.name.clone())
                        .unwrap_or_default();
                    self.active_profile_id = Some(new_id);
                    self.applied_baseline = Some(snap);
                    self.persist_profile_store();
                    self.show_save_profile_modal = false;
                    self.save_profile_error = None;
                    if let Some(next_id) = self.pending_load_after_save.take() {
                        self.load_profile_now(&next_id, caps, false);
                    } else {
                        self.set_notice(format!("Saved profile \"{saved_name}\""));
                    }
                }
                Err(e) => {
                    self.save_profile_error = Some(e);
                }
            }
        }
    }

    fn render_rename_profile_modal(&mut self, ctx: &egui::Context) {
        let Some(ref target_id) = self.rename_profile_id.clone() else {
            return;
        };
        let Some(current_name) = self.profile_store.get(target_id).map(|p| p.name.clone()) else {
            self.rename_profile_id = None;
            return;
        };

        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("piratecam_rename_profile_scrim"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(
                    rect,
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(5, 5, 7, 165),
                );
            });

        let modal_w = (screen.width() - 32.0).clamp(340.0, 420.0);
        let mut open = true;
        let mut do_save = false;
        let mut do_cancel = false;

        egui::Window::new("Rename Profile")
            .open(&mut open)
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(modal_w, 0.0))
            .frame(
                Frame::window(&ctx.style())
                    .fill(PANEL_BG)
                    .stroke(Stroke::new(1.0_f32, HAIRLINE))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(14, 12)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 10.0);
                let w = ui.available_width();

                Frame::NONE
                    .fill(WELL_BG)
                    .stroke(Stroke::new(1.0_f32, HAIRLINE))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(11))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Current name:")
                                    .font(FontId::proportional(13.0))
                                    .color(INK_MUTED),
                            );
                            ui.label(
                                RichText::new(&current_name)
                                    .font(FontId::monospace(12.5))
                                    .color(INK_PRIMARY),
                            );
                        });
                    });

                ui.label(
                    RichText::new("New Profile Name")
                        .font(FontId::proportional(13.5))
                        .color(INK_SECONDARY),
                );
                let edit_resp = compact_text_input(ui, &mut self.rename_profile_draft, w, false);
                if edit_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    do_save = true;
                }
                if let Some(ref err) = self.rename_profile_error {
                    ui.label(
                        RichText::new(err)
                            .font(FontId::proportional(12.5))
                            .color(LED_RED),
                    );
                } else {
                    ui.label(
                        RichText::new("Profile names must be unique (max 40 characters).")
                            .font(FontId::proportional(12.0))
                            .color(INK_MUTED),
                    );
                }

                ui.horizontal(|ui| {
                    let cancel_w = 96.0_f32;
                    let save_w = (ui.available_width() - cancel_w - 8.0).max(160.0);
                    if icon_pill_button(
                        ui,
                        None,
                        "Save Name",
                        ACCENT,
                        Color32::WHITE,
                        ACCENT_BRIGHT,
                        Vec2::new(save_w, 36.0),
                    )
                    .clicked()
                    {
                        do_save = true;
                    }
                    if icon_pill_button(
                        ui,
                        None,
                        "Cancel",
                        CTRL_BG,
                        INK_PRIMARY,
                        HAIRLINE,
                        Vec2::new(cancel_w, 36.0),
                    )
                    .clicked()
                    {
                        do_cancel = true;
                    }
                });
            });

        if !open || do_cancel || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.rename_profile_id = None;
            self.rename_profile_error = None;
            return;
        }
        if do_save {
            let valid = validate_profile_name(
                &self.rename_profile_draft,
                &self.profile_store.profiles,
                Some(target_id),
            );
            match valid {
                Ok(_) => {
                    if let Ok(clean) = self
                        .profile_store
                        .rename_profile(target_id, &self.rename_profile_draft)
                    {
                        self.persist_profile_store();
                        self.rename_profile_id = None;
                        self.rename_profile_error = None;
                        self.set_notice(format!("Renamed profile to \"{clean}\""));
                    }
                }
                Err(e) => {
                    self.rename_profile_error = Some(e);
                }
            }
        }
    }

    fn render_unsaved_confirm_modal(
        &mut self,
        ctx: &egui::Context,
        state: &freecam_protocol::camera::ActiveCameraState,
        caps: Option<&freecam_protocol::camera::DeviceCapabilities>,
        profile_diffs: &[String],
    ) {
        let Some(ref target_id) = self.unsaved_switch_target_id.clone() else {
            return;
        };
        let target_name = self
            .profile_store
            .get(target_id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "Selected Profile".into());
        let active_name = self
            .active_profile_id
            .as_deref()
            .and_then(|id| self.profile_store.get(id))
            .map(|p| p.name.clone());

        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("piratecam_unsaved_profile_scrim"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(
                    rect,
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(5, 5, 7, 165),
                );
            });

        let modal_w = (screen.width() - 32.0).clamp(360.0, 464.0);
        let mut open = true;
        let mut action: Option<u8> = None; // 1 = Save & Switch, 2 = Discard, 3 = Cancel

        egui::Window::new("Unsaved Profile Changes")
            .open(&mut open)
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(modal_w, 0.0))
            .frame(
                Frame::window(&ctx.style())
                    .fill(PANEL_BG)
                    .stroke(Stroke::new(1.0_f32, HAIRLINE))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(14, 12)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 10.0);

                Frame::NONE
                    .fill(WELL_BG)
                    .stroke(Stroke::new(1.0_f32, HAIRLINE))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 6.0;
                        let headline = match &active_name {
                            Some(n) => format!("You have unsaved changes in \"{n}\"."),
                            None => "Your current camera settings are not saved to a profile.".into(),
                        };
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 7.0;
                            let (wr, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                            paint_icon(ui.painter(), wr.center(), 15.0, IconKind::Warning, LED_AMBER);
                            ui.label(
                                RichText::new(headline)
                                    .font(FontId::proportional(14.0))
                                    .strong()
                                    .color(INK_PRIMARY),
                            );
                        });
                        ui.label(
                            RichText::new(format!(
                                "Loading \"{target_name}\" will discard these edits unless you save first:"
                            ))
                            .font(FontId::proportional(12.5))
                            .color(INK_SECONDARY),
                        );

                        for item in profile_diffs.iter().take(6) {
                            ui.label(
                                RichText::new(format!("• {item}"))
                                    .font(FontId::monospace(11.5))
                                    .color(LED_AMBER),
                            );
                        }
                        if profile_diffs.len() > 6 {
                            ui.label(
                                RichText::new(format!(
                                    "...and {} more change(s)",
                                    profile_diffs.len() - 6
                                ))
                                .font(FontId::monospace(11.0))
                                .color(INK_MUTED),
                            );
                        }
                    });

                ui.horizontal(|ui| {
                    let cancel_w = 84.0_f32;
                    let discard_w = 104.0_f32;
                    let save_w = (ui.available_width() - cancel_w - discard_w - 16.0).max(140.0);
                    if icon_pill_button(
                        ui,
                        None,
                        "Save & Switch",
                        ACCENT,
                        Color32::WHITE,
                        ACCENT_BRIGHT,
                        Vec2::new(save_w, 36.0),
                    )
                    .clicked()
                    {
                        action = Some(1);
                    }
                    if icon_pill_button(
                        ui,
                        None,
                        "Discard",
                        ACCENT_SUBTLE,
                        ACCENT_BRIGHT,
                        ACCENT,
                        Vec2::new(discard_w, 36.0),
                    )
                    .clicked()
                    {
                        action = Some(2);
                    }
                    if icon_pill_button(
                        ui,
                        None,
                        "Cancel",
                        CTRL_BG,
                        INK_PRIMARY,
                        HAIRLINE,
                        Vec2::new(cancel_w, 36.0),
                    )
                    .clicked()
                    {
                        action = Some(3);
                    }
                });
            });

        if !open || action == Some(3) || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.unsaved_switch_target_id = None;
            return;
        }
        match action {
            Some(1) => {
                self.unsaved_switch_target_id = None;
                if self.save_active_profile_changes(state) {
                    self.load_profile_now(target_id, caps, false);
                } else {
                    self.pending_load_after_save = Some(target_id.clone());
                    let suggested = format!("Profile {}", self.profile_store.profiles.len() + 1);
                    let default_main = self.profile_store.main_profile().is_none();
                    self.open_save_new_profile_modal(&suggested, default_main);
                }
            }
            Some(2) => {
                self.unsaved_switch_target_id = None;
                self.load_profile_now(target_id, caps, false);
            }
            _ => {}
        }
    }

    fn render_delete_profile_modal(&mut self, ctx: &egui::Context) {
        let Some(ref target_id) = self.delete_profile_id.clone() else {
            return;
        };
        let Some(pname) = self.profile_store.get(target_id).map(|p| p.name.clone()) else {
            self.delete_profile_id = None;
            return;
        };

        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("piratecam_delete_profile_scrim"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(
                    rect,
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(5, 5, 7, 165),
                );
            });

        let modal_w = (screen.width() - 32.0).clamp(320.0, 400.0);
        let mut open = true;
        let mut do_delete = false;
        let mut do_cancel = false;

        egui::Window::new("Delete Profile")
            .open(&mut open)
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(modal_w, 0.0))
            .frame(
                Frame::window(&ctx.style())
                    .fill(PANEL_BG)
                    .stroke(Stroke::new(1.0_f32, HAIRLINE))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(14, 12)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 10.0);
                Frame::NONE
                    .fill(WELL_BG)
                    .stroke(Stroke::new(1.0_f32, HAIRLINE))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 6.0;
                        ui.label(
                            RichText::new(format!("Remove profile \"{pname}\"?"))
                                .font(FontId::proportional(14.0))
                                .strong()
                                .color(INK_PRIMARY),
                        );
                        ui.label(
                            RichText::new(
                                "This permanently deletes the saved Camera, Optics, and Output preset.",
                            )
                            .font(FontId::proportional(12.5))
                            .color(INK_MUTED),
                        );
                    });

                ui.horizontal(|ui| {
                    let cancel_w = 96.0_f32;
                    let del_w = (ui.available_width() - cancel_w - 8.0).max(160.0);
                    if icon_pill_button(
                        ui,
                        None,
                        "Delete Profile",
                        ACCENT,
                        Color32::WHITE,
                        ACCENT_BRIGHT,
                        Vec2::new(del_w, 36.0),
                    )
                    .clicked()
                    {
                        do_delete = true;
                    }
                    if icon_pill_button(
                        ui,
                        None,
                        "Cancel",
                        CTRL_BG,
                        INK_PRIMARY,
                        HAIRLINE,
                        Vec2::new(cancel_w, 36.0),
                    )
                    .clicked()
                    {
                        do_cancel = true;
                    }
                });
            });

        if !open || do_cancel || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.delete_profile_id = None;
            return;
        }
        if do_delete {
            if self.profile_store.delete_profile(target_id) {
                if self.active_profile_id.as_deref() == Some(target_id) {
                    self.active_profile_id = None;
                    self.applied_baseline = None;
                }
                self.persist_profile_store();
                self.set_notice(format!("Deleted profile \"{pname}\""));
            }
            self.delete_profile_id = None;
        }
    }

    fn render_adaptation_modal(
        &mut self,
        ctx: &egui::Context,
        state: &freecam_protocol::camera::ActiveCameraState,
    ) {
        let Some(plan) = self.last_adaptation.clone() else {
            self.show_adaptation_modal = false;
            return;
        };
        let _ = state;

        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("piratecam_adapt_profile_scrim"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(
                    rect,
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(5, 5, 7, 165),
                );
            });

        let modal_w = (screen.width() - 32.0).clamp(380.0, 520.0);
        let mut open = true;
        let mut save_adapted = false;
        let mut dismiss = false;

        egui::Window::new("Profile Adjusted to Phone Hardware")
            .open(&mut open)
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(modal_w, 0.0))
            .frame(
                Frame::window(&ctx.style())
                    .fill(PANEL_BG)
                    .stroke(Stroke::new(1.0_f32, HAIRLINE))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(16, 12)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 10.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "\"{}\" on {}",
                            plan.profile_name, plan.device_name
                        ))
                        .font(FontId::proportional(13.5))
                        .strong()
                        .color(INK_PRIMARY),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        Frame::NONE
                            .fill(GREEN_SUBTLE)
                            .stroke(Stroke::new(1.0_f32, LED_GREEN))
                            .corner_radius(CornerRadius::same(4))
                            .inner_margin(Margin::symmetric(8, 2))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new("Non-destructive")
                                        .font(FontId::monospace(10.5))
                                        .color(LED_GREEN),
                                );
                            });
                    });
                });

                ui.label(
                    RichText::new(
                        "Your saved profile stays intact — only unsupported settings were adjusted for this device:",
                    )
                    .font(FontId::proportional(12.5))
                    .color(INK_SECONDARY),
                );

                Frame::NONE
                    .fill(WELL_BG)
                    .stroke(Stroke::new(1.0_f32, HAIRLINE))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 8.0;
                        for adj in &plan.adjustments {
                            ui.horizontal(|ui| {
                                ui.allocate_ui_with_layout(
                                    Vec2::new(92.0, 18.0),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(&adj.field)
                                                .font(FontId::proportional(12.5))
                                                .color(INK_MUTED),
                                        );
                                    },
                                );
                                ui.label(
                                    RichText::new(&adj.transition)
                                        .font(FontId::monospace(11.5))
                                        .color(if adj.adapted { LED_AMBER } else { INK_PRIMARY }),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(&adj.reason)
                                            .font(FontId::proportional(11.5))
                                            .color(if adj.adapted { INK_MUTED } else { LED_GREEN }),
                                    );
                                });
                            });
                        }
                    });

                ui.horizontal(|ui| {
                    let dismiss_w = 90.0_f32;
                    let save_w = (ui.available_width() - dismiss_w - 8.0).max(180.0);
                    if icon_pill_button(
                        ui,
                        None,
                        "Save Adapted as New Profile...",
                        CTRL_BG,
                        INK_PRIMARY,
                        HAIRLINE,
                        Vec2::new(save_w, 34.0),
                    )
                    .clicked()
                    {
                        save_adapted = true;
                    }
                    if icon_pill_button(
                        ui,
                        None,
                        "Dismiss",
                        Color32::TRANSPARENT,
                        INK_PRIMARY,
                        HAIRLINE,
                        Vec2::new(dismiss_w, 34.0),
                    )
                    .clicked()
                    {
                        dismiss = true;
                    }
                });
            });

        if !open || dismiss || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.show_adaptation_modal = false;
            return;
        }
        if save_adapted {
            self.show_adaptation_modal = false;
            let suggested = format!("{} ({})", plan.profile_name, plan.device_name);
            let trimmed: String = suggested.chars().take(40).collect();
            self.open_save_new_profile_modal(&trimmed, false);
        }
    }

    fn render_update_modal(&mut self, ctx: &egui::Context, update_state: &UpdateState) {
        let Some(manifest) = update_state.manifest() else {
            return;
        };

        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("piratecam_update_scrim"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(
                    rect,
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(5, 5, 7, 165),
                );
            });

        let modal_w = (screen.width() - 32.0).clamp(360.0, 446.0);
        let is_busy = update_state.is_busy();
        let is_installed = self.updater.is_installed_mode();

        egui::Window::new("Update Available")
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(modal_w, 0.0))
            .frame(
                Frame::window(&ctx.style())
                    .fill(PANEL_BG)
                    .stroke(Stroke::new(1.0_f32, HAIRLINE))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(14, 10)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 9.0);

                Frame::NONE
                    .fill(WELL_BG)
                    .corner_radius(CornerRadius::same(5))
                    .inner_margin(Margin::same(11))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 6.0;

                        let latest_clean = manifest.version.trim_start_matches(['v', 'V']);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("v{CURRENT_VERSION}  \u{2192}  v{latest_clean}"))
                                    .font(FontId::proportional(15.0))
                                    .strong()
                                    .color(INK_PRIMARY),
                            );
                            if let Some(date) = &manifest.release_date {
                                if !date.trim().is_empty() {
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(
                                            RichText::new(date)
                                                .font(FontId::proportional(12.5))
                                                .color(INK_MUTED),
                                        );
                                    });
                                }
                            }
                        });

                        let notes = manifest
                            .notes
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("A new version of PirateCam is available.");
                        ui.label(
                            RichText::new(notes)
                                .font(FontId::proportional(13.5))
                                .color(INK_SECONDARY),
                        );
                    });

                match update_state {
                    UpdateState::Downloading { downloaded, total, .. } => {
                        let frac = total
                            .filter(|&t| t > 0)
                            .map(|t| (*downloaded as f32 / t as f32).clamp(0.0, 1.0));
                        let (bar_rect, _) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), 8.0),
                            Sense::hover(),
                        );
                        ui.painter().rect_filled(bar_rect, CornerRadius::same(4), WELL_BG);
                        if let Some(f) = frac {
                            let fill_w = (bar_rect.width() * f).max(6.0);
                            let fill_rect = Rect::from_min_size(
                                bar_rect.min,
                                Vec2::new(fill_w, bar_rect.height()),
                            );
                            ui.painter().rect_filled(fill_rect, CornerRadius::same(4), ACCENT);
                        }
                        let dl_mb = *downloaded as f64 / (1024.0 * 1024.0);
                        let progress_text = if let Some(t) = total.filter(|&t| t > 0) {
                            let tot_mb = t as f64 / (1024.0 * 1024.0);
                            let pct = ((*downloaded as f64 / t as f64) * 100.0).round() as u32;
                            format!("Downloading installer: {dl_mb:.1} / {tot_mb:.1} MB ({pct}%)")
                        } else {
                            format!("Downloading installer: {dl_mb:.1} MB...")
                        };
                        ui.label(
                            RichText::new(progress_text)
                                .font(FontId::proportional(13.0))
                                .color(INK_SECONDARY),
                        );
                    }
                    UpdateState::Verifying(_) => {
                        ui.label(
                            RichText::new("Verifying SHA-256 checksum...")
                                .font(FontId::proportional(13.0))
                                .color(INK_SECONDARY),
                        );
                    }
                    UpdateState::Failed { error, .. } => {
                        ui.label(
                            RichText::new(error)
                                .font(FontId::proportional(13.0))
                                .color(LED_RED),
                        );
                    }
                    _ => {
                        let hint = if is_installed {
                            "Downloads and runs the verified PirateCam Setup wizard."
                        } else {
                            "Opens the latest Portable ZIP download in your browser."
                        };
                        ui.label(
                            RichText::new(hint)
                                .font(FontId::proportional(12.5))
                                .color(INK_MUTED),
                        );
                    }
                }

                ui.horizontal(|ui| {
                    let later_w = 96.0_f32;
                    let action_w = (ui.available_width() - later_w - 8.0).max(180.0);
                    let cta_label = match update_state {
                        UpdateState::Downloading { .. } => "Downloading...",
                        UpdateState::Verifying(_) => "Verifying...",
                        UpdateState::Failed { .. } => "Retry Update",
                        _ if is_installed => "Download & Update",
                        _ => "Download Portable",
                    };

                    ui.add_enabled_ui(!is_busy, |ui| {
                        if icon_pill_button(
                            ui,
                            Some(IconKind::Download),
                            cta_label,
                            ACCENT,
                            Color32::WHITE,
                            ACCENT_BRIGHT,
                            Vec2::new(action_w, 36.0),
                        )
                        .clicked()
                        {
                            self.updater.trigger_update(manifest.clone());
                            if !is_installed {
                                self.set_notice("Opened Portable download in browser".to_string());
                                self.show_update_modal = false;
                            }
                        }
                        if icon_pill_button(
                            ui,
                            None,
                            "Later",
                            CTRL_BG,
                            INK_PRIMARY,
                            HAIRLINE,
                            Vec2::new(later_w, 36.0),
                        )
                        .clicked()
                        {
                            self.show_update_modal = false;
                        }
                    });
                });
            });
    }

    fn render_perf_tips_modal(&mut self, ctx: &egui::Context) {
        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("piratecam_perf_tips_scrim"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(
                    rect,
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(5, 5, 7, 165),
                );
            });

        let modal_w = (screen.width() - 32.0).clamp(360.0, 446.0);
        egui::Window::new("Performance Tip")
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(modal_w, 0.0))
            .frame(
                Frame::window(&ctx.style())
                    .fill(PANEL_BG)
                    .stroke(Stroke::new(1.0_f32, HAIRLINE))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(14, 10)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 9.0);
                Frame::NONE
                    .fill(WELL_BG)
                    .corner_radius(CornerRadius::same(5))
                    .inner_margin(Margin::same(11))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 6.0;
                        ui.label(
                            RichText::new("Your device is connected and the virtual camera is ready.")
                                .font(FontId::proportional(14.5))
                                .strong()
                                .color(INK_PRIMARY),
                        );
                        ui.label(
                            RichText::new("For the lowest CPU, GPU, and RAM usage:")
                                .font(FontId::proportional(14.0))
                                .color(INK_SECONDARY),
                        );
                        ui.label(
                            RichText::new("• Click Hide Preview to pause live viewfinder rendering.")
                                .font(FontId::proportional(14.0))
                                .color(INK_PRIMARY),
                        );
                        ui.label(
                            RichText::new("• Hide PirateCam to the System Tray while streaming in the background.")
                                .font(FontId::proportional(14.0))
                                .color(INK_PRIMARY),
                        );
                    });

                ui.horizontal(|ui| {
                    let close_w = 96.0_f32;
                    let action_w = (ui.available_width() - close_w - 8.0).max(180.0);
                    if icon_pill_button(
                        ui,
                        None,
                        if self.tray.is_some() {
                            "Hide Preview & Move to Tray"
                        } else {
                            "Hide Preview & Minimize"
                        },
                        ACCENT,
                        Color32::WHITE,
                        ACCENT_BRIGHT,
                        Vec2::new(action_w, 36.0),
                    )
                    .clicked()
                    {
                        self.set_preview_visible(false);
                        self.show_perf_tips_modal = false;
                        if self.tray.is_some() {
                            self.set_hidden_to_tray(true, ctx);
                        } else {
                            ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                        }
                    }
                    if icon_pill_button(
                        ui,
                        None,
                        "Close",
                        CTRL_BG,
                        INK_PRIMARY,
                        HAIRLINE,
                        Vec2::new(close_w, 36.0),
                    )
                    .clicked()
                    {
                        self.show_perf_tips_modal = false;
                    }
                });
            });
    }

    fn render_connect_modal(&mut self, ctx: &egui::Context, status: &ConnectionStatus) {
        let mut open = self.show_connect_modal;
        let modal_max_w = (ctx.screen_rect().width() - 32.0).clamp(360.0, 464.0);
        egui::Window::new("Connect")
            .open(&mut open)
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(modal_max_w, 0.0))
            .frame(
                Frame::window(&ctx.style())
                    .fill(PANEL_BG)
                    .stroke(Stroke::new(1.0_f32, HAIRLINE))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(14, 10)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 9.0);
                let modal_w = ui.available_width();

                ui.horizontal(|ui| {
                    let btn_w = ((modal_w - 24.0) / 4.0).floor().max(72.0);
                    connect_mode_btn(ui, &mut self.connect_tab, ConnectModeTab::WifiLan, "Wi-Fi", btn_w);
                    connect_mode_btn(ui, &mut self.connect_tab, ConnectModeTab::Usb, "USB", btn_w);
                    connect_mode_btn(ui, &mut self.connect_tab, ConnectModeTab::WifiServer, "Wi-Fi S", btn_w);
                    connect_mode_btn(ui, &mut self.connect_tab, ConnectModeTab::PublicNet, "Public", btn_w);
                });

                soft_divider(ui);

                let label_w = 104.0_f32;
                let input_w = (modal_w - label_w - 8.0).max(200.0);

                match self.connect_tab {
                    ConnectModeTab::WifiLan => {
                        let discovered = self.ctrl.discovered_wifi_phones();
                        if !discovered.is_empty() {
                            for p in discovered {
                                let ip_s = p.ip.to_string();
                                if icon_pill_button(
                                    ui,
                                    None,
                                    &format!("Found: {} ({})", p.device_name, ip_s),
                                    CTRL_BG,
                                    INK_PRIMARY,
                                    HAIRLINE,
                                    Vec2::new(modal_w, 34.0),
                                )
                                .clicked()
                                {
                                    self.wifi_ip_input = ip_s;
                                    self.port_input = p.port.to_string();
                                }
                            }
                        }

                        aligned_form_row(ui, "Device IP:", label_w, |ui| {
                            let scan_w = 72.0_f32;
                            compact_text_input(
                                ui,
                                &mut self.wifi_ip_input,
                                (input_w - scan_w - 8.0).max(110.0),
                                false,
                            );
                            if icon_pill_button(
                                ui,
                                None,
                                "Scan",
                                CTRL_BG,
                                INK_PRIMARY,
                                HAIRLINE,
                                Vec2::new(scan_w, 34.0),
                            )
                            .clicked()
                            {
                                let found = self.ctrl.discovered_wifi_phones();
                                if let Some(first) = found.first() {
                                    self.wifi_ip_input = first.ip.to_string();
                                    self.port_input = first.port.to_string();
                                }
                            }
                        });

                        aligned_form_row(ui, "Port:", label_w, |ui| {
                            compact_text_input(ui, &mut self.port_input, input_w, false);
                        });
                    }
                    ConnectModeTab::Usb => {
                        aligned_form_row(ui, "USB Phone:", label_w, |ui| {
                            let refresh_w = 82.0_f32;
                            let combo_w = (input_w - refresh_w - 8.0).max(100.0);
                            let selected_label = self
                                .adb_devices
                                .iter()
                                .find(|d| d.serial == self.selected_adb_serial)
                                .map(|d| format!("{} ({})", d.model, d.serial))
                                .unwrap_or_else(|| "Select phone...".into());

                            egui::ComboBox::from_id_salt("adb_device_picker")
                                .truncate()
                                .selected_text(selected_label)
                                .width(combo_w)
                                .show_ui(ui, |ui| {
                                    for dev in &self.adb_devices {
                                        if ui
                                            .selectable_label(
                                                dev.serial == self.selected_adb_serial,
                                                format!("{} ({})", dev.model, dev.serial),
                                            )
                                            .clicked()
                                        {
                                            self.selected_adb_serial = dev.serial.clone();
                                        }
                                    }
                                });

                            if icon_pill_button(
                                ui,
                                None,
                                "Refresh",
                                CTRL_BG,
                                INK_PRIMARY,
                                HAIRLINE,
                                Vec2::new(refresh_w, 34.0),
                            )
                            .clicked()
                            {
                                match self.ctrl.scan_adb_devices() {
                                    Ok(list) => {
                                        self.adb_status = if list.is_empty() {
                                            "No USB phone detected".into()
                                        } else {
                                            format!("{} USB phone(s) ready", list.len())
                                        };
                                        if !list.iter().any(|d| d.serial == self.selected_adb_serial) {
                                            self.selected_adb_serial = list
                                                .first()
                                                .map(|d| d.serial.clone())
                                                .unwrap_or_default();
                                        }
                                        self.adb_devices = list;
                                    }
                                    Err(e) => {
                                        self.adb_devices.clear();
                                        self.adb_status = e;
                                    }
                                }
                            }
                        });

                        aligned_form_row(ui, "", label_w, |ui| {
                            ui.label(
                                RichText::new(&self.adb_status)
                                    .font(FontId::proportional(13.5))
                                    .color(INK_MUTED),
                            );
                        });

                        aligned_form_row(ui, "Port:", label_w, |ui| {
                            compact_text_input(ui, &mut self.port_input, input_w, false);
                        });
                    }
                    ConnectModeTab::WifiServer => {
                        aligned_form_row(ui, "PC IP:", label_w, |ui| {
                            Frame::NONE
                                .fill(WELL_BG)
                                .corner_radius(CornerRadius::same(5))
                                .inner_margin(Margin::symmetric(10, 6))
                                .show(ui, |ui| {
                                    ui.set_min_size(Vec2::new((input_w - 22.0).max(90.0), 20.0));
                                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                        ui.label(
                                            RichText::new(&self.pc_local_ip)
                                                .font(FontId::monospace(14.5))
                                                .color(INK_PRIMARY),
                                        );
                                    });
                                });
                        });

                        aligned_form_row(ui, "Port:", label_w, |ui| {
                            compact_text_input(ui, &mut self.port_input, input_w, false);
                        });

                        aligned_form_row(ui, "", label_w, |ui| {
                            ui.label(
                                RichText::new("On phone: Menu -> Wi-Fi S and enter PC IP")
                                    .font(FontId::proportional(13.5))
                                    .color(INK_MUTED),
                            );
                        });
                    }
                    ConnectModeTab::PublicNet => {
                        aligned_form_row(ui, "Relay Server:", label_w, |ui| {
                            compact_text_input(ui, &mut self.relay_addr_input, input_w, false);
                        });

                        aligned_form_row(ui, "Room Code:", label_w, |ui| {
                            let rand_w = 82.0_f32;
                            compact_text_input(
                                ui,
                                &mut self.public_room_code,
                                (input_w - rand_w - 8.0).max(100.0),
                                false,
                            );
                            if icon_pill_button(
                                ui,
                                None,
                                "Random",
                                CTRL_BG,
                                INK_PRIMARY,
                                HAIRLINE,
                                Vec2::new(rand_w, 34.0),
                            )
                            .clicked()
                            {
                                self.public_room_code = generate_room_code();
                            }
                        });

                        aligned_form_row(ui, "Passphrase:", label_w, |ui| {
                            compact_text_input(ui, &mut self.public_passphrase, input_w, true);
                        });
                    }
                }

                aligned_form_row(ui, "Stream:", label_w, |ui| {
                    ui.checkbox(&mut self.opt_video, "Video");
                    ui.add_space(18.0);
                    ui.checkbox(&mut self.opt_audio, "Audio");
                });

                match status {
                    ConnectionStatus::Connecting(msg) => {
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new(msg)
                                    .font(FontId::proportional(14.0))
                                    .color(LED_AMBER),
                            );
                        });
                    }
                    ConnectionStatus::Error(err) => {
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new(err)
                                    .font(FontId::proportional(14.0))
                                    .color(LED_RED),
                            );
                        });
                    }
                    _ => {}
                }

                let port = self.parsed_port();
                let opts = self.connect_options();
                let can_start = match self.connect_tab {
                    ConnectModeTab::Usb => !self.selected_adb_serial.is_empty(),
                    ConnectModeTab::WifiLan => !self.wifi_ip_input.trim().is_empty(),
                    ConnectModeTab::WifiServer => true,
                    ConnectModeTab::PublicNet => {
                        !self.relay_addr_input.trim().is_empty()
                            && !self.public_room_code.trim().is_empty()
                    }
                };

                ui.add_space(4.0);
                ui.vertical_centered(|ui| {
                    let btn_text = if self.connect_tab == ConnectModeTab::WifiServer {
                        "Start Server"
                    } else {
                        "Start"
                    };
                    ui.add_enabled_ui(can_start, |ui| {
                        if icon_pill_button(
                            ui,
                            None,
                            btn_text,
                            ACCENT,
                            Color32::WHITE,
                            ACCENT_BRIGHT,
                            Vec2::new(166.0, 36.0),
                        )
                        .clicked()
                        {
                            match self.connect_tab {
                                ConnectModeTab::WifiLan => {
                                    let ip = self.wifi_ip_input.trim();
                                    let addr = if ip.contains(':') {
                                        ip.to_string()
                                    } else {
                                        format!("{ip}:{port}")
                                    };
                                    self.ctrl.connect(
                                        ConnectTarget::WifiDirectOrLan {
                                            addr,
                                            passphrase: self.wifi_passphrase.clone(),
                                            e2ee: true,
                                        },
                                        opts,
                                    );
                                }
                                ConnectModeTab::Usb => {
                                    self.ctrl.connect(
                                        ConnectTarget::Usb {
                                            serial: self.selected_adb_serial.clone(),
                                            local_port: port,
                                            remote_port: port,
                                        },
                                        opts,
                                    );
                                }
                                ConnectModeTab::WifiServer => {
                                    self.pc_local_ip = self.ctrl.local_pc_ip();
                                    self.ctrl.connect(
                                        ConnectTarget::WifiServer {
                                            port,
                                            passphrase: self.wifi_passphrase.clone(),
                                            e2ee: true,
                                        },
                                        opts,
                                    );
                                }
                                ConnectModeTab::PublicNet => {
                                    self.ctrl.connect(
                                        ConnectTarget::PublicNetwork {
                                            relay_addr: self.relay_addr_input.trim().to_string(),
                                            room_code: self.public_room_code.trim().to_uppercase(),
                                            passphrase: self.public_passphrase.clone(),
                                        },
                                        opts,
                                    );
                                }
                            }
                        }
                    });
                });
            });
        if !open {
            self.show_connect_modal = false;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn ui_settings_lens(
        &mut self,
        ui: &mut Ui,
        status: &ConnectionStatus,
        caps: Option<&freecam_protocol::camera::DeviceCapabilities>,
        state: &freecam_protocol::camera::ActiveCameraState,
        telemetry: &freecam_protocol::camera::StreamTelemetry,
        rx_fps: f32,
        out_fps: f32,
        rx_bitrate_kbps: u32,
        rtt_ms: f32,
        _decoder_backend: &str,
    ) {
        let is_connected = matches!(status, ConnectionStatus::Connected { .. });
        let active_lens = caps.and_then(|c| {
            c.cameras
                .iter()
                .find(|l| l.camera_id == state.camera_id && l.physical_id == state.physical_id)
                .or_else(|| c.cameras.first())
        });

        // Section 1 (Collapsible): Status Telemetry + Preview Toggle
        collapsible_section_header(ui, IconKind::Gear, "Status", &mut self.sec_status_open);
        if self.sec_status_open {
            accordion_body(ui, |ui| {
                let status_title = match status {
                    ConnectionStatus::Connected { peer_name, .. } => peer_name.clone(),
                    ConnectionStatus::Connecting(msg) => msg.clone(),
                    ConnectionStatus::Error(err) => err.clone(),
                    ConnectionStatus::Disconnected => "Ready".to_string(),
                };

                let eff_kbps = if rx_bitrate_kbps > 0 {
                    rx_bitrate_kbps
                } else if is_connected {
                    telemetry.bitrate_kbps
                } else {
                    0
                };
                let shown_fps = if out_fps > 0.1 {
                    out_fps
                } else if rx_fps > 0.1 {
                    rx_fps
                } else {
                    self.preview_fps
                };
                let cam_fps = if telemetry.actual_fps > 0.1 {
                    telemetry.actual_fps
                } else {
                    rx_fps
                };
                let (disp_w, disp_h) = if state.rotation_deg % 180 == 90 {
                    (state.height, state.width)
                } else {
                    (state.width, state.height)
                };

                let orient_sub = if disp_h >= 2160 {
                    "4K UHD"
                } else if disp_w >= disp_h {
                    "Landscape HD"
                } else {
                    "Portrait HD"
                };
                let fps_sub = format!("Cap {} · Cam {:.0}", state.fps, cam_fps);
                let bitrate_main = format!("{:.2} Mbps", (eff_kbps as f32) / 1000.0);
                let bitrate_sub = if eff_kbps > 0 {
                    format!("{} kbps", format_with_commas(eff_kbps))
                } else {
                    "Idle".to_string()
                };
                let rtt_color = if !is_connected {
                    INK_SECONDARY
                } else if rtt_ms < 25.0 {
                    LED_GREEN
                } else if rtt_ms < 80.0 {
                    LED_AMBER
                } else {
                    LED_RED
                };
                let rtt_sub = if matches!(status, ConnectionStatus::Connected { mode_badge, .. } if mode_badge == "TEST CAMERA")
                {
                    "Local Synth"
                } else {
                    "Transport RTT"
                };

                let card_w = ui.available_width();
                let card_h = 172.0_f32;
                let (card_rect, _) = ui.allocate_exact_size(Vec2::new(card_w, card_h), Sense::hover());
                if ui.is_rect_visible(card_rect) {
                    let p = ui.painter();
                    let soft_line = Color32::from_rgb(30, 30, 38);
                    p.rect_filled(card_rect, CornerRadius::same(6), WELL_BG);

                    let inner = card_rect.shrink2(Vec2::new(12.0, 12.0));
                    let header_y = inner.top() + 10.0;

                    // Clean left-aligned device/status title (zero status dot or badge pill)
                    let title_clip = Rect::from_min_max(
                        Pos2::new(inner.left() + 2.0, inner.top()),
                        Pos2::new(inner.right(), inner.top() + 24.0),
                    );
                    p.with_clip_rect(title_clip).text(
                        Pos2::new(inner.left() + 2.0, header_y),
                        Align2::LEFT_CENTER,
                        status_title,
                        FontId::proportional(14.5),
                        INK_PRIMARY,
                    );

                    // 1px Hairline header divider
                    let div_y = (inner.top() + 28.0).round();
                    p.rect_filled(
                        Rect::from_min_max(
                            Pos2::new(inner.left(), div_y),
                            Pos2::new(inner.right(), div_y + 1.0),
                        ),
                        CornerRadius::ZERO,
                        soft_line,
                    );

                    // Open editorial 2x2 Hairline Cross-Grid
                    let grid_y0 = inner.top() + 34.0;
                    let row_h = 56.0_f32;
                    let grid_mid_y = (grid_y0 + row_h).round();
                    let grid_bot_y = (grid_y0 + row_h * 2.0).round();
                    let split_x = inner.center().x.round();
                    let col_w = ((inner.width() - 12.0) * 0.5).max(80.0);

                    p.rect_filled(
                        Rect::from_min_max(
                            Pos2::new(split_x, grid_y0 + 4.0),
                            Pos2::new(split_x + 1.0, grid_bot_y - 4.0),
                        ),
                        CornerRadius::ZERO,
                        soft_line,
                    );
                    p.rect_filled(
                        Rect::from_min_max(
                            Pos2::new(inner.left(), grid_mid_y),
                            Pos2::new(inner.right(), grid_mid_y + 1.0),
                        ),
                        CornerRadius::ZERO,
                        soft_line,
                    );

                    let res_val = format!("{disp_w} × {disp_h}");
                    let fps_val = format!("{shown_fps:.1} fps");
                    let rtt_val = format!("{rtt_ms:.1} ms");

                    let cells: [(usize, usize, &str, &str, Color32, &str); 4] = [
                        (0, 0, "Resolution", &res_val, INK_PRIMARY, orient_sub),
                        (1, 0, "Frame Rate", &fps_val, INK_PRIMARY, &fps_sub),
                        (0, 1, "Bitrate", &bitrate_main, INK_PRIMARY, &bitrate_sub),
                        (1, 1, "Latency", &rtt_val, rtt_color, rtt_sub),
                    ];
                    for (col, row, label, val, val_col, sub) in cells {
                        let cx0 = if col == 0 { inner.left() + 2.0 } else { split_x + 14.0 };
                        let cw = if col == 0 { (split_x - cx0 - 8.0).max(60.0) } else { col_w };
                        let cy0 = grid_y0 + (row as f32) * row_h;
                        let cell_rect = Rect::from_min_size(Pos2::new(cx0, cy0), Vec2::new(cw, row_h));
                        let cp = p.with_clip_rect(cell_rect);
                        cp.text(
                            Pos2::new(cx0, cy0 + 13.0),
                            Align2::LEFT_CENTER,
                            label,
                            FontId::proportional(11.5),
                            INK_MUTED,
                        );
                        cp.text(
                            Pos2::new(cx0, cy0 + 30.0),
                            Align2::LEFT_CENTER,
                            val,
                            FontId::monospace(14.0),
                            val_col,
                        );
                        cp.text(
                            Pos2::new(cx0, cy0 + 45.0),
                            Align2::LEFT_CENTER,
                            sub,
                            FontId::proportional(11.0),
                            INK_MUTED,
                        );
                    }
                }

                let toggle_label = if self.show_preview {
                    "Hide Preview"
                } else {
                    "Show Preview"
                };
                if icon_pill_button(
                    ui,
                    Some(if self.show_preview {
                        IconKind::EyeOff
                    } else {
                        IconKind::Eye
                    }),
                    toggle_label,
                    if self.show_preview { CTRL_BG } else { ACCENT },
                    if self.show_preview { INK_PRIMARY } else { Color32::WHITE },
                    if self.show_preview { HAIRLINE } else { ACCENT_BRIGHT },
                    Vec2::new(ui.available_width(), 34.0),
                )
                .clicked()
                {
                    self.set_preview_visible(!self.show_preview);
                }
                ui.label(
                    RichText::new("Hiding preview lowers GPU usage")
                        .font(FontId::proportional(13.0))
                        .color(INK_MUTED),
                );
            });
        }

        flush_divider(ui);

        // Section 2 (Collapsible): Lenses + Quick Switch Lens
        collapsible_section_header(ui, IconKind::Aperture, "Lenses", &mut self.sec_lenses_open);
        if self.sec_lenses_open {
            accordion_body(ui, |ui| {
                if let Some(c) = caps {
                    for lens in &c.cameras {
                        let selected =
                            lens.camera_id == state.camera_id && lens.physical_id == state.physical_id;
                        let hw_line = lens.hardware_summary();
                        if radio_lens_row(ui, selected, &lens.label, Some(&hw_line)).clicked() {
                            self.ctrl.send_command(CameraCommand::SwitchCamera {
                                camera_id: lens.camera_id.clone(),
                                physical_id: lens.physical_id.clone(),
                            });
                        }
                    }
                } else {
                    Frame::NONE
                        .fill(WELL_BG)
                        .corner_radius(CornerRadius::same(5))
                        .inner_margin(Margin::same(12))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(
                                RichText::new("Connect phone or click Test Camera to scan hardware lenses")
                                    .font(FontId::proportional(13.5))
                                    .color(INK_MUTED),
                            );
                        });
                }

                ui.add_enabled_ui(is_connected, |ui| {
                    if icon_pill_button(
                        ui,
                        Some(IconKind::SwitchLens),
                        "Switch Lens",
                        CTRL_BG,
                        INK_PRIMARY,
                        HAIRLINE,
                        Vec2::new(ui.available_width(), 34.0),
                    )
                    .clicked()
                    {
                        self.ctrl.switch_next_lens();
                    }
                });
            });
        }

        flush_divider(ui);

        // Section 3 (Collapsible): Stream & Bitrate
        collapsible_section_header(ui, IconKind::Layers, "Stream & Bitrate", &mut self.sec_stream_open);
        if self.sec_stream_open {
            accordion_body(ui, |ui| {
                let max_fps_for_res = active_lens.map(|l| {
                    l.max_fps_for_resolution(state.width, state.height)
                        .unwrap_or_else(|| l.max_fps_overall())
                });

                let lbl_w = 92.0_f32;
                let row_gap = ui.spacing().item_spacing.x;
                aligned_form_row(ui, "Target FPS", lbl_w, |ui| {
                    let btn_w = ((ui.available_width() - row_gap * 3.0) / 4.0).floor().max(42.0);
                    for fps_opt in [24u32, 30u32, 60u32, 120u32] {
                        let selected = state.fps == fps_opt;
                        if icon_pill_button(
                            ui,
                            None,
                            &format!("{fps_opt}"),
                            if selected { ACCENT } else { CTRL_BG },
                            if selected { Color32::WHITE } else { INK_PRIMARY },
                            if selected { ACCENT_BRIGHT } else { HAIRLINE },
                            Vec2::new(btn_w, 34.0),
                        )
                        .clicked()
                        {
                            self.apply_target_fps(state, fps_opt);
                        }
                    }
                });

                if let Some(max_f) = max_fps_for_res {
                    if state.fps > max_f {
                        ui.label(
                            RichText::new("Warning: Only select devices support this FPS.")
                                .font(FontId::proportional(13.0))
                                .color(LED_AMBER),
                        );
                    }
                } else if state.fps >= 60 {
                    ui.label(
                        RichText::new("Warning: Only select devices support this FPS.")
                            .font(FontId::proportional(13.0))
                            .color(LED_AMBER),
                    );
                }

                // Strict hardware-scanned resolution presets
                let mut res_choices: Vec<(u32, u32, u32)> = Vec::new();
                let mut seen_res = HashSet::new();
                if let Some(lens) = active_lens {
                    for p in &lens.supported_profiles {
                        if p.max_fps <= 120 && seen_res.insert((p.width, p.height)) {
                            let hw_max_fps = lens
                                .max_fps_for_resolution(p.width, p.height)
                                .unwrap_or(p.max_fps);
                            res_choices.push((p.width, p.height, hw_max_fps));
                        }
                    }
                }
                if res_choices.is_empty() {
                    res_choices = vec![
                        (1920, 1080, 30),
                        (1280, 720, 60),
                        (640, 480, 30),
                    ];
                }
                let current_res_label = format!("{} × {} @ {}", state.width, state.height, state.fps);
                aligned_form_row(ui, "Resolution", lbl_w, |ui| {
                    egui::ComboBox::from_id_salt("settings_res_combo")
                        .truncate()
                        .selected_text(current_res_label)
                        .height(34.0)
                        .width(ui.available_width())
                        .show_ui(ui, |ui| {
                            for (w, h, hw_max_fps) in &res_choices {
                                let sel = state.width == *w && state.height == *h;
                                let item_label = format!("{w} × {h}  (HW max {hw_max_fps} fps)");
                                if ui.selectable_label(sel, item_label).clicked() {
                                    let target_fps = state.fps;
                                    self.opt_fps = target_fps;
                                    let manual = self.ctrl.manual_bitrate_kbps.load(Ordering::Relaxed);
                                    let bitrate = if manual > 0 {
                                        manual
                                    } else {
                                        recommended_bitrate_kbps(*w, *h, target_fps)
                                    };
                                    self.ctrl.send_command(CameraCommand::SetStreamProfile {
                                        width: *w,
                                        height: *h,
                                        fps: target_fps,
                                        codec: state.codec,
                                        bitrate_kbps: bitrate,
                                    });
                                }
                            }
                        });
                });

                let device_codecs = caps.map(|c| c.supported_codecs.as_slice());
                let avail_codecs = self.pc_codecs.intersect(device_codecs);
                let all_codecs = [
                    (VideoCodec::H264, "H.264"),
                    (VideoCodec::H265, "HEVC"),
                    (VideoCodec::Mjpeg, "MJPEG"),
                ];
                aligned_form_row(ui, "Codec", lbl_w, |ui| {
                    let btn_w = ((ui.available_width() - row_gap * 2.0) / 3.0).floor().max(54.0);
                    for (codec, name) in all_codecs {
                        let selected = state.codec == codec;
                        let supported = !is_connected || avail_codecs.contains(&codec);
                        ui.add_enabled_ui(supported, |ui| {
                            let resp = icon_pill_button(
                                ui,
                                None,
                                name,
                                if selected { ACCENT } else { CTRL_BG },
                                if selected { Color32::WHITE } else { INK_PRIMARY },
                                if selected { ACCENT_BRIGHT } else { HAIRLINE },
                                Vec2::new(btn_w, 34.0),
                            )
                            .on_hover_text(if supported {
                                format!("Encode stream with {name}")
                            } else {
                                format!("{name} hardware codec is unavailable on this phone/PC")
                            });
                            if resp.clicked() {
                                self.ctrl.send_command(CameraCommand::SetStreamProfile {
                                    width: state.width,
                                    height: state.height,
                                    fps: state.fps,
                                    codec,
                                    bitrate_kbps: state.bitrate_kbps,
                                });
                            }
                        });
                    }
                });
                if !avail_codecs.contains(&state.codec) {
                    ui.label(
                        RichText::new("Warning: Selected codec may not be supported by this device/PC.")
                            .font(FontId::proportional(13.0))
                            .color(LED_AMBER),
                    );
                }
                ui.label(
                    RichText::new(self.pc_codecs.scan_summary(device_codecs))
                        .font(FontId::monospace(12.5))
                        .color(INK_MUTED),
                );

                // Live-throttled Bitrate Slider + Readout Pill + Clean 3x2 Preset Bitrate Grid
                if !self.bitrate_pending && self.bitrate_last_sent.is_none() {
                    self.bitrate_draft_kbps = state.bitrate_kbps.clamp(250, 50_000);
                }
                let live_kbps = if rx_bitrate_kbps > 0 {
                    rx_bitrate_kbps
                } else {
                    telemetry.bitrate_kbps
                };
                ui.label(
                    RichText::new(format!(
                        "Live Bitrate: {:.2} Mbps",
                        (live_kbps as f32) / 1000.0,
                    ))
                    .font(FontId::proportional(14.0))
                    .color(INK_SECONDARY),
                );

                let pill_w = 114.0_f32;
                ui.horizontal(|ui| {
                    let slider_w = (ui.available_width() - pill_w - row_gap).max(80.0);
                    let slider_resp = ui
                        .allocate_ui(Vec2::new(slider_w, 28.0), |ui| {
                            crimson_slider_u32(ui, &mut self.bitrate_draft_kbps, 250..=50_000, true)
                        })
                        .inner;

                    if poll_live_slider(
                        slider_resp.changed(),
                        slider_resp.dragged(),
                        &mut self.bitrate_last_sent,
                        &mut self.bitrate_pending,
                        Duration::from_millis(60),
                    ) {
                        let k = self.bitrate_draft_kbps.clamp(250, 50_000);
                        self.ctrl
                            .send_command(CameraCommand::SetBitrate { bitrate_kbps: k });
                    }

                    Frame::NONE
                        .fill(WELL_BG)
                        .corner_radius(CornerRadius::same(5))
                        .inner_margin(Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.set_min_size(Vec2::new((pill_w - 18.0).max(60.0), 20.0));
                            ui.with_layout(
                                Layout::centered_and_justified(egui::Direction::LeftToRight),
                                |ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "{} kbps",
                                            format_with_commas(self.bitrate_draft_kbps)
                                        ))
                                        .font(FontId::monospace(13.0))
                                        .color(INK_PRIMARY),
                                    );
                                },
                            );
                        });
                });

                let preset_rows = [
                    [(500u32, "500k"), (1_000, "1M"), (2_500, "2.5M")],
                    [(6_000u32, "6M"), (12_000, "12M"), (25_000, "25M")],
                ];
                for row in preset_rows {
                    ui.horizontal(|ui| {
                        let pill_pw = ((ui.available_width() - row_gap * 2.0) / 3.0).floor().max(54.0);
                        for (kbps_opt, label) in row {
                            let sel = state.bitrate_kbps == kbps_opt;
                            if icon_pill_button(
                                ui,
                                None,
                                label,
                                if sel { ACCENT } else { CTRL_BG },
                                if sel { Color32::WHITE } else { INK_PRIMARY },
                                if sel { ACCENT_BRIGHT } else { HAIRLINE },
                                Vec2::new(pill_pw, 32.0),
                            )
                            .clicked()
                            {
                                self.bitrate_draft_kbps = kbps_opt;
                                self.bitrate_last_sent = None;
                                self.bitrate_pending = false;
                                self.ctrl.send_command(CameraCommand::SetBitrate {
                                    bitrate_kbps: kbps_opt,
                                });
                            }
                        }
                    });
                }
            });
        }

        flush_divider(ui);

        // Section 4 (Collapsible): Stabilization & Viewfinder
        collapsible_section_header(
            ui,
            IconKind::Gear,
            "Stabilization & Viewfinder",
            &mut self.sec_stab_open,
        );
        if self.sec_stab_open {
            accordion_body(ui, |ui| {
                let row_gap = ui.spacing().item_spacing.x;
                let has_ois = active_lens.map(|l| l.supports_ois).unwrap_or(true);
                let has_eis = active_lens.map(|l| l.supports_eis).unwrap_or(true);
                let has_hdr10 = active_lens.map(|l| l.supports_hdr10).unwrap_or(false);

                ui.horizontal(|ui| {
                    let stab_w = ((ui.available_width() - row_gap * 3.0) / 4.0).floor().max(52.0);
                    for (mode, name, supported) in [
                        (StabilizationMode::Off, "Off", true),
                        (StabilizationMode::Optical, "OIS", has_ois),
                        (StabilizationMode::Electronic, "EIS", has_eis),
                        (StabilizationMode::Hybrid, "Hybrid", has_ois && has_eis),
                    ] {
                        let selected = state.stabilization == mode && supported;
                        ui.add_enabled_ui(supported, |ui| {
                            if icon_pill_button(
                                ui,
                                None,
                                name,
                                if selected { ACCENT } else { CTRL_BG },
                                if selected { Color32::WHITE } else { INK_PRIMARY },
                                if selected { ACCENT_BRIGHT } else { HAIRLINE },
                                Vec2::new(stab_w, 34.0),
                            )
                            .on_hover_text(if supported {
                                format!("Set stabilization to {name}")
                            } else {
                                format!("{name} is not supported by this lens")
                            })
                            .clicked()
                            {
                                self.ctrl
                                    .send_command(CameraCommand::SetStabilization { mode });
                            }
                        });
                    }
                });

                if caps.is_some() && !has_ois && !has_eis {
                    ui.label(
                        RichText::new("Hardware OIS/EIS is not reported on this lens.")
                            .font(FontId::proportional(12.5))
                            .color(INK_MUTED),
                    );
                }

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("HDR 10-bit")
                            .font(FontId::proportional(14.5))
                            .color(if has_hdr10 || caps.is_none() { INK_PRIMARY } else { INK_MUTED }),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_enabled_ui(has_hdr10, |ui| {
                            let mut hdr = state.hdr_enabled && has_hdr10;
                            if toggle_switch(ui, &mut hdr).changed() {
                                self.ctrl.send_command(CameraCommand::SetHdr { enabled: hdr });
                            }
                        });
                        if caps.is_some() && !has_hdr10 {
                            ui.label(
                                RichText::new("Unsupported")
                                    .font(FontId::proportional(12.5))
                                    .color(INK_MUTED),
                            );
                        }
                    });
                });

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("3x3 Viewfinder Grid")
                            .font(FontId::proportional(14.5))
                            .color(INK_PRIMARY),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        toggle_switch(ui, &mut self.show_grid);
                    });
                });

                let max_torch = active_lens.map(|l| l.max_torch_strength).unwrap_or(1).max(1);
                let mut strength = state.torch_strength.clamp(1, max_torch);
                if state.torch_enabled && max_torch > 1 {
                    ui.label(
                        RichText::new(format!("Flash Strength: {strength} / {max_torch}"))
                            .font(FontId::proportional(14.0))
                            .color(INK_SECONDARY),
                    );
                    if crimson_slider_u32(ui, &mut strength, 1..=max_torch, false).changed() {
                        self.ctrl.send_command(CameraCommand::SetTorch {
                            enabled: true,
                            strength,
                        });
                    }
                }
            });
        }
        flush_divider(ui);
    }

    fn ui_settings_focus_exposure(
        &mut self,
        ui: &mut Ui,
        caps: Option<&freecam_protocol::camera::DeviceCapabilities>,
        state: &freecam_protocol::camera::ActiveCameraState,
        telemetry: &freecam_protocol::camera::StreamTelemetry,
    ) {
        let active_lens = caps.and_then(|c| {
            c.cameras
                .iter()
                .find(|l| l.camera_id == state.camera_id && l.physical_id == state.physical_id)
                .or_else(|| c.cameras.first())
        });

        let optics_is_default = is_optics_default(state);
        ui.add_space(2.0);
        ui.add_enabled_ui(!optics_is_default, |ui| {
            let lbl = if optics_is_default {
                "Optics at Default"
            } else {
                "Reset Optics to Default"
            };
            let resp = icon_pill_button(
                ui,
                Some(IconKind::Reset),
                lbl,
                CTRL_BG,
                if optics_is_default { INK_MUTED } else { INK_PRIMARY },
                HAIRLINE,
                Vec2::new(ui.available_width(), 34.0),
            )
            .on_hover_text("Reset Focus (AF-C), Exposure (Auto AE, 0 EV), and White Balance (Auto WB)");
            if resp.clicked() {
                self.reset_optics_to_default();
            }
        });
        ui.add_space(6.0);
        flush_divider(ui);

        collapsible_section_header(
            ui,
            IconKind::AutoFocus,
            "Focus Distance",
            &mut self.sec_focus_open,
        );
        if self.sec_focus_open {
            accordion_body(ui, |ui| {
                let row_gap = ui.spacing().item_spacing.x;
                let raw_max_d = active_lens
                    .map(|l| l.min_focus_distance_diopters)
                    .unwrap_or(10.0);
                let can_focus = raw_max_d > 0.01;

                ui.add_enabled_ui(can_focus, |ui| {
                    ui.horizontal(|ui| {
                        let btn_w = ((ui.available_width() - row_gap * 3.0) / 4.0).floor().max(52.0);
                        for (mode, label) in [
                            (FocusMode::ContinuousVideo, "AF-C"),
                            (FocusMode::Auto, "AF-S"),
                            (FocusMode::Manual, "Manual"),
                            (FocusMode::Infinity, "Infinity"),
                        ] {
                            let sel = state.focus_mode == mode;
                            if icon_pill_button(
                                ui,
                                None,
                                label,
                                if sel { ACCENT } else { CTRL_BG },
                                if sel { Color32::WHITE } else { INK_PRIMARY },
                                if sel { ACCENT_BRIGHT } else { HAIRLINE },
                                Vec2::new(btn_w, 34.0),
                            )
                            .clicked()
                            {
                                self.focus_last_sent = None;
                                self.focus_pending = false;
                                self.ctrl
                                    .send_command(CameraCommand::SetFocusMode { mode });
                            }
                        }
                    });
                });

                if !can_focus {
                    ui.label(
                        RichText::new("Selected lens is fixed-focus (switch to Back camera)")
                            .font(FontId::proportional(13.5))
                            .color(LED_AMBER),
                    );
                } else if state.focus_mode == FocusMode::Manual {
                    if !self.focus_pending && self.focus_last_sent.is_none() {
                        self.focus_draft_diopters = state.manual_focus_diopters.clamp(0.0, raw_max_d);
                    }
                    ui.label(
                        RichText::new(format!(
                            "Distance: {:.1} D  |  Lens: {:.1} D",
                            self.focus_draft_diopters, telemetry.current_focus_diopters
                        ))
                        .font(FontId::monospace(13.5))
                        .color(INK_PRIMARY),
                    );
                    let f_resp = crimson_slider_f32(
                        ui,
                        &mut self.focus_draft_diopters,
                        0.0..=raw_max_d,
                        false,
                    );
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Far (Infinity)")
                                .font(FontId::proportional(13.0))
                                .color(INK_MUTED),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new("Near (Macro)")
                                    .font(FontId::proportional(13.0))
                                    .color(INK_MUTED),
                            );
                        });
                    });
                    if poll_live_slider(
                        f_resp.changed(),
                        f_resp.dragged(),
                        &mut self.focus_last_sent,
                        &mut self.focus_pending,
                        Duration::from_millis(33),
                    ) {
                        let d = self.focus_draft_diopters.clamp(0.0, raw_max_d);
                        self.ctrl
                            .send_command(CameraCommand::SetManualFocus { diopters: d });
                    }
                } else {
                    let mode_hint = match state.focus_mode {
                        FocusMode::ContinuousVideo => "Continuous video autofocus",
                        FocusMode::Auto => "Single-shot locked (click AF-S or viewfinder to refocus)",
                        FocusMode::Infinity => "Locked to infinity (0.0 D)",
                        FocusMode::Manual => "",
                    };
                    ui.label(
                        RichText::new(format!(
                            "{mode_hint}  |  Lens: {:.1} D",
                            telemetry.current_focus_diopters
                        ))
                        .font(FontId::proportional(12.5))
                        .color(INK_MUTED),
                    );
                }
            });
        }

        flush_divider(ui);

        collapsible_section_header(
            ui,
            IconKind::Aperture,
            "Exposure",
            &mut self.sec_exposure_open,
        );
        if self.sec_exposure_open {
            accordion_body(ui, |ui| {
                let iso_min = active_lens.map(|l| l.iso_min).unwrap_or(50).max(1);
                let iso_max = active_lens.map(|l| l.iso_max).unwrap_or(6400).max(iso_min);
                let shut_min_us = active_lens
                    .map(|l| (l.exposure_time_min_ns / 1000).max(50) as u32)
                    .unwrap_or(100);
                let shut_max_us = active_lens
                    .map(|l| (l.exposure_time_max_ns / 1000).min(200_000) as u32)
                    .unwrap_or(100_000)
                    .max(shut_min_us + 100);
                let supports_ae_lock = active_lens.map(|l| l.supports_ae_lock).unwrap_or(true);
                let auto_sel = state.exposure_mode == ExposureMode::Auto;

                ui.horizontal(|ui| {
                    if icon_pill_button(
                        ui,
                        None,
                        "Auto AE",
                        if auto_sel { ACCENT } else { CTRL_BG },
                        if auto_sel { Color32::WHITE } else { INK_PRIMARY },
                        if auto_sel { ACCENT_BRIGHT } else { HAIRLINE },
                        Vec2::new(92.0, 34.0),
                    )
                    .clicked()
                    {
                        self.exp_last_sent = None;
                        self.exp_pending = false;
                        self.ctrl.send_command(CameraCommand::SetExposureMode {
                            mode: ExposureMode::Auto,
                        });
                    }
                    if icon_pill_button(
                        ui,
                        None,
                        "Manual",
                        if !auto_sel { ACCENT } else { CTRL_BG },
                        if !auto_sel { Color32::WHITE } else { INK_PRIMARY },
                        if !auto_sel { ACCENT_BRIGHT } else { HAIRLINE },
                        Vec2::new(92.0, 34.0),
                    )
                    .clicked()
                    {
                        self.ev_last_sent = None;
                        self.ev_pending = false;
                        // Seed Manual Exposure from live sensor telemetry so switching never snaps to black
                        let seed_iso = if telemetry.current_iso > 0 {
                            telemetry.current_iso
                        } else {
                            state.manual_iso
                        }
                        .clamp(iso_min, iso_max);
                        let seed_us = if telemetry.current_exposure_ns > 0 {
                            (telemetry.current_exposure_ns / 1000) as u32
                        } else {
                            (state.manual_exposure_ns / 1000) as u32
                        }
                        .clamp(shut_min_us, shut_max_us);
                        self.iso_draft = seed_iso;
                        self.shutter_draft_us = seed_us;
                        self.exp_last_sent = None;
                        self.exp_pending = false;
                        self.ctrl.send_command(CameraCommand::SetManualExposure {
                            iso: seed_iso,
                            exposure_time_ns: (seed_us as u64) * 1000,
                        });
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let lock_enabled = auto_sel && supports_ae_lock;
                        ui.add_enabled_ui(lock_enabled, |ui| {
                            let mut ae_lock = state.ae_lock && auto_sel;
                            if toggle_switch(ui, &mut ae_lock).changed() {
                                self.ctrl
                                    .send_command(CameraCommand::SetAeLock { locked: ae_lock });
                            }
                        });
                        ui.label(
                            RichText::new("AE Lock")
                                .font(FontId::proportional(14.0))
                                .color(if lock_enabled { INK_SECONDARY } else { INK_MUTED }),
                        );
                    });
                });

                if state.exposure_mode == ExposureMode::Auto {
                    let ev_min = active_lens.map(|l| l.ev_min).unwrap_or(-12);
                    let ev_max = active_lens.map(|l| l.ev_max).unwrap_or(12);
                    let ev_step = active_lens
                        .map(|l| l.ev_step)
                        .filter(|s| *s > 0.001)
                        .unwrap_or(0.333);
                    if !self.ev_pending && self.ev_last_sent.is_none() {
                        self.ev_draft_steps = state.ev_compensation.clamp(ev_min, ev_max);
                    }
                    let ev_stops = (self.ev_draft_steps as f32) * ev_step;
                    let ev_label = if state.ae_lock {
                        format!("EV Compensation: {ev_stops:+.1} EV  (AE Locked)")
                    } else {
                        format!("EV Compensation: {ev_stops:+.1} EV")
                    };
                    ui.label(
                        RichText::new(ev_label)
                            .font(FontId::monospace(13.5))
                            .color(if state.ae_lock { INK_MUTED } else { INK_SECONDARY }),
                    );
                    ui.add_enabled_ui(!state.ae_lock, |ui| {
                        let mut ev_f = self.ev_draft_steps as f32;
                        let ev_resp = crimson_slider_f32(
                            ui,
                            &mut ev_f,
                            (ev_min as f32)..=(ev_max as f32),
                            false,
                        );
                        if ev_resp.changed() {
                            self.ev_draft_steps = ev_f.round() as i32;
                        }
                        if poll_live_slider(
                            ev_resp.changed(),
                            ev_resp.dragged(),
                            &mut self.ev_last_sent,
                            &mut self.ev_pending,
                            Duration::from_millis(33),
                        ) {
                            let clamped = self.ev_draft_steps.clamp(ev_min, ev_max);
                            self.ctrl.send_command(CameraCommand::SetExposureCompensation {
                                ev_steps: clamped,
                            });
                        }
                    });
                    if telemetry.current_iso > 0 {
                        ui.label(
                            RichText::new(format!(
                                "Live AE: ISO {}  ·  {}",
                                telemetry.current_iso,
                                format_shutter_ns(telemetry.current_exposure_ns),
                            ))
                            .font(FontId::monospace(12.5))
                            .color(INK_MUTED),
                        );
                    }
                } else {
                    if !self.exp_pending && self.exp_last_sent.is_none() {
                        self.iso_draft = state.manual_iso.clamp(iso_min, iso_max);
                        self.shutter_draft_us =
                            ((state.manual_exposure_ns / 1000) as u32).clamp(shut_min_us, shut_max_us);
                    }

                    ui.label(
                        RichText::new(format!(
                            "ISO: {}  |  Sensor: {}",
                            self.iso_draft, telemetry.current_iso
                        ))
                        .font(FontId::monospace(13.5))
                        .color(INK_PRIMARY),
                    );
                    let iso_resp =
                        crimson_slider_u32(ui, &mut self.iso_draft, iso_min..=iso_max, true);

                    let shut_str = format_shutter_ns((self.shutter_draft_us as u64) * 1000);
                    let live_shut_str = format_shutter_ns(telemetry.current_exposure_ns);
                    ui.label(
                        RichText::new(format!("Shutter: {shut_str}  |  Sensor: {live_shut_str}"))
                            .font(FontId::monospace(13.5))
                            .color(INK_PRIMARY),
                    );
                    let shut_resp = crimson_slider_u32(
                        ui,
                        &mut self.shutter_draft_us,
                        shut_min_us..=shut_max_us,
                        true,
                    );

                    if poll_live_slider(
                        iso_resp.changed() || shut_resp.changed(),
                        iso_resp.dragged() || shut_resp.dragged(),
                        &mut self.exp_last_sent,
                        &mut self.exp_pending,
                        Duration::from_millis(33),
                    ) {
                        let iso = self.iso_draft.clamp(iso_min, iso_max);
                        let shut_us = self.shutter_draft_us.clamp(shut_min_us, shut_max_us);
                        self.ctrl.send_command(CameraCommand::SetManualExposure {
                            iso,
                            exposure_time_ns: (shut_us as u64) * 1000,
                        });
                    }
                }
            });
        }

        flush_divider(ui);

        collapsible_section_header(ui, IconKind::Layers, "White Balance", &mut self.sec_wb_open);
        if self.sec_wb_open {
            accordion_body(ui, |ui| {
                let row_gap = ui.spacing().item_spacing.x;
                let supports_awb_lock = active_lens.map(|l| l.supports_awb_lock).unwrap_or(true);
                let wb_rows: [&[(WhiteBalanceMode, &str)]; 2] = [
                    &[
                        (WhiteBalanceMode::Auto, "WB Auto"),
                        (WhiteBalanceMode::Daylight, "Daylight"),
                        (WhiteBalanceMode::Cloudy, "Cloudy"),
                    ],
                    &[
                        (WhiteBalanceMode::Incandescent, "Tungsten"),
                        (WhiteBalanceMode::Fluorescent, "Fluores."),
                        (WhiteBalanceMode::Shade, "Shade"),
                    ],
                ];
                for row in wb_rows {
                    ui.horizontal(|ui| {
                        let wb_w = ((ui.available_width() - row_gap * 2.0) / 3.0).floor().max(64.0);
                        for &(mode, label) in row {
                            let sel = state.white_balance_mode == mode;
                            if icon_pill_button(
                                ui,
                                None,
                                label,
                                if sel { ACCENT } else { CTRL_BG },
                                if sel { Color32::WHITE } else { INK_PRIMARY },
                                if sel { ACCENT_BRIGHT } else { HAIRLINE },
                                Vec2::new(wb_w, 34.0),
                            )
                            .clicked()
                            {
                                self.wb_last_sent = None;
                                self.wb_pending = false;
                                self.ctrl.send_command(CameraCommand::SetWhiteBalance {
                                    mode,
                                    kelvin: Some(state.manual_kelvin),
                                });
                            }
                        }
                    });
                }

                ui.horizontal(|ui| {
                    let wb_w = ((ui.available_width() - row_gap * 2.0) / 3.0).floor().max(64.0);
                    let manual_sel = state.white_balance_mode == WhiteBalanceMode::ManualKelvin;
                    if icon_pill_button(
                        ui,
                        None,
                        "Manual K",
                        if manual_sel { ACCENT } else { CTRL_BG },
                        if manual_sel { Color32::WHITE } else { INK_PRIMARY },
                        if manual_sel { ACCENT_BRIGHT } else { HAIRLINE },
                        Vec2::new(wb_w, 34.0),
                    )
                    .clicked()
                    {
                        self.wb_last_sent = None;
                        self.wb_pending = false;
                        self.wb_draft_kelvin = state.manual_kelvin.clamp(2500, 9000);
                        self.ctrl.send_command(CameraCommand::SetWhiteBalance {
                            mode: WhiteBalanceMode::ManualKelvin,
                            kelvin: Some(self.wb_draft_kelvin),
                        });
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let lock_ok =
                            state.white_balance_mode == WhiteBalanceMode::Auto && supports_awb_lock;
                        ui.add_enabled_ui(lock_ok, |ui| {
                            let mut awb_lock =
                                state.awb_lock && state.white_balance_mode == WhiteBalanceMode::Auto;
                            if toggle_switch(ui, &mut awb_lock).changed() {
                                self.ctrl
                                    .send_command(CameraCommand::SetAwbLock { locked: awb_lock });
                            }
                        });
                        ui.label(
                            RichText::new("AWB Lock")
                                .font(FontId::proportional(14.0))
                                .color(if lock_ok { INK_SECONDARY } else { INK_MUTED }),
                        );
                    });
                });

                if state.white_balance_mode == WhiteBalanceMode::ManualKelvin {
                    if !self.wb_pending && self.wb_last_sent.is_none() {
                        self.wb_draft_kelvin = state.manual_kelvin.clamp(2500, 9000);
                    }
                    ui.label(
                        RichText::new(format!("Color Temp: {} K", self.wb_draft_kelvin))
                            .font(FontId::monospace(13.5))
                            .color(INK_PRIMARY),
                    );
                    let wb_resp =
                        crimson_slider_u32(ui, &mut self.wb_draft_kelvin, 2500..=9000, false);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Cool (2500K)")
                                .font(FontId::proportional(13.0))
                                .color(INK_MUTED),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new("Warm (9000K)")
                                    .font(FontId::proportional(13.0))
                                    .color(INK_MUTED),
                            );
                        });
                    });
                    if poll_live_slider(
                        wb_resp.changed(),
                        wb_resp.dragged(),
                        &mut self.wb_last_sent,
                        &mut self.wb_pending,
                        Duration::from_millis(33),
                    ) {
                        let k = self.wb_draft_kelvin.clamp(2500, 9000);
                        self.ctrl.send_command(CameraCommand::SetWhiteBalance {
                            mode: WhiteBalanceMode::ManualKelvin,
                            kelvin: Some(k),
                        });
                    }
                }
            });
        }
        flush_divider(ui);
    }

    fn ui_settings_vcam_audio(
        &mut self,
        ui: &mut Ui,
        state: &freecam_protocol::camera::ActiveCameraState,
        vcam_active: bool,
        vcam_error: Option<&str>,
    ) {
        collapsible_section_header(
            ui,
            IconKind::Camera,
            "Virtual Camera",
            &mut self.sec_vcam_open,
        );
        if self.sec_vcam_open {
            accordion_body(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Enable PirateCam")
                            .font(FontId::proportional(14.5))
                            .color(INK_PRIMARY),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let mut enabled = self.ctrl.vcam_enabled.load(Ordering::Relaxed);
                        if toggle_switch(ui, &mut enabled).changed() {
                            self.ctrl.vcam_enabled.store(enabled, Ordering::Relaxed);
                        }
                    });
                });

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Mirror VCam (Horizontal)")
                            .font(FontId::proportional(14.0))
                            .color(INK_PRIMARY),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let mut mh = self.ctrl.vcam_mirror_h.load(Ordering::Relaxed);
                        if toggle_switch(ui, &mut mh).changed() {
                            self.ctrl.vcam_mirror_h.store(mh, Ordering::Relaxed);
                            self.ctrl.sync_vcam_flags();
                        }
                    });
                });

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Flip VCam (Vertical)")
                            .font(FontId::proportional(14.0))
                            .color(INK_PRIMARY),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let mut fv = self.ctrl.vcam_flip_v.load(Ordering::Relaxed);
                        if toggle_switch(ui, &mut fv).changed() {
                            self.ctrl.vcam_flip_v.store(fv, Ordering::Relaxed);
                            self.ctrl.sync_vcam_flags();
                        }
                    });
                });

                if self.tray.is_some() {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Close (X) Minimizes to Tray")
                                .font(FontId::proportional(14.0))
                                .color(INK_PRIMARY),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            toggle_switch(ui, &mut self.close_to_tray);
                        });
                    });
                }

                ui.label(
                    RichText::new(if vcam_active {
                        "Virtual camera output active"
                    } else {
                        "Standby"
                    })
                    .font(FontId::proportional(14.0))
                    .color(if vcam_active { LED_GREEN } else { INK_MUTED }),
                );
                if let Some(err) = vcam_error {
                    ui.label(
                        RichText::new(err)
                            .font(FontId::proportional(13.5))
                            .color(LED_RED),
                    );
                }

                let (reg_ok, ref reg_msg) = self.vcam_registered;
                Frame::NONE
                    .fill(WELL_BG)
                    .corner_radius(CornerRadius::same(5))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(
                            RichText::new(reg_msg)
                                .font(FontId::monospace(12.5))
                                .color(if reg_ok { LED_GREEN } else { LED_AMBER }),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Note: Discord mirrors only your local self-preview.")
                                .font(FontId::proportional(12.5))
                                .color(INK_MUTED),
                        );
                    });

                let row_gap = ui.spacing().item_spacing.x;
                let half_w = ((ui.available_width() - row_gap) * 0.5).floor().max(110.0);
                ui.horizontal(|ui| {
                    if icon_pill_button(
                        ui,
                        None,
                        "Register / Repair VCam",
                        ACCENT,
                        Color32::WHITE,
                        ACCENT_BRIGHT,
                        Vec2::new((half_w + 24.0).min(ui.available_width() - 88.0), 34.0),
                    )
                    .clicked()
                    {
                        match crate::tray::register_vcam_elevated() {
                            Ok(()) => {
                                self.vcam_registered = crate::tray::check_vcam_registration();
                                self.set_notice("Virtual Camera registered (restart OBS/Discord if open)");
                            }
                            Err(e) => self.set_notice(e),
                        }
                    }
                    if icon_pill_button(
                        ui,
                        None,
                        "Refresh",
                        CTRL_BG,
                        INK_PRIMARY,
                        HAIRLINE,
                        Vec2::new(ui.available_width().max(64.0), 34.0),
                    )
                    .clicked()
                    {
                        self.vcam_registered = crate::tray::check_vcam_registration();
                    }
                });
            });
        }

        flush_divider(ui);

        collapsible_section_header(ui, IconKind::Mic, "Audio Output", &mut self.sec_audio_open);
        if self.sec_audio_open {
            accordion_body(ui, |ui| {
                // Phone Microphone toggle (merged cleanly from old middle column)
                Frame::NONE
                    .fill(WELL_BG)
                    .corner_radius(CornerRadius::same(5))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Phone Microphone")
                                    .font(FontId::proportional(14.5))
                                    .color(INK_PRIMARY),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let mut mic_on = state.audio_enabled;
                                if toggle_switch(ui, &mut mic_on).changed() {
                                    self.opt_audio = mic_on;
                                    self.ctrl
                                        .send_command(CameraCommand::SetAudioEnabled { enabled: mic_on });
                                }
                            });
                        });
                    });

                let (devices, active_dev) = {
                    let eng = self.ctrl.audio.lock();
                    (
                        eng.available_devices().to_vec(),
                        eng.active_device_name().to_string(),
                    )
                };

                ui.label(
                    RichText::new("Output device")
                        .font(FontId::proportional(14.0))
                        .color(INK_SECONDARY),
                );
                egui::ComboBox::from_id_salt("settings_audio_output_combo")
                    .truncate()
                    .selected_text(&active_dev)
                    .height(34.0)
                    .width(ui.available_width())
                    .show_ui(ui, |ui| {
                        for dev in &devices {
                            if ui.selectable_label(dev == &active_dev, dev).clicked() {
                                let _ = self.ctrl.audio.lock().select_device(Some(dev));
                            }
                        }
                    });

                if icon_pill_button(
                    ui,
                    None,
                    "Refresh Audio",
                    CTRL_BG,
                    INK_PRIMARY,
                    HAIRLINE,
                    Vec2::new(ui.available_width(), 34.0),
                )
                .clicked()
                {
                    self.ctrl.audio.lock().refresh_devices();
                }

                ui.label(
                    RichText::new(format!("Gain: {:.0}%", self.audio_gain * 100.0))
                        .font(FontId::proportional(14.0))
                        .color(INK_SECONDARY),
                );
                if crimson_slider_f32(ui, &mut self.audio_gain, 0.0..=2.0, false).changed() {
                    self.ctrl.audio.lock().set_gain(self.audio_gain);
                }
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Mute Local Output")
                            .font(FontId::proportional(14.5))
                            .color(INK_PRIMARY),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if toggle_switch(ui, &mut self.audio_muted).changed() {
                            self.ctrl.audio.lock().set_muted(self.audio_muted);
                        }
                    });
                });
            });
        }
        flush_divider(ui);
    }
}

fn configure_piratecam_theme(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();

    style.text_styles.insert(TextStyle::Heading, FontId::new(16.0, FontFamily::Proportional));
    style.text_styles.insert(TextStyle::Body, FontId::new(14.5, FontFamily::Proportional));
    style.text_styles.insert(TextStyle::Button, FontId::new(14.5, FontFamily::Proportional));
    style.text_styles.insert(TextStyle::Monospace, FontId::new(13.5, FontFamily::Monospace));
    style.text_styles.insert(TextStyle::Small, FontId::new(13.0, FontFamily::Proportional));

    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(12.0, 6.0);
    style.spacing.interact_size = Vec2::new(40.0, 34.0);

    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = PANEL_BG;
    visuals.panel_fill = CANVAS_BG;
    visuals.extreme_bg_color = WELL_BG;
    visuals.override_text_color = Some(INK_PRIMARY);
    visuals.window_stroke = Stroke::new(1.0_f32, Color32::from_rgb(36, 36, 44));
    visuals.window_corner_radius = CornerRadius::same(8);

    visuals.widgets.noninteractive.bg_fill = PANEL_BG;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, INK_PRIMARY);
    visuals.widgets.noninteractive.bg_stroke = Stroke::NONE;

    visuals.widgets.inactive.bg_fill = CTRL_BG;
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, INK_PRIMARY);
    visuals.widgets.inactive.bg_stroke = Stroke::NONE;
    visuals.widgets.inactive.corner_radius = CornerRadius::same(5);

    visuals.widgets.hovered.bg_fill = crate::ui_widgets::CTRL_HOVER;
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, INK_PRIMARY);
    visuals.widgets.hovered.bg_stroke = Stroke::NONE;
    visuals.widgets.hovered.corner_radius = CornerRadius::same(5);

    visuals.widgets.active.bg_fill = ACCENT;
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.active.bg_stroke = Stroke::NONE;
    visuals.widgets.active.corner_radius = CornerRadius::same(5);

    visuals.selection.bg_fill = ACCENT;
    visuals.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);

    style.visuals = visuals;
    ctx.set_style(style);
}

fn flush_divider(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    let y = rect.top().round();
    ui.painter().rect_filled(
        Rect::from_min_max(Pos2::new(rect.left(), y), Pos2::new(rect.right(), y + 1.0)),
        CornerRadius::ZERO,
        HAIRLINE,
    );
}

fn accordion_body(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui)) {
    let w = ui.available_width();
    Frame::NONE
        .inner_margin(Margin {
            left: 0,
            right: 0,
            top: 8,
            bottom: 14,
        })
        .show(ui, |ui| {
            ui.set_min_width(w);
            ui.set_max_width(w);
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 10.0);
            add_contents(ui);
        });
}

fn soft_divider(ui: &mut Ui) {
    ui.add_space(4.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    let y = rect.top().round();
    ui.painter().rect_filled(
        Rect::from_min_max(Pos2::new(rect.left(), y), Pos2::new(rect.right(), y + 1.0)),
        CornerRadius::ZERO,
        HAIRLINE,
    );
    ui.add_space(4.0);
}

fn compact_text_input(ui: &mut Ui, value: &mut String, width: f32, password: bool) -> egui::Response {
    ui.add_sized(
        Vec2::new(width, 34.0),
        egui::TextEdit::singleline(value)
            .password(password)
            .desired_width(width)
            .min_size(Vec2::new(width, 34.0))
            .vertical_align(Align::Center)
            .margin(Margin::symmetric(10, 6)),
    )
}

fn aligned_form_row(ui: &mut Ui, label: &str, label_w: f32, add_field: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(
            Vec2::new(label_w, 34.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_min_size(Vec2::new(label_w, 34.0));
                ui.label(
                    RichText::new(label)
                        .font(FontId::proportional(14.5))
                        .color(INK_SECONDARY),
                );
            },
        );
        add_field(ui);
    });
}

fn connect_mode_btn(
    ui: &mut Ui,
    current: &mut ConnectModeTab,
    target: ConnectModeTab,
    label: &str,
    width: f32,
) {
    let selected = *current == target;
    let fill = if selected { ACCENT } else { CTRL_BG };
    let ink = if selected { Color32::WHITE } else { INK_PRIMARY };
    let border = if selected { ACCENT_BRIGHT } else { HAIRLINE };
    if icon_pill_button(ui, None, label, fill, ink, border, Vec2::new(width, 34.0)).clicked() {
        *current = target;
    }
}

fn format_shutter_ns(ns: u64) -> String {
    if ns == 0 {
        return "Auto".into();
    }
    let denom = (1_000_000_000u64 / ns).max(1);
    if denom >= 2 {
        format!("1/{denom}s")
    } else {
        format!("{:.2}s", (ns as f64) / 1_000_000_000.0)
    }
}

#[cfg(test)]
mod layout_tests {
    use super::{centered_video_rect, display_norm_to_sensor_norm};
    use crate::video_decoder::{apply_white_balance_rgba, kelvin_wb_gains};
    use egui::{Pos2, Rect, Vec2};

    #[test]
    fn test_camera_rect_always_centered_across_aspect_ratios() {
        let viewports = [
            Rect::from_min_size(Pos2::new(4.0, 44.0), Vec2::new(680.0, 800.0)), // tall
            Rect::from_min_size(Pos2::new(4.0, 44.0), Vec2::new(1500.0, 600.0)), // ultrawide
            Rect::from_min_size(Pos2::new(4.0, 44.0), Vec2::new(920.0, 640.0)), // standard
        ];
        let textures = [Vec2::new(1280.0, 720.0), Vec2::new(720.0, 1280.0)];

        for vp in viewports {
            for tex in textures {
                let r = centered_video_rect(vp, tex);
                assert!((r.center().x - vp.center().x).abs() < 0.01);
                assert!((r.center().y - vp.center().y).abs() < 0.01);
                let expected_aspect = tex.x / tex.y;
                let got_aspect = r.width() / r.height();
                assert!((got_aspect - expected_aspect).abs() < 0.01);
                assert!(r.left() >= vp.left() - 0.01 && r.right() <= vp.right() + 0.01);
                assert!(r.top() >= vp.top() - 0.01 && r.bottom() <= vp.bottom() + 0.01);
            }
        }
    }

    #[test]
    fn test_tap_to_focus_inverts_rotation_and_mirror() {
        let (x, y) = display_norm_to_sensor_norm(0.2, 0.3, 0, true, false);
        assert!((x - 0.8).abs() < 1e-4 && (y - 0.3).abs() < 1e-4);
        let (x, y) = display_norm_to_sensor_norm(0.2, 0.3, 180, false, false);
        assert!((x - 0.8).abs() < 1e-4 && (y - 0.7).abs() < 1e-4);
        let (x, y) = display_norm_to_sensor_norm(0.2, 0.3, 90, false, false);
        assert!((x - 0.3).abs() < 1e-4 && (y - 0.8).abs() < 1e-4);
    }

    #[test]
    fn test_kelvin_wb_cool_neutral_warm_and_luma_preserving() {
        let (r55, g55, b55) = kelvin_wb_gains(5500);
        assert!((r55 - 1.0).abs() < 1e-4 && (g55 - 1.0).abs() < 1e-4 && (b55 - 1.0).abs() < 1e-4);

        let (r25, _, b25) = kelvin_wb_gains(2500);
        assert!(r25 < b25, "2500K tungsten WB must cool image (R < B), got R={r25} B={b25}");

        let (r90, _, b90) = kelvin_wb_gains(9000);
        assert!(r90 > b90, "9000K shade WB must warm image (R > B), got R={r90} B={b90}");

        let mut px_cool = [128u8, 128, 128, 255];
        apply_white_balance_rgba(&mut px_cool, 2500);
        assert!(px_cool[0] < px_cool[2] && px_cool[3] == 255);

        let mut px_warm = [128u8, 128, 128, 255];
        apply_white_balance_rgba(&mut px_warm, 9000);
        assert!(px_warm[0] > px_warm[2] && px_warm[3] == 255);
    }

    #[test]
    fn live_slider_throttles_continuously_while_dragging() {
        use super::poll_live_slider;
        use std::time::Duration;

        let mut last_sent = None;
        let mut pending = false;
        let mut sent_count = 0usize;

        // First change while dragging sends immediately (instant visual feedback!)
        assert!(poll_live_slider(true, true, &mut last_sent, &mut pending, Duration::from_millis(33)));
        sent_count += 1;

        // Back-to-back drags within 10ms should throttle instead of permanently resetting a debounce timer
        for _ in 0..5 {
            assert!(!poll_live_slider(true, true, &mut last_sent, &mut pending, Duration::from_millis(33)));
        }
        assert!(pending);

        // Once 35ms passes during continuous dragging, it MUST emit even though dragged==true!
        std::thread::sleep(Duration::from_millis(38));
        assert!(poll_live_slider(true, true, &mut last_sent, &mut pending, Duration::from_millis(33)));
        sent_count += 1;
        assert_eq!(sent_count, 2);

        // A final change followed by mouse release MUST flush immediately
        assert!(!poll_live_slider(true, true, &mut last_sent, &mut pending, Duration::from_millis(33)));
        assert!(poll_live_slider(false, false, &mut last_sent, &mut pending, Duration::from_millis(33)));
        assert!(!pending);
    }
}
