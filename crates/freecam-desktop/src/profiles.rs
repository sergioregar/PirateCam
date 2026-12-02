//! Persistent named configuration profiles for PirateCam Desktop.
//!
//! Each profile captures Camera, Optics, and Output settings cleanly as JSON in
//! `%APPDATA%\PirateCam\profiles.json`, supports marking one profile as `Main` (Default)
//! for auto-load on connect, tracks unsaved diffs, and non-destructively adapts
//! unsupported settings when connecting to a different Android phone.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use freecam_protocol::camera::{
    ActiveCameraState, CameraCommand, CameraLensInfo, DeviceCapabilities, ExposureMode, FocusMode,
    StabilizationMode, VideoCodec, WhiteBalanceMode,
};

use crate::session::recommended_bitrate_kbps;
use crate::ui_widgets::format_with_commas;
use crate::video_decoder::PcCodecSupport;

static PROFILE_ID_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileCameraSettings {
    pub camera_id: String,
    pub physical_id: Option<String>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: VideoCodec,
    pub bitrate_kbps: u32,
    pub manual_bitrate: bool,
    pub stabilization: StabilizationMode,
    pub hdr_enabled: bool,
    pub rotation_deg: u16,
    pub mirror_horizontal: bool,
    pub mirror_vertical: bool,
    pub zoom_ratio: f32,
    pub torch_enabled: bool,
    pub torch_strength: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileOpticsSettings {
    pub focus_mode: FocusMode,
    pub manual_focus_diopters: f32,
    pub exposure_mode: ExposureMode,
    pub ae_lock: bool,
    pub ev_compensation: i32,
    pub manual_iso: u32,
    pub manual_exposure_ns: u64,
    pub white_balance_mode: WhiteBalanceMode,
    pub awb_lock: bool,
    pub manual_kelvin: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileOutputSettings {
    pub vcam_enabled: bool,
    pub vcam_mirror_h: bool,
    pub vcam_flip_v: bool,
    pub audio_enabled: bool,
    pub audio_device: Option<String>,
    pub audio_gain: f32,
    pub audio_muted: bool,
    pub show_preview: bool,
    pub show_grid: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileSettings {
    pub camera: ProfileCameraSettings,
    pub optics: ProfileOpticsSettings,
    pub output: ProfileOutputSettings,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraProfile {
    pub id: String,
    pub name: String,
    pub is_main: bool,
    pub settings: ProfileSettings,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileStore {
    pub version: u32,
    pub profiles: Vec<CameraProfile>,
    pub last_active_id: Option<String>,
}

impl Default for ProfileStore {
    fn default() -> Self {
        Self {
            version: 1,
            profiles: Vec::new(),
            last_active_id: None,
        }
    }
}

pub fn default_profiles_path() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return PathBuf::from(appdata)
                .join("PirateCam")
                .join("profiles.json");
        }
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("."))
            .join("profiles.json")
    }
    #[cfg(not(windows))]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join(".config")
                .join("piratecam")
                .join("profiles.json");
        }
        PathBuf::from("profiles.json")
    }
}

pub fn validate_profile_name(
    raw: &str,
    existing: &[CameraProfile],
    exclude_id: Option<&str>,
) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Profile name cannot be empty.".into());
    }
    if trimmed.chars().count() > 40 {
        return Err("Profile name must be 40 characters or fewer.".into());
    }
    let lower = trimmed.to_lowercase();
    if existing.iter().any(|p| {
        exclude_id.map_or(true, |ex| p.id != ex) && p.name.trim().to_lowercase() == lower
    }) {
        return Err(format!("A profile named \"{trimmed}\" already exists."));
    }
    Ok(trimmed.to_string())
}

fn generate_profile_id() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = PROFILE_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("prof_{ms}_{seq}")
}

impl ProfileStore {
    pub fn load_from_path(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn load_default() -> Self {
        Self::load_from_path(&default_profiles_path())
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create profiles directory: {e}"))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Failed to serialize profiles: {e}"))?;
        let tmp_path = path.with_extension("json.tmp");
        std::fs::write(&tmp_path, json.as_bytes())
            .map_err(|e| format!("Failed to write temp profiles file: {e}"))?;
        if std::fs::rename(&tmp_path, path).is_err() {
            std::fs::copy(&tmp_path, path)
                .map_err(|e| format!("Failed to write profiles file: {e}"))?;
            let _ = std::fs::remove_file(&tmp_path);
        }
        Ok(())
    }

    pub fn save_default(&self) -> Result<(), String> {
        self.save_to_path(&default_profiles_path())
    }

    pub fn get(&self, id: &str) -> Option<&CameraProfile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    pub fn main_profile(&self) -> Option<&CameraProfile> {
        self.profiles.iter().find(|p| p.is_main)
    }

    pub fn add_profile(
        &mut self,
        name: &str,
        settings: ProfileSettings,
        set_as_main: bool,
    ) -> Result<String, String> {
        let clean_name = validate_profile_name(name, &self.profiles, None)?;
        if set_as_main {
            for p in &mut self.profiles {
                p.is_main = false;
            }
        }
        let id = generate_profile_id();
        self.profiles.push(CameraProfile {
            id: id.clone(),
            name: clean_name,
            is_main: set_as_main,
            settings,
        });
        self.last_active_id = Some(id.clone());
        Ok(id)
    }

    pub fn update_profile_settings(&mut self, id: &str, settings: ProfileSettings) -> bool {
        if let Some(p) = self.profiles.iter_mut().find(|p| p.id == id) {
            p.settings = settings;
            self.last_active_id = Some(id.to_string());
            true
        } else {
            false
        }
    }

    pub fn rename_profile(&mut self, id: &str, new_name: &str) -> Result<String, String> {
        let clean = validate_profile_name(new_name, &self.profiles, Some(id))?;
        let Some(p) = self.profiles.iter_mut().find(|p| p.id == id) else {
            return Err("Profile no longer exists.".into());
        };
        p.name = clean.clone();
        Ok(clean)
    }

    /// Toggles `is_main` on `id`; returns `Some(true)` if now Main, `Some(false)` if unset.
    pub fn toggle_main_profile(&mut self, id: &str) -> Option<bool> {
        let was_main = self.profiles.iter().find(|p| p.id == id)?.is_main;
        let next_main = !was_main;
        for p in &mut self.profiles {
            p.is_main = if p.id == id { next_main } else { false };
        }
        Some(next_main)
    }

    pub fn delete_profile(&mut self, id: &str) -> bool {
        let before = self.profiles.len();
        self.profiles.retain(|p| p.id != id);
        let removed = self.profiles.len() < before;
        if removed && self.last_active_id.as_deref() == Some(id) {
            self.last_active_id = None;
        }
        removed
    }
}

impl ProfileSettings {
    #[allow(clippy::too_many_arguments)]
    pub fn from_live(
        state: &ActiveCameraState,
        manual_bitrate_kbps: u32,
        vcam_enabled: bool,
        vcam_mirror_h: bool,
        vcam_flip_v: bool,
        audio_device: Option<String>,
        audio_gain: f32,
        audio_muted: bool,
        show_preview: bool,
        show_grid: bool,
    ) -> Self {
        Self {
            camera: ProfileCameraSettings {
                camera_id: state.camera_id.clone(),
                physical_id: state.physical_id.clone(),
                width: state.width,
                height: state.height,
                fps: state.fps,
                codec: state.codec,
                bitrate_kbps: state.bitrate_kbps,
                manual_bitrate: manual_bitrate_kbps > 0,
                stabilization: state.stabilization,
                hdr_enabled: state.hdr_enabled,
                rotation_deg: state.rotation_deg,
                mirror_horizontal: state.mirror_horizontal,
                mirror_vertical: state.mirror_vertical,
                zoom_ratio: state.zoom_ratio,
                torch_enabled: state.torch_enabled,
                torch_strength: state.torch_strength,
            },
            optics: ProfileOpticsSettings {
                focus_mode: state.focus_mode,
                manual_focus_diopters: state.manual_focus_diopters,
                exposure_mode: state.exposure_mode,
                ae_lock: state.ae_lock,
                ev_compensation: state.ev_compensation,
                manual_iso: state.manual_iso,
                manual_exposure_ns: state.manual_exposure_ns,
                white_balance_mode: state.white_balance_mode,
                awb_lock: state.awb_lock,
                manual_kelvin: state.manual_kelvin,
            },
            output: ProfileOutputSettings {
                vcam_enabled,
                vcam_mirror_h,
                vcam_flip_v,
                audio_enabled: state.audio_enabled,
                audio_device,
                audio_gain,
                audio_muted,
                show_preview,
                show_grid,
            },
        }
    }

    pub fn camera_summary(&self) -> String {
        let lens = lens_short_label(&self.camera.camera_id, self.camera.physical_id.as_deref());
        let res = short_res_label(self.camera.width, self.camera.height);
        let codec = codec_label(self.camera.codec);
        let mbps = (self.camera.bitrate_kbps as f32) / 1000.0;
        if (mbps - mbps.round()).abs() < 0.05 {
            format!("{lens} · {res} @ {}fps · {codec} · {:.0} Mbps", self.camera.fps, mbps)
        } else {
            format!("{lens} · {res} @ {}fps · {codec} · {:.1} Mbps", self.camera.fps, mbps)
        }
    }

    pub fn optics_summary(&self) -> String {
        let focus = match self.optics.focus_mode {
            FocusMode::ContinuousVideo => "AF-C".to_string(),
            FocusMode::Auto => "AF-S".to_string(),
            FocusMode::Manual => format!("MF {:.1}D", self.optics.manual_focus_diopters),
            FocusMode::Infinity => "Infinity".to_string(),
        };
        let exp = match self.optics.exposure_mode {
            ExposureMode::Auto => {
                if self.optics.ev_compensation == 0 {
                    "Auto AE (0 EV)".to_string()
                } else {
                    format!("Auto AE ({:+} steps)", self.optics.ev_compensation)
                }
            }
            ExposureMode::Manual => format!("ISO {}", self.optics.manual_iso),
        };
        let wb = wb_short_label(self.optics.white_balance_mode, self.optics.manual_kelvin);
        format!("{focus} · {exp} · WB {wb} · {:.1}×", self.camera.zoom_ratio)
    }

    pub fn output_summary(&self) -> String {
        let vcam = if self.output.vcam_enabled { "Virtual Camera On" } else { "Virtual Camera Off" };
        let mir = if self.output.vcam_mirror_h { "Mirror H On" } else { "Mirror H Off" };
        let mic = if self.output.audio_enabled { "Phone Mic On" } else { "Phone Mic Off" };
        format!("{vcam} · {mir} · {mic}")
    }
}

impl CameraProfile {
    pub fn compact_summary(&self) -> String {
        let c = &self.settings.camera;
        let o = &self.settings.optics;
        let out = &self.settings.output;
        let res = format!("{}{}p{}", short_res_compact(c.width, c.height), "", c.fps);
        let codec = codec_label(c.codec);
        let focus = match o.focus_mode {
            FocusMode::ContinuousVideo => "AF-C",
            FocusMode::Auto => "AF-S",
            FocusMode::Manual => "MF",
            FocusMode::Infinity => "Inf",
        };
        let mut extras = Vec::new();
        if c.mirror_horizontal || out.vcam_mirror_h {
            extras.push("Flip H");
        }
        if c.rotation_deg % 360 != 0 {
            extras.push("Rot");
        }
        extras.push(if out.vcam_enabled { "VCam On" } else { "VCam Off" });
        format!("{res} · {codec} · {focus} · {}", extras.join(" · "))
    }
}

fn lens_short_label(cam_id: &str, phys_id: Option<&str>) -> String {
    match (cam_id, phys_id) {
        ("1", _) => "Front Cam".into(),
        (id, Some(p)) => format!("Cam {id}.{p}"),
        ("0", None) => "Main Wide".into(),
        (id, None) => format!("Cam {id}"),
    }
}

fn short_res_label(w: u32, h: u32) -> String {
    match (w, h) {
        (3840, 2160) | (2160, 3840) => "4K".into(),
        (1920, 1080) | (1080, 1920) => "1080p".into(),
        (1280, 720) | (720, 1280) => "720p".into(),
        _ => format!("{w}×{h}"),
    }
}

fn short_res_compact(w: u32, h: u32) -> String {
    match (w.max(h), w.min(h)) {
        (3840, 2160) => "4K ".into(),
        (2560, 1440) => "1440".into(),
        (1920, 1080) => "1080".into(),
        (1280, 720) => "720".into(),
        (640, 480) => "480".into(),
        _ => format!("{w}×{h}@"),
    }
}

fn codec_label(c: VideoCodec) -> &'static str {
    match c {
        VideoCodec::H264 => "H.264",
        VideoCodec::H265 => "HEVC",
        VideoCodec::Mjpeg => "MJPEG",
    }
}

fn wb_short_label(mode: WhiteBalanceMode, kelvin: u32) -> String {
    match mode {
        WhiteBalanceMode::Auto => "Auto".into(),
        WhiteBalanceMode::Daylight => "Daylight".into(),
        WhiteBalanceMode::Cloudy => "Cloudy".into(),
        WhiteBalanceMode::Incandescent => "Tungsten".into(),
        WhiteBalanceMode::Fluorescent => "Fluores.".into(),
        WhiteBalanceMode::Shade => "Shade".into(),
        WhiteBalanceMode::ManualKelvin => format!("{kelvin}K"),
    }
}

fn focus_short_label(mode: FocusMode, diopters: f32) -> String {
    match mode {
        FocusMode::ContinuousVideo => "AF-C".into(),
        FocusMode::Auto => "AF-S".into(),
        FocusMode::Manual => format!("Manual ({diopters:.1}D)"),
        FocusMode::Infinity => "Infinity".into(),
    }
}

fn stab_label(mode: StabilizationMode) -> &'static str {
    match mode {
        StabilizationMode::Off => "Off",
        StabilizationMode::Optical => "OIS",
        StabilizationMode::Electronic => "EIS",
        StabilizationMode::Hybrid => "Hybrid",
    }
}

fn bool_word(v: bool) -> &'static str {
    if v { "On" } else { "Off" }
}

pub fn diff_profile_settings(base: &ProfileSettings, cur: &ProfileSettings) -> Vec<String> {
    let mut diffs = Vec::new();
    let bc = &base.camera;
    let cc = &cur.camera;
    if (bc.camera_id != cc.camera_id) || (bc.physical_id != cc.physical_id) {
        diffs.push(format!(
            "Camera Lens: {} → {}",
            lens_short_label(&bc.camera_id, bc.physical_id.as_deref()),
            lens_short_label(&cc.camera_id, cc.physical_id.as_deref())
        ));
    }
    if (bc.width, bc.height) != (cc.width, cc.height) {
        diffs.push(format!(
            "Resolution: {}×{} → {}×{}",
            bc.width, bc.height, cc.width, cc.height
        ));
    }
    if bc.fps != cc.fps {
        diffs.push(format!("Camera FPS: {} fps → {} fps", bc.fps, cc.fps));
    }
    if bc.codec != cc.codec {
        diffs.push(format!(
            "Codec: {} → {}",
            codec_label(bc.codec),
            codec_label(cc.codec)
        ));
    }
    if bc.bitrate_kbps != cc.bitrate_kbps {
        diffs.push(format!(
            "Bitrate: {} → {} kbps",
            format_with_commas(bc.bitrate_kbps),
            format_with_commas(cc.bitrate_kbps)
        ));
    }
    if bc.stabilization != cc.stabilization {
        diffs.push(format!(
            "Stabilization: {} → {}",
            stab_label(bc.stabilization),
            stab_label(cc.stabilization)
        ));
    }
    if bc.hdr_enabled != cc.hdr_enabled {
        diffs.push(format!(
            "HDR 10-bit: {} → {}",
            bool_word(bc.hdr_enabled),
            bool_word(cc.hdr_enabled)
        ));
    }
    if (bc.rotation_deg % 360) != (cc.rotation_deg % 360)
        || bc.mirror_horizontal != cc.mirror_horizontal
        || bc.mirror_vertical != cc.mirror_vertical
    {
        diffs.push(format!(
            "Framing: Rot {}° / Flip {}/{} → Rot {}° / Flip {}/{}",
            bc.rotation_deg % 360,
            bool_word(bc.mirror_horizontal),
            bool_word(bc.mirror_vertical),
            cc.rotation_deg % 360,
            bool_word(cc.mirror_horizontal),
            bool_word(cc.mirror_vertical)
        ));
    }
    if (bc.zoom_ratio - cc.zoom_ratio).abs() > 0.05 {
        diffs.push(format!("Zoom: {:.1}× → {:.1}×", bc.zoom_ratio, cc.zoom_ratio));
    }
    if bc.torch_enabled != cc.torch_enabled
        || (cc.torch_enabled && bc.torch_strength != cc.torch_strength)
    {
        diffs.push(format!(
            "Flash Torch: {} → {}",
            bool_word(bc.torch_enabled),
            bool_word(cc.torch_enabled)
        ));
    }

    let bo = &base.optics;
    let co = &cur.optics;
    if bo.focus_mode != co.focus_mode {
        diffs.push(format!(
            "Focus Mode: {} → {}",
            focus_short_label(bo.focus_mode, bo.manual_focus_diopters),
            focus_short_label(co.focus_mode, co.manual_focus_diopters)
        ));
    } else if co.focus_mode == FocusMode::Manual
        && (bo.manual_focus_diopters - co.manual_focus_diopters).abs() > 0.05
    {
        diffs.push(format!(
            "Manual Focus: {:.1}D → {:.1}D",
            bo.manual_focus_diopters, co.manual_focus_diopters
        ));
    }

    if bo.exposure_mode != co.exposure_mode {
        diffs.push(format!("Exposure: {:?} → {:?}", bo.exposure_mode, co.exposure_mode));
    } else if co.exposure_mode == ExposureMode::Auto {
        if bo.ev_compensation != co.ev_compensation {
            diffs.push(format!(
                "EV Compensation: {:+} → {:+}",
                bo.ev_compensation, co.ev_compensation
            ));
        }
        if bo.ae_lock != co.ae_lock {
            diffs.push(format!(
                "AE Lock: {} → {}",
                bool_word(bo.ae_lock),
                bool_word(co.ae_lock)
            ));
        }
    } else if bo.manual_iso != co.manual_iso || bo.manual_exposure_ns != co.manual_exposure_ns {
        diffs.push(format!(
            "Manual Exposure: ISO {} → ISO {}",
            bo.manual_iso, co.manual_iso
        ));
    }

    if bo.white_balance_mode != co.white_balance_mode {
        diffs.push(format!(
            "White Balance: {} → {}",
            wb_short_label(bo.white_balance_mode, bo.manual_kelvin),
            wb_short_label(co.white_balance_mode, co.manual_kelvin)
        ));
    } else if co.white_balance_mode == WhiteBalanceMode::ManualKelvin
        && bo.manual_kelvin != co.manual_kelvin
    {
        diffs.push(format!(
            "White Balance: {}K → {}K",
            bo.manual_kelvin, co.manual_kelvin
        ));
    } else if co.white_balance_mode == WhiteBalanceMode::Auto && bo.awb_lock != co.awb_lock {
        diffs.push(format!(
            "AWB Lock: {} → {}",
            bool_word(bo.awb_lock),
            bool_word(co.awb_lock)
        ));
    }

    let bout = &base.output;
    let cout = &cur.output;
    if bout.vcam_enabled != cout.vcam_enabled {
        diffs.push(format!(
            "Virtual Camera: {} → {}",
            bool_word(bout.vcam_enabled),
            bool_word(cout.vcam_enabled)
        ));
    }
    if bout.vcam_mirror_h != cout.vcam_mirror_h {
        diffs.push(format!(
            "Mirror VCam H: {} → {}",
            bool_word(bout.vcam_mirror_h),
            bool_word(cout.vcam_mirror_h)
        ));
    }
    if bout.vcam_flip_v != cout.vcam_flip_v {
        diffs.push(format!(
            "Flip VCam V: {} → {}",
            bool_word(bout.vcam_flip_v),
            bool_word(cout.vcam_flip_v)
        ));
    }
    if bout.audio_enabled != cout.audio_enabled {
        diffs.push(format!(
            "Phone Microphone: {} → {}",
            bool_word(bout.audio_enabled),
            bool_word(cout.audio_enabled)
        ));
    }
    if bout.audio_device != cout.audio_device {
        diffs.push("Audio Output Device changed".into());
    }
    if (bout.audio_gain - cout.audio_gain).abs() > 0.02 || bout.audio_muted != cout.audio_muted {
        diffs.push(format!(
            "Local Audio: {:.0}% ({}) → {:.0}% ({})",
            bout.audio_gain * 100.0,
            if bout.audio_muted { "Muted" } else { "Live" },
            cout.audio_gain * 100.0,
            if cout.audio_muted { "Muted" } else { "Live" }
        ));
    }
    if bout.show_preview != cout.show_preview || bout.show_grid != cout.show_grid {
        diffs.push(format!(
            "Preview / Grid: {}/{} → {}/{}",
            bool_word(bout.show_preview),
            bool_word(bout.show_grid),
            bool_word(cout.show_preview),
            bool_word(cout.show_grid)
        ));
    }

    diffs
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProfileAdjustment {
    pub field: String,
    pub transition: String,
    pub reason: String,
    pub adapted: bool,
}

#[derive(Debug, Clone)]
pub struct AdaptedProfilePlan {
    pub profile_name: String,
    pub device_name: String,
    pub effective: ProfileSettings,
    pub adjustments: Vec<ProfileAdjustment>,
    pub commands: Vec<CameraCommand>,
}

fn select_matching_lens<'a>(
    cameras: &'a [CameraLensInfo],
    camera_id: &str,
    physical_id: Option<&str>,
) -> Option<(&'a CameraLensInfo, bool)> {
    if let Some(exact) = cameras
        .iter()
        .find(|l| l.camera_id == camera_id && l.physical_id.as_deref() == physical_id)
    {
        return Some((exact, false));
    }
    if let Some(same_id) = cameras.iter().find(|l| l.camera_id == camera_id) {
        return Some((same_id, physical_id.is_some()));
    }
    cameras.first().map(|fallback| (fallback, true))
}

/// Adapts `profile` non-destructively against the connected phone's capabilities.
/// The stored `CameraProfile` is never modified on disk; only `effective` is clamped.
pub fn adapt_profile_to_capabilities(
    profile: &CameraProfile,
    caps: Option<&DeviceCapabilities>,
    pc_codecs: &PcCodecSupport,
    available_audio_devices: &[String],
) -> AdaptedProfilePlan {
    let mut eff = profile.settings.clone();
    let mut adjustments = Vec::new();
    let device_name = caps
        .map(|c| c.device_name.clone())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "Connected Phone".into());

    if let Some(c) = caps {
        if let Some((lens, lens_changed)) =
            select_matching_lens(&c.cameras, &eff.camera.camera_id, eff.camera.physical_id.as_deref())
        {
            if lens_changed {
                let from_lbl = lens_short_label(
                    &eff.camera.camera_id,
                    eff.camera.physical_id.as_deref(),
                );
                eff.camera.camera_id = lens.camera_id.clone();
                eff.camera.physical_id = lens.physical_id.clone();
                adjustments.push(ProfileAdjustment {
                    field: "Lens".into(),
                    transition: format!("{from_lbl} → {}", lens.label),
                    reason: "Lens unavailable on phone".into(),
                    adapted: true,
                });
            }

            let orig_w = eff.camera.width;
            let orig_h = eff.camera.height;
            let orig_fps = eff.camera.fps;
            let (cw, ch) = lens.clamp_resolution(orig_w, orig_h);
            if (cw, ch) != (orig_w, orig_h) {
                eff.camera.width = cw;
                eff.camera.height = ch;
                adjustments.push(ProfileAdjustment {
                    field: "Resolution".into(),
                    transition: format!("{orig_w}×{orig_h} → {cw}×{ch}"),
                    reason: "Max supported by lens".into(),
                    adapted: true,
                });
            }

            let max_fps = lens
                .max_fps_for_resolution(eff.camera.width, eff.camera.height)
                .unwrap_or_else(|| lens.max_fps_overall())
                .clamp(24, 120);
            let clamped_fps = eff.camera.fps.clamp(24, max_fps);
            if clamped_fps != orig_fps {
                eff.camera.fps = clamped_fps;
                adjustments.push(ProfileAdjustment {
                    field: "Frame Rate".into(),
                    transition: format!("{orig_fps} fps → {clamped_fps} fps"),
                    reason: "Capped to lens HW limit".into(),
                    adapted: true,
                });
            }

            if !eff.camera.manual_bitrate
                && ((cw, ch) != (orig_w, orig_h) || clamped_fps != orig_fps)
            {
                eff.camera.bitrate_kbps =
                    recommended_bitrate_kbps(eff.camera.width, eff.camera.height, eff.camera.fps);
            }

            let min_z = lens.min_zoom_ratio.max(0.5);
            let max_z = lens.max_zoom_ratio.max(min_z);
            let clamped_z = eff.camera.zoom_ratio.clamp(min_z, max_z);
            if (clamped_z - eff.camera.zoom_ratio).abs() > 0.05 {
                let old_z = eff.camera.zoom_ratio;
                eff.camera.zoom_ratio = clamped_z;
                adjustments.push(ProfileAdjustment {
                    field: "Zoom".into(),
                    transition: format!("{old_z:.1}× → {clamped_z:.1}×"),
                    reason: "Clamped to lens range".into(),
                    adapted: true,
                });
            }

            let next_stab = match eff.camera.stabilization {
                StabilizationMode::Hybrid if !(lens.supports_ois && lens.supports_eis) => {
                    if lens.supports_ois {
                        StabilizationMode::Optical
                    } else if lens.supports_eis {
                        StabilizationMode::Electronic
                    } else {
                        StabilizationMode::Off
                    }
                }
                StabilizationMode::Optical if !lens.supports_ois => {
                    if lens.supports_eis {
                        StabilizationMode::Electronic
                    } else {
                        StabilizationMode::Off
                    }
                }
                StabilizationMode::Electronic if !lens.supports_eis => {
                    if lens.supports_ois {
                        StabilizationMode::Optical
                    } else {
                        StabilizationMode::Off
                    }
                }
                other => other,
            };
            if next_stab != eff.camera.stabilization {
                let old_s = eff.camera.stabilization;
                eff.camera.stabilization = next_stab;
                adjustments.push(ProfileAdjustment {
                    field: "Stabilization".into(),
                    transition: format!("{} → {}", stab_label(old_s), stab_label(next_stab)),
                    reason: "Stabilization unsupported".into(),
                    adapted: true,
                });
            }

            if eff.camera.hdr_enabled && !lens.supports_hdr10 {
                eff.camera.hdr_enabled = false;
                adjustments.push(ProfileAdjustment {
                    field: "HDR 10-bit".into(),
                    transition: "On → Off".into(),
                    reason: "10-bit HDR unavailable".into(),
                    adapted: true,
                });
            }

            if !lens.has_flash {
                if eff.camera.torch_enabled {
                    eff.camera.torch_enabled = false;
                    adjustments.push(ProfileAdjustment {
                        field: "Flash Torch".into(),
                        transition: "On → Off".into(),
                        reason: "Selected lens has no flash".into(),
                        adapted: true,
                    });
                }
            } else {
                eff.camera.torch_strength =
                    eff.camera.torch_strength.clamp(1, lens.max_torch_strength.max(1));
            }

            if lens.min_focus_distance_diopters <= 0.01 {
                if eff.optics.focus_mode == FocusMode::Manual {
                    eff.optics.focus_mode = FocusMode::ContinuousVideo;
                    adjustments.push(ProfileAdjustment {
                        field: "Focus".into(),
                        transition: "Manual → AF-C".into(),
                        reason: "Fixed-focus lens".into(),
                        adapted: true,
                    });
                }
            } else {
                eff.optics.manual_focus_diopters = eff
                    .optics
                    .manual_focus_diopters
                    .clamp(0.0, lens.min_focus_distance_diopters);
            }

            if eff.optics.exposure_mode == ExposureMode::Manual && !lens.supports_manual_sensor {
                eff.optics.exposure_mode = ExposureMode::Auto;
                eff.optics.ae_lock = false;
                adjustments.push(ProfileAdjustment {
                    field: "Exposure".into(),
                    transition: "Manual → Auto AE".into(),
                    reason: "Manual sensor unsupported".into(),
                    adapted: true,
                });
            } else if eff.optics.exposure_mode == ExposureMode::Manual {
                let iso_min = lens.iso_min.max(1);
                let iso_max = lens.iso_max.max(iso_min);
                let shut_min = lens.exposure_time_min_ns.max(50_000);
                let shut_max = lens.exposure_time_max_ns.min(200_000_000).max(shut_min);
                eff.optics.manual_iso = eff.optics.manual_iso.clamp(iso_min, iso_max);
                eff.optics.manual_exposure_ns =
                    eff.optics.manual_exposure_ns.clamp(shut_min, shut_max);
            } else {
                eff.optics.ev_compensation =
                    eff.optics.ev_compensation.clamp(lens.ev_min, lens.ev_max);
                if !lens.supports_ae_lock {
                    eff.optics.ae_lock = false;
                }
            }

            eff.optics.manual_kelvin = eff.optics.manual_kelvin.clamp(2500, 9000);
            if !lens.supports_awb_lock && eff.optics.awb_lock {
                eff.optics.awb_lock = false;
            }
        }

        let avail_codecs = pc_codecs.intersect(Some(&c.supported_codecs));
        if !avail_codecs.is_empty() && !avail_codecs.contains(&eff.camera.codec) {
            let old_c = eff.camera.codec;
            let next_c = avail_codecs[0];
            eff.camera.codec = next_c;
            adjustments.push(ProfileAdjustment {
                field: "Codec".into(),
                transition: format!("{} → {}", codec_label(old_c), codec_label(next_c)),
                reason: "Codec unavailable on device".into(),
                adapted: true,
            });
        }
    }

    if let Some(dev) = eff.output.audio_device.as_ref().filter(|d| {
        !available_audio_devices.is_empty() && !available_audio_devices.iter().any(|x| x == *d)
    }).cloned() {
        eff.output.audio_device = None;
        adjustments.push(ProfileAdjustment {
            field: "Audio Device".into(),
            transition: format!("{dev} → System Default"),
            reason: "Output device not connected".into(),
            adapted: true,
        });
    }

    let mut commands = Vec::new();
    if caps.is_some() {
        commands.push(CameraCommand::SwitchCamera {
            camera_id: eff.camera.camera_id.clone(),
            physical_id: eff.camera.physical_id.clone(),
        });
    }
    commands.push(CameraCommand::SetStreamProfile {
        width: eff.camera.width,
        height: eff.camera.height,
        fps: eff.camera.fps,
        codec: eff.camera.codec,
        bitrate_kbps: eff.camera.bitrate_kbps,
    });
    commands.push(CameraCommand::SetTransform {
        rotation_deg: eff.camera.rotation_deg % 360,
        mirror_horizontal: eff.camera.mirror_horizontal,
        mirror_vertical: eff.camera.mirror_vertical,
    });
    commands.push(CameraCommand::SetStabilization {
        mode: eff.camera.stabilization,
    });
    commands.push(CameraCommand::SetHdr {
        enabled: eff.camera.hdr_enabled,
    });
    commands.push(CameraCommand::SetZoom {
        ratio: eff.camera.zoom_ratio,
    });
    commands.push(CameraCommand::SetTorch {
        enabled: eff.camera.torch_enabled,
        strength: eff.camera.torch_strength,
    });

    match eff.optics.focus_mode {
        FocusMode::Manual => {
            commands.push(CameraCommand::SetManualFocus {
                diopters: eff.optics.manual_focus_diopters,
            });
        }
        mode => {
            commands.push(CameraCommand::SetFocusMode { mode });
        }
    }

    match eff.optics.exposure_mode {
        ExposureMode::Auto => {
            commands.push(CameraCommand::SetExposureMode {
                mode: ExposureMode::Auto,
            });
            commands.push(CameraCommand::SetExposureCompensation {
                ev_steps: eff.optics.ev_compensation,
            });
            commands.push(CameraCommand::SetAeLock {
                locked: eff.optics.ae_lock,
            });
        }
        ExposureMode::Manual => {
            commands.push(CameraCommand::SetManualExposure {
                iso: eff.optics.manual_iso,
                exposure_time_ns: eff.optics.manual_exposure_ns,
            });
        }
    }

    commands.push(CameraCommand::SetWhiteBalance {
        mode: eff.optics.white_balance_mode,
        kelvin: Some(eff.optics.manual_kelvin),
    });
    if eff.optics.white_balance_mode == WhiteBalanceMode::Auto {
        commands.push(CameraCommand::SetAwbLock {
            locked: eff.optics.awb_lock,
        });
    }
    commands.push(CameraCommand::SetAudioEnabled {
        enabled: eff.output.audio_enabled,
    });

    AdaptedProfilePlan {
        profile_name: profile.name.clone(),
        device_name,
        effective: eff,
        adjustments,
        commands,
    }
}

/// Returns `true` when Optics settings match PirateCam's clean defaults
/// (`AF-C`, `Auto AE`, `AE Lock Off`, `0 EV`, `Auto WB`, `AWB Lock Off`).
pub fn is_optics_default(state: &ActiveCameraState) -> bool {
    state.focus_mode == FocusMode::ContinuousVideo
        && state.exposure_mode == ExposureMode::Auto
        && !state.ae_lock
        && state.ev_compensation == 0
        && state.white_balance_mode == WhiteBalanceMode::Auto
        && !state.awb_lock
}

/// Commands to restore all Optics filters (Focus, Exposure, White Balance) cleanly to default.
pub fn optics_reset_commands() -> Vec<CameraCommand> {
    vec![
        CameraCommand::SetFocusMode {
            mode: FocusMode::ContinuousVideo,
        },
        CameraCommand::SetAeLock { locked: false },
        CameraCommand::SetExposureMode {
            mode: ExposureMode::Auto,
        },
        CameraCommand::SetExposureCompensation { ev_steps: 0 },
        CameraCommand::SetAwbLock { locked: false },
        CameraCommand::SetWhiteBalance {
            mode: WhiteBalanceMode::Auto,
            kelvin: Some(5500),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use freecam_protocol::camera::{LensFacing, VideoProfile};

    fn sample_settings() -> ProfileSettings {
        ProfileSettings::from_live(
            &ActiveCameraState::default(),
            0,
            true,
            false,
            false,
            None,
            1.0,
            false,
            true,
            false,
        )
    }

    fn test_caps(supports_4k: bool, supports_tele: bool, supports_manual: bool) -> DeviceCapabilities {
        let mut profiles = vec![
            VideoProfile { width: 1920, height: 1080, max_fps: 60, high_speed: false },
            VideoProfile { width: 1280, height: 720, max_fps: 60, high_speed: false },
        ];
        if supports_4k {
            profiles.push(VideoProfile {
                width: 3840,
                height: 2160,
                max_fps: 30,
                high_speed: false,
            });
        }
        let mut cameras = vec![CameraLensInfo {
            camera_id: "0".into(),
            physical_id: None,
            label: "Main Wide 1x".into(),
            facing: LensFacing::Back,
            focal_length_mm: 24.0,
            aperture: 1.8,
            sensor_orientation_deg: 90,
            min_zoom_ratio: 1.0,
            max_zoom_ratio: 5.0,
            supports_manual_sensor: supports_manual,
            supports_manual_wb: supports_manual,
            supports_ae_lock: true,
            supports_awb_lock: true,
            iso_min: 50,
            iso_max: 3200,
            exposure_time_min_ns: 100_000,
            exposure_time_max_ns: 100_000_000,
            ev_min: -6,
            ev_max: 6,
            ev_step: 0.5,
            min_focus_distance_diopters: if supports_manual { 10.0 } else { 0.0 },
            has_flash: true,
            max_torch_strength: 1,
            supports_ois: true,
            supports_eis: true,
            supports_hdr10: false,
            supported_profiles: profiles.clone(),
        }];
        if supports_tele {
            cameras.push(CameraLensInfo {
                camera_id: "2".into(),
                physical_id: None,
                label: "Telephoto 3x".into(),
                facing: LensFacing::Back,
                focal_length_mm: 70.0,
                aperture: 2.4,
                sensor_orientation_deg: 90,
                min_zoom_ratio: 1.0,
                max_zoom_ratio: 10.0,
                supports_manual_sensor: supports_manual,
                supports_manual_wb: supports_manual,
                supports_ae_lock: true,
                supports_awb_lock: true,
                iso_min: 50,
                iso_max: 3200,
                exposure_time_min_ns: 100_000,
                exposure_time_max_ns: 100_000_000,
                ev_min: -6,
                ev_max: 6,
                ev_step: 0.5,
                min_focus_distance_diopters: 8.0,
                has_flash: false,
                max_torch_strength: 0,
                supports_ois: true,
                supports_eis: true,
                supports_hdr10: true,
                supported_profiles: profiles,
            });
        }
        DeviceCapabilities {
            device_name: "Samsung A54".into(),
            manufacturer: "Samsung".into(),
            model: "SM-A546".into(),
            android_sdk: 34,
            app_version: "1.0.0".into(),
            supported_codecs: vec![VideoCodec::H264, VideoCodec::Mjpeg],
            supports_audio: true,
            audio_sample_rate: 48000,
            audio_channels: 2,
            cameras,
            active_state: ActiveCameraState::default(),
        }
    }

    #[test]
    fn profile_store_save_load_roundtrip_and_unique_name_validation() {
        let mut dir = std::env::temp_dir();
        dir.push(format!("piratecam_profile_test_{}", std::process::id()));
        let path = dir.join("profiles.json");

        let mut store = ProfileStore::default();
        assert!(validate_profile_name("   ", &store.profiles, None).is_err());
        assert!(validate_profile_name(&"a".repeat(41), &store.profiles, None).is_err());

        let id1 = store
            .add_profile("Streaming Main", sample_settings(), true)
            .expect("add first");
        let id2 = store
            .add_profile("Discord Low-Light", sample_settings(), false)
            .expect("add second");
        assert!(store.add_profile("streaming main", sample_settings(), false).is_err());
        assert!(store.get(&id1).unwrap().is_main);
        assert!(!store.get(&id2).unwrap().is_main);

        store.toggle_main_profile(&id2);
        assert!(!store.get(&id1).unwrap().is_main);
        assert!(store.get(&id2).unwrap().is_main);

        store.rename_profile(&id2, "Discord Gaming Cam").expect("rename");
        assert_eq!(store.get(&id2).unwrap().name, "Discord Gaming Cam");
        assert!(store.rename_profile(&id2, "Streaming Main").is_err());

        store.save_to_path(&path).expect("save profiles");
        let loaded = ProfileStore::load_from_path(&path);
        assert_eq!(loaded, store);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn diff_profile_settings_detects_camera_optics_output_and_ignores_inactive_manual_fields() {
        let base = sample_settings();
        let mut cur = base.clone();
        // Inactive manual fields while in Auto mode should NOT count as dirty edits
        cur.optics.manual_iso = 1600;
        cur.optics.manual_kelvin = 3200;
        cur.optics.manual_focus_diopters = 7.5;
        assert!(diff_profile_settings(&base, &cur).is_empty());

        cur.camera.fps = 30;
        cur.optics.white_balance_mode = WhiteBalanceMode::ManualKelvin;
        cur.optics.manual_kelvin = 4500;
        cur.output.audio_enabled = false;
        let diffs = diff_profile_settings(&base, &cur);
        assert_eq!(diffs.len(), 3);
        assert!(diffs.iter().any(|d| d.contains("60 fps → 30 fps")));
        assert!(diffs.iter().any(|d| d.contains("4500K")));
        assert!(diffs.iter().any(|d| d.contains("Phone Microphone")));
    }

    #[test]
    fn adapt_profile_clamps_4k_telephoto_hevc_and_manual_exposure_non_destructively() {
        let mut s = sample_settings();
        s.camera.camera_id = "2".into();
        s.camera.width = 3840;
        s.camera.height = 2160;
        s.camera.fps = 60;
        s.camera.codec = VideoCodec::H265;
        s.camera.hdr_enabled = true;
        s.optics.focus_mode = FocusMode::Manual;
        s.optics.exposure_mode = ExposureMode::Manual;

        let profile = CameraProfile {
            id: "p_4k".into(),
            name: "4K Studio".into(),
            is_main: true,
            settings: s.clone(),
        };
        let caps = test_caps(false, false, false);
        let pc = PcCodecSupport {
            codecs: vec![VideoCodec::H264, VideoCodec::Mjpeg],
            h264_hw: true,
            hevc_hw: false,
            hevc_available: false,
        };

        let plan = adapt_profile_to_capabilities(&profile, Some(&caps), &pc, &[]);
        // Saved profile stays intact (non-destructive)
        assert_eq!(profile.settings, s);
        assert_eq!(plan.effective.camera.camera_id, "0");
        assert_eq!((plan.effective.camera.width, plan.effective.camera.height), (1920, 1080));
        assert_eq!(plan.effective.camera.codec, VideoCodec::H264);
        assert!(!plan.effective.camera.hdr_enabled);
        assert_eq!(plan.effective.optics.focus_mode, FocusMode::ContinuousVideo);
        assert_eq!(plan.effective.optics.exposure_mode, ExposureMode::Auto);
        assert!(plan.adjustments.len() >= 5);
        assert!(!plan.commands.is_empty());
    }

    #[test]
    fn adapt_profile_keeps_supported_settings_with_zero_adjustments() {
        let mut s = sample_settings();
        s.camera.stabilization = StabilizationMode::Optical;
        let profile = CameraProfile {
            id: "p_main".into(),
            name: "Streaming Main".into(),
            is_main: true,
            settings: s,
        };
        let caps = test_caps(true, true, true);
        let pc = PcCodecSupport {
            codecs: vec![VideoCodec::H264, VideoCodec::Mjpeg],
            h264_hw: true,
            hevc_hw: false,
            hevc_available: false,
        };

        let plan = adapt_profile_to_capabilities(&profile, Some(&caps), &pc, &[]);
        assert!(plan.adjustments.is_empty(), "expected zero adjustments, got {:?}", plan.adjustments);
        assert_eq!(plan.effective, profile.settings);
    }

    #[test]
    fn optics_default_check_and_reset_commands_restore_all_filters() {
        let mut st = ActiveCameraState::default();
        assert!(is_optics_default(&st));

        st.focus_mode = FocusMode::Manual;
        assert!(!is_optics_default(&st));
        st.focus_mode = FocusMode::ContinuousVideo;

        st.white_balance_mode = WhiteBalanceMode::ManualKelvin;
        assert!(!is_optics_default(&st));

        let cmds = optics_reset_commands();
        assert!(cmds.contains(&CameraCommand::SetFocusMode { mode: FocusMode::ContinuousVideo }));
        assert!(cmds.contains(&CameraCommand::SetExposureMode { mode: ExposureMode::Auto }));
        assert!(cmds.contains(&CameraCommand::SetExposureCompensation { ev_steps: 0 }));
        assert!(cmds.contains(&CameraCommand::SetAeLock { locked: false }));
        assert!(cmds.contains(&CameraCommand::SetAwbLock { locked: false }));
        assert!(cmds.contains(&CameraCommand::SetWhiteBalance {
            mode: WhiteBalanceMode::Auto,
            kelvin: Some(5500),
        }));
    }
}
