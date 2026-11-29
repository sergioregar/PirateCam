use serde::{Deserialize, Serialize};

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LensFacing {
    Back,
    Front,
    External,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodec {
    H264,
    H265,
    Mjpeg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExposureMode {
    Auto,
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusMode {
    ContinuousVideo,
    Auto,
    Manual,
    Infinity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhiteBalanceMode {
    Auto,
    Daylight,
    Cloudy,
    Incandescent,
    Fluorescent,
    Shade,
    ManualKelvin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StabilizationMode {
    Off,
    Optical,
    Electronic,
    Hybrid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoProfile {
    pub width: u32,
    pub height: u32,
    pub max_fps: u32,
    pub high_speed: bool,
}

/// Complete capability description of a single logical or physical Android Camera2 camera.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraLensInfo {
    /// Camera2 logical ID (e.g. "0", "1", "2").
    pub camera_id: String,
    /// Optional physical sub-camera ID on multi-camera systems (API 28+).
    pub physical_id: Option<String>,
    /// Human-readable label (e.g. "Back Ultra-Wide 13mm f/2.2").
    pub label: String,
    pub facing: LensFacing,
    pub focal_length_mm: f32,
    pub aperture: f32,
    pub sensor_orientation_deg: u16,
    pub min_zoom_ratio: f32,
    pub max_zoom_ratio: f32,
    pub supports_manual_sensor: bool,
    #[serde(default)]
    pub supports_manual_wb: bool,
    #[serde(default = "default_true")]
    pub supports_ae_lock: bool,
    #[serde(default = "default_true")]
    pub supports_awb_lock: bool,
    pub iso_min: u32,
    pub iso_max: u32,
    /// Exposure time range in nanoseconds.
    pub exposure_time_min_ns: u64,
    pub exposure_time_max_ns: u64,
    pub ev_min: i32,
    pub ev_max: i32,
    pub ev_step: f32,
    /// Minimum focus distance in diopters (0.0 = fixed focus, >0 = macro/manual capable).
    pub min_focus_distance_diopters: f32,
    pub has_flash: bool,
    pub max_torch_strength: u32,
    pub supports_ois: bool,
    pub supports_eis: bool,
    pub supports_hdr10: bool,
    pub supported_profiles: Vec<VideoProfile>,
}

impl CameraLensInfo {
    pub fn supports_resolution(&self, width: u32, height: u32) -> bool {
        if self.supported_profiles.is_empty() {
            return true;
        }
        self.supported_profiles
            .iter()
            .any(|p| p.width == width && p.height == height)
    }

    pub fn max_fps_for_resolution(&self, width: u32, height: u32) -> Option<u32> {
        self.supported_profiles
            .iter()
            .filter(|p| p.width == width && p.height == height)
            .map(|p| p.max_fps)
            .max()
    }

    pub fn max_resolution(&self) -> (u32, u32) {
        self.supported_profiles
            .iter()
            .max_by_key(|p| ((p.width as u64) * (p.height as u64), p.max_fps))
            .map(|p| (p.width, p.height))
            .unwrap_or((1920, 1080))
    }

    pub fn max_fps_overall(&self) -> u32 {
        self.supported_profiles
            .iter()
            .map(|p| p.max_fps)
            .max()
            .unwrap_or(30)
    }

    /// Clamps only `(width, height)` to the closest hardware-supported resolution
    /// on this lens while leaving the caller's target FPS unlocked.
    pub fn clamp_resolution(&self, width: u32, height: u32) -> (u32, u32) {
        if self.supported_profiles.is_empty() || self.supports_resolution(width, height) {
            return (width, height);
        }

        let target_pixels = (width as u64) * (height as u64);
        self.supported_profiles
            .iter()
            .filter(|p| (p.width as u64) * (p.height as u64) <= target_pixels)
            .max_by_key(|p| ((p.width as u64) * (p.height as u64), p.max_fps))
            .or_else(|| {
                self.supported_profiles
                    .iter()
                    .max_by_key(|p| ((p.width as u64) * (p.height as u64), p.max_fps))
            })
            .map(|p| (p.width, p.height))
            .unwrap_or((1920, 1080))
    }

    pub fn clamp_profile(&self, width: u32, height: u32, fps: u32) -> (u32, u32, u32) {
        if self.supported_profiles.is_empty() {
            return (width, height, fps);
        }

        let (chosen_w, chosen_h) = self.clamp_resolution(width, height);

        let matching_fps: Vec<u32> = self
            .supported_profiles
            .iter()
            .filter(|p| p.width == chosen_w && p.height == chosen_h)
            .map(|p| p.max_fps)
            .collect();

        let chosen_fps = matching_fps
            .iter()
            .copied()
            .filter(|&f| f <= fps)
            .max()
            .or_else(|| {
                matching_fps
                    .iter()
                    .copied()
                    .filter(|&f| f <= 120)
                    .max()
            })
            .or_else(|| matching_fps.iter().copied().max())
            .unwrap_or(fps.min(30));

        (chosen_w, chosen_h, chosen_fps)
    }

    pub fn hardware_summary(&self) -> String {
        if self.supported_profiles.is_empty() {
            return "No hardware profiles reported".to_string();
        }
        let (max_w, max_h) = self.max_resolution();
        let fps_at_max_res = self.max_fps_for_resolution(max_w, max_h).unwrap_or(30);
        let best_overall = self
            .supported_profiles
            .iter()
            .max_by_key(|p| (p.max_fps, (p.width as u64) * (p.height as u64)));
        if let Some(best) = best_overall {
            if best.max_fps > fps_at_max_res && (best.width != max_w || best.height != max_h) {
                return format!(
                    "Max {max_w}x{max_h} @ {fps_at_max_res} fps ({}p @ {} fps)",
                    best.height, best.max_fps
                );
            }
        }
        format!("Max {max_w}x{max_h} @ {fps_at_max_res} fps")
    }
}

/// Full hardware inventory reported by the Android phone immediately after handshake.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceCapabilities {
    pub device_name: String,
    pub manufacturer: String,
    pub model: String,
    pub android_sdk: u32,
    pub app_version: String,
    pub supported_codecs: Vec<VideoCodec>,
    pub supports_audio: bool,
    pub audio_sample_rate: u32,
    pub audio_channels: u8,
    pub cameras: Vec<CameraLensInfo>,
    pub active_state: ActiveCameraState,
}

/// Snapshot of currently active camera settings on the phone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActiveCameraState {
    pub camera_id: String,
    pub physical_id: Option<String>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: VideoCodec,
    pub bitrate_kbps: u32,
    pub keyframe_interval_sec: u32,
    pub zoom_ratio: f32,
    pub exposure_mode: ExposureMode,
    pub ev_compensation: i32,
    pub manual_iso: u32,
    pub manual_exposure_ns: u64,
    pub ae_lock: bool,
    pub focus_mode: FocusMode,
    pub manual_focus_diopters: f32,
    pub white_balance_mode: WhiteBalanceMode,
    pub manual_kelvin: u32,
    pub awb_lock: bool,
    pub stabilization: StabilizationMode,
    pub torch_enabled: bool,
    pub torch_strength: u32,
    pub hdr_enabled: bool,
    pub rotation_deg: u16,
    pub mirror_horizontal: bool,
    pub mirror_vertical: bool,
    pub audio_enabled: bool,
}

impl Default for ActiveCameraState {
    fn default() -> Self {
        Self {
            camera_id: "0".to_string(),
            physical_id: None,
            width: 1920,
            height: 1080,
            fps: 60,
            codec: VideoCodec::H264,
            bitrate_kbps: 10_000,
            keyframe_interval_sec: 2,
            zoom_ratio: 1.0,
            exposure_mode: ExposureMode::Auto,
            ev_compensation: 0,
            manual_iso: 400,
            manual_exposure_ns: 16_666_666, // 1/60s
            ae_lock: false,
            focus_mode: FocusMode::ContinuousVideo,
            manual_focus_diopters: 0.0,
            white_balance_mode: WhiteBalanceMode::Auto,
            manual_kelvin: 5500,
            awb_lock: false,
            stabilization: StabilizationMode::Optical,
            torch_enabled: false,
            torch_strength: 1,
            hdr_enabled: false,
            rotation_deg: 0,
            mirror_horizontal: false,
            mirror_vertical: false,
            audio_enabled: true,
        }
    }
}

/// Real-time control commands sent from Desktop -> Android.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum CameraCommand {
    SwitchCamera {
        camera_id: String,
        physical_id: Option<String>,
    },
    SetStreamProfile {
        width: u32,
        height: u32,
        fps: u32,
        codec: VideoCodec,
        bitrate_kbps: u32,
    },
    SetBitrate {
        bitrate_kbps: u32,
    },
    SetZoom {
        ratio: f32,
    },
    SetExposureMode {
        mode: ExposureMode,
    },
    SetManualExposure {
        iso: u32,
        exposure_time_ns: u64,
    },
    SetExposureCompensation {
        ev_steps: i32,
    },
    SetAeLock {
        locked: bool,
    },
    SetFocusMode {
        mode: FocusMode,
    },
    SetManualFocus {
        diopters: f32,
    },
    /// Normalized coordinates in [0.0, 1.0] where (0, 0) is top-left of preview.
    TapToFocus {
        norm_x: f32,
        norm_y: f32,
    },
    SetWhiteBalance {
        mode: WhiteBalanceMode,
        kelvin: Option<u32>,
    },
    SetAwbLock {
        locked: bool,
    },
    SetStabilization {
        mode: StabilizationMode,
    },
    SetTorch {
        enabled: bool,
        strength: u32,
    },
    SetHdr {
        enabled: bool,
    },
    SetTransform {
        rotation_deg: u16,
        mirror_horizontal: bool,
        mirror_vertical: bool,
    },
    SetAudioEnabled {
        enabled: bool,
    },
    RequestKeyframe,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandAck {
    pub ok: bool,
    pub message: String,
    pub updated_state: Option<ActiveCameraState>,
}

/// Periodic live telemetry pushed by the Android phone (~2 Hz).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamTelemetry {
    pub actual_fps: f32,
    pub bitrate_kbps: u32,
    pub dropped_frames: u64,
    pub battery_percent: u8,
    pub is_charging: bool,
    pub thermal_celsius: f32,
    pub current_iso: u32,
    pub current_exposure_ns: u64,
    pub current_focus_diopters: f32,
    pub current_zoom: f32,
    pub wifi_rssi_dbm: Option<i32>,
}

impl Default for StreamTelemetry {
    fn default() -> Self {
        Self {
            actual_fps: 0.0,
            bitrate_kbps: 0,
            dropped_frames: 0,
            battery_percent: 100,
            is_charging: false,
            thermal_celsius: 32.0,
            current_iso: 100,
            current_exposure_ns: 16_666_666,
            current_focus_diopters: 0.0,
            current_zoom: 1.0,
            wifi_rssi_dbm: None,
        }
    }
}

/// Handshake message exchanged at start of every session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionHello {
    pub client_name: String,
    pub role: String, // "desktop" or "android"
    /// 32-byte ephemeral X25519 public key (hex-encoded) for E2E key agreement.
    pub public_key_hex: String,
    pub supports_e2ee: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_lens(profiles: Vec<VideoProfile>) -> CameraLensInfo {
        CameraLensInfo {
            camera_id: "0".into(),
            physical_id: None,
            label: "Back Camera".into(),
            facing: LensFacing::Back,
            focal_length_mm: 4.5,
            aperture: 1.8,
            sensor_orientation_deg: 90,
            min_zoom_ratio: 1.0,
            max_zoom_ratio: 10.0,
            supports_manual_sensor: true,
            supports_manual_wb: true,
            supports_ae_lock: true,
            supports_awb_lock: true,
            iso_min: 100,
            iso_max: 6400,
            exposure_time_min_ns: 100_000,
            exposure_time_max_ns: 500_000_000,
            ev_min: -12,
            ev_max: 12,
            ev_step: 0.333,
            min_focus_distance_diopters: 10.0,
            has_flash: true,
            max_torch_strength: 5,
            supports_ois: true,
            supports_eis: true,
            supports_hdr10: false,
            supported_profiles: profiles,
        }
    }

    #[test]
    fn capability_helpers_and_clamp_prevent_unsupported_4k_and_fps() {
        let lens = sample_lens(vec![
            VideoProfile { width: 1920, height: 1080, max_fps: 30, high_speed: false },
            VideoProfile { width: 1920, height: 1080, max_fps: 24, high_speed: false },
            VideoProfile { width: 1280, height: 720, max_fps: 120, high_speed: true },
            VideoProfile { width: 1280, height: 720, max_fps: 60, high_speed: true },
            VideoProfile { width: 1280, height: 720, max_fps: 30, high_speed: false },
        ]);

        assert!(!lens.supports_resolution(3840, 2160));
        assert!(lens.supports_resolution(1920, 1080));
        assert_eq!(lens.max_resolution(), (1920, 1080));
        assert_eq!(lens.max_fps_overall(), 120);
        assert_eq!(lens.max_fps_for_resolution(1920, 1080), Some(30));
        assert_eq!(lens.max_fps_for_resolution(3840, 2160), None);

        // Requesting unsupported 4K@60 clamps cleanly to max supported 1080p@30 in clamp_profile
        assert_eq!(lens.clamp_profile(3840, 2160, 60), (1920, 1080, 30));
        // clamp_resolution restricts 4K to 1080p while keeping user target FPS unlocked
        assert_eq!(lens.clamp_resolution(3840, 2160), (1920, 1080));
        assert_eq!(lens.clamp_resolution(1280, 720), (1280, 720));
        // Requesting 1080p@120 clamps FPS to 30
        assert_eq!(lens.clamp_profile(1920, 1080, 120), (1920, 1080, 30));
        // Supported 720p@120 stays 720p@120
        assert_eq!(lens.clamp_profile(1280, 720, 120), (1280, 720, 120));
        assert_eq!(
            lens.hardware_summary(),
            "Max 1920x1080 @ 30 fps (720p @ 120 fps)"
        );
    }
}
