//! Built-in realistic Android Multi-Camera Simulator for immediate end-to-end testing
//! of Desktop UI, Camera2 controls, DirectShow Virtual Camera, and WASAPI audio output.
//!
//! Visual: Obsidian Black backdrop with unified Crimson Red & Warm Skin-Tone silk waves
//! (matching the idle No Signal screen 1:1) plus smooth ease-in/ease-out 3D crimson &
//! warm skin-tone vertex waves and bokeh motes when Test Camera starts/stops.
//! Audio: Real-time stereo procedural PS4-inspired ambient home-screen theme music
//! with seamless exponential fade-in and fade-out.

use std::f32::consts::TAU;
use std::time::Instant;

use freecam_protocol::camera::{
    ActiveCameraState, CameraCommand, CameraLensInfo, DeviceCapabilities, ExposureMode, FocusMode,
    LensFacing, StabilizationMode, StreamTelemetry, VideoCodec, VideoProfile, WhiteBalanceMode,
};

const SIM_W: usize = 960;
const SIM_H: usize = 540;

const START_WAVE_DUR: f32 = 1.45;
const START_VERTEX_DELAY: f32 = 0.10;
const START_VERTEX_DUR: f32 = 1.65;
const STOP_VERTEX_DUR: f32 = 1.05;
const STOP_WAVE_DUR: f32 = 1.40;
const STOP_TOTAL_DUR: f32 = 1.52;

#[derive(Clone, Copy)]
struct ProjectedVertex {
    sx: f32,
    sy: f32,
    r: f32,
    g: f32,
    b: f32,
    alpha: f32,
    radius: f32,
    visible: bool,
}

impl Default for ProjectedVertex {
    fn default() -> Self {
        Self {
            sx: 0.0,
            sy: 0.0,
            r: 0.0,
            g: 0.0,
            b: 0.0,
            alpha: 0.0,
            radius: 1.0,
            visible: false,
        }
    }
}

#[inline]
fn smoothstep(x: f32) -> f32 {
    let c = x.clamp(0.0, 1.0);
    c * c * (3.0 - 2.0 * c)
}

#[inline]
fn silk_wave_y1(u: f32, hf: f32, phase: f32) -> f32 {
    hf * (0.64
        - 0.105 * (u * 3.6 + phase * 0.22 + 0.35).sin()
        - 0.045 * (u * 6.4 - phase * 0.16).cos()
        - 0.04 * u)
}

#[inline]
fn silk_wave_y2(u: f32, hf: f32, phase: f32) -> f32 {
    hf * (0.79
        - 0.085 * (u * 4.1 - phase * 0.19 + 1.9).cos()
        - 0.032 * (u * 7.1 + phase * 0.14).sin())
}

fn paint_silk_backdrop_into(
    hdr: &mut [f32],
    w: usize,
    h: usize,
    silk_y1: &[f32],
    silk_y2: &[f32],
    red_boost: f32,
    skin_boost: f32,
) {
    let hf = h as f32;
    for y in 0..h {
        let fy = y as f32;
        let vn = fy / hf;
        // Deep obsidian black (#09090B) with ultra-subtle warm dark crimson atmosphere below center
        let bg_glow = ((vn - 0.28).max(0.0) / 0.72).powi(2);
        let base_r = 9.0 + bg_glow * 19.0;
        let base_g = 9.0 + bg_glow * 5.0;
        let base_b = 11.0 + bg_glow * 6.5;

        let row_off = y * w * 3;
        for x in 0..w {
            let mut r = base_r;
            let mut g = base_g;
            let mut b = base_b;

            // Soft crimson silk wave
            let d1 = fy - silk_y1[x];
            if d1 > -24.0 {
                let depth1 = (d1 / (hf * 0.42)).clamp(0.0, 1.0);
                let crest1 = if d1 < 0.0 {
                    (1.0 + d1 / 24.0).powi(2) * 0.32
                } else {
                    (-d1 * 0.022).exp() * 0.48 + (1.0 - depth1 * 0.45) * 0.32
                };
                let fill1 = if d1 >= 0.0 {
                    1.0
                } else {
                    (1.0 + d1 / 12.0).max(0.0).powi(2)
                };
                let a1 = (fill1 * (0.34 - depth1 * 0.12) + crest1 * 0.18) * red_boost;
                r += 112.0 * a1;
                g += 15.0 * a1;
                b += 18.0 * a1;
            }

            // Soft warm skin-tone / blush foreground silk veil
            let d2 = fy - silk_y2[x];
            if d2 > -18.0 {
                let depth2 = (d2 / (hf * 0.28)).clamp(0.0, 1.0);
                let edge2 = (-d2.abs() * 0.14).exp() * 0.36;
                let fill2 = if d2 >= 0.0 {
                    (1.0 - depth2 * 0.65) * 0.16
                } else {
                    0.0
                };
                let a2 = (fill2 + edge2 * 0.38) * skin_boost;
                r += 188.0 * a2;
                g += 132.0 * a2;
                b += 110.0 * a2;
            }

            let idx = row_off + x * 3;
            hdr[idx] = r;
            hdr[idx + 1] = g;
            hdr[idx + 2] = b;
        }
    }
}

pub struct PhoneSimulator {
    pub capabilities: DeviceCapabilities,
    pub state: ActiveCameraState,
    frame_counter: u64,
    wave_phase: f32,
    start_elapsed: f32,
    vertex_fade: f32,
    stopping: bool,
    stop_elapsed: f32,
    stop_start_vertex_fade: f32,
    last_frame_instant: Option<Instant>,
    /// Interactive Tap-to-Focus ripple: (norm_x, norm_y, trigger_phase)
    focus_ripple: Option<(f32, f32, f32)>,
    /// Reusable HDR RGB accumulation buffer (SIM_W * SIM_H * 3) to avoid per-frame allocations.
    hdr_rgb: Vec<f32>,
    /// Reusable 3D projection scratch buffers for the crimson & skin-tone vertex sheets.
    proj_sheet_a: Vec<ProjectedVertex>,
    proj_sheet_b: Vec<ProjectedVertex>,
    /// Reusable 1D silk-wave backdrop scanline caches.
    silk_y1: Vec<f32>,
    silk_y2: Vec<f32>,
    /// Real-time stereo PS4-style ambient theme synthesizer.
    synth: Ps4AmbientSynth,
}

impl PhoneSimulator {
    pub fn new() -> Self {
        let profiles_back = vec![
            VideoProfile { width: 3840, height: 2160, max_fps: 60, high_speed: false },
            VideoProfile { width: 1920, height: 1080, max_fps: 120, high_speed: true },
            VideoProfile { width: 1920, height: 1080, max_fps: 60, high_speed: false },
            VideoProfile { width: 1280, height: 720, max_fps: 60, high_speed: false },
        ];
        let profiles_front = vec![
            VideoProfile { width: 3840, height: 2160, max_fps: 30, high_speed: false },
            VideoProfile { width: 1920, height: 1080, max_fps: 60, high_speed: false },
            VideoProfile { width: 1280, height: 720, max_fps: 60, high_speed: false },
        ];

        let cameras = vec![
            CameraLensInfo {
                camera_id: "0".into(),
                physical_id: Some("2".into()),
                label: "Back 1x Wide 24mm f/1.8 (Main 50MP)".into(),
                facing: LensFacing::Back,
                focal_length_mm: 24.0,
                aperture: 1.8,
                sensor_orientation_deg: 90,
                min_zoom_ratio: 0.5,
                max_zoom_ratio: 10.0,
                supports_manual_sensor: true,
                supports_manual_wb: true,
                supports_ae_lock: true,
                supports_awb_lock: true,
                iso_min: 50,
                iso_max: 6400,
                exposure_time_min_ns: 125_000,
                exposure_time_max_ns: 500_000_000,
                ev_min: -12,
                ev_max: 12,
                ev_step: 0.333,
                min_focus_distance_diopters: 10.0,
                has_flash: true,
                max_torch_strength: 5,
                supports_ois: true,
                supports_eis: true,
                supports_hdr10: true,
                supported_profiles: profiles_back.clone(),
            },
            CameraLensInfo {
                camera_id: "0".into(),
                physical_id: Some("3".into()),
                label: "Back 0.5x Ultra-Wide 13mm f/2.2".into(),
                facing: LensFacing::Back,
                focal_length_mm: 13.0,
                aperture: 2.2,
                sensor_orientation_deg: 90,
                min_zoom_ratio: 0.5,
                max_zoom_ratio: 2.0,
                supports_manual_sensor: true,
                supports_manual_wb: true,
                supports_ae_lock: true,
                supports_awb_lock: true,
                iso_min: 50,
                iso_max: 3200,
                exposure_time_min_ns: 250_000,
                exposure_time_max_ns: 500_000_000,
                ev_min: -12,
                ev_max: 12,
                ev_step: 0.333,
                min_focus_distance_diopters: 14.0,
                has_flash: true,
                max_torch_strength: 5,
                supports_ois: false,
                supports_eis: true,
                supports_hdr10: true,
                supported_profiles: profiles_back.clone(),
            },
            CameraLensInfo {
                camera_id: "0".into(),
                physical_id: Some("4".into()),
                label: "Back 3x Telephoto 70mm f/2.4 OIS".into(),
                facing: LensFacing::Back,
                focal_length_mm: 70.0,
                aperture: 2.4,
                sensor_orientation_deg: 90,
                min_zoom_ratio: 3.0,
                max_zoom_ratio: 30.0,
                supports_manual_sensor: true,
                supports_manual_wb: true,
                supports_ae_lock: true,
                supports_awb_lock: true,
                iso_min: 50,
                iso_max: 3200,
                exposure_time_min_ns: 250_000,
                exposure_time_max_ns: 500_000_000,
                ev_min: -12,
                ev_max: 12,
                ev_step: 0.333,
                min_focus_distance_diopters: 4.0,
                has_flash: true,
                max_torch_strength: 5,
                supports_ois: true,
                supports_eis: true,
                supports_hdr10: true,
                supported_profiles: profiles_back,
            },
            CameraLensInfo {
                camera_id: "1".into(),
                physical_id: None,
                label: "Front Selfie 22mm f/2.0".into(),
                facing: LensFacing::Front,
                focal_length_mm: 22.0,
                aperture: 2.0,
                sensor_orientation_deg: 270,
                min_zoom_ratio: 1.0,
                max_zoom_ratio: 3.0,
                supports_manual_sensor: true,
                supports_manual_wb: true,
                supports_ae_lock: true,
                supports_awb_lock: true,
                iso_min: 50,
                iso_max: 1600,
                exposure_time_min_ns: 500_000,
                exposure_time_max_ns: 200_000_000,
                ev_min: -12,
                ev_max: 12,
                ev_step: 0.333,
                min_focus_distance_diopters: 5.0,
                has_flash: false,
                max_torch_strength: 0,
                supports_ois: false,
                supports_eis: true,
                supports_hdr10: false,
                supported_profiles: profiles_front,
            },
        ];

        let state = ActiveCameraState {
            camera_id: "0".into(),
            physical_id: Some("2".into()),
            width: 1280,
            height: 720,
            fps: 30,
            codec: VideoCodec::H264,
            bitrate_kbps: 14_000,
            ..ActiveCameraState::default()
        };

        let capabilities = DeviceCapabilities {
            device_name: "PirateCam Test Camera".into(),
            manufacturer: "Virtual".into(),
            model: "Virtual Camera".into(),
            android_sdk: 35,
            app_version: env!("CARGO_PKG_VERSION").into(),
            supported_codecs: vec![VideoCodec::H264, VideoCodec::H265, VideoCodec::Mjpeg],
            supports_audio: true,
            audio_sample_rate: 48_000,
            audio_channels: 2,
            cameras,
            active_state: state.clone(),
        };

        Self {
            capabilities,
            state,
            frame_counter: 0,
            wave_phase: 0.0,
            start_elapsed: 0.0,
            vertex_fade: 0.0,
            stopping: false,
            stop_elapsed: 0.0,
            stop_start_vertex_fade: 0.0,
            last_frame_instant: None,
            focus_ripple: None,
            hdr_rgb: vec![0.0; SIM_W * SIM_H * 3],
            proj_sheet_a: Vec::with_capacity(68 * 24),
            proj_sheet_b: Vec::with_capacity(64 * 22),
            silk_y1: vec![0.0; SIM_W],
            silk_y2: vec![0.0; SIM_W],
            synth: Ps4AmbientSynth::new(48_000),
        }
    }

    /// Renders the exact resting silk wave frame (`phase = 0.0`, no 3D vertex wave) used
    /// by the idle "No Signal" backdrop so Test Camera starts seamlessly from the exact same wave.
    pub fn render_idle_silk_frame() -> (u32, u32, Vec<u8>) {
        let wf = SIM_W as f32;
        let hf = SIM_H as f32;
        let mut silk_y1 = vec![0.0f32; SIM_W];
        let mut silk_y2 = vec![0.0f32; SIM_W];
        for x in 0..SIM_W {
            let u = (x as f32) / wf;
            silk_y1[x] = silk_wave_y1(u, hf, 0.0);
            silk_y2[x] = silk_wave_y2(u, hf, 0.0);
        }
        let mut hdr = vec![0.0f32; SIM_W * SIM_H * 3];
        paint_silk_backdrop_into(&mut hdr, SIM_W, SIM_H, &silk_y1, &silk_y2, 1.04, 1.04);

        let mut rgba = vec![255u8; SIM_W * SIM_H * 4];
        for i in 0..(SIM_W * SIM_H) {
            let si = i * 3;
            let di = i * 4;
            rgba[di] = soft_tonemap_u8(hdr[si]);
            rgba[di + 1] = soft_tonemap_u8(hdr[si + 1]);
            rgba[di + 2] = soft_tonemap_u8(hdr[si + 2]);
            rgba[di + 3] = 255;
        }
        (SIM_W as u32, SIM_H as u32, rgba)
    }

    pub fn begin_stop_transition(&mut self) {
        if !self.stopping {
            self.stopping = true;
            self.stop_elapsed = 0.0;
            self.stop_start_vertex_fade = self.vertex_fade;
            self.synth.begin_fade_out(STOP_WAVE_DUR);
        }
    }

    pub fn cancel_stop_transition(&mut self) {
        if self.stopping {
            self.stopping = false;
            // Map current vertex_fade cleanly back into start_elapsed so resuming mid-stop never pops
            let resumed_frac = self.vertex_fade.clamp(0.0, 1.0);
            self.start_elapsed = START_VERTEX_DELAY + resumed_frac * START_VERTEX_DUR;
            self.synth.cancel_fade_out();
        }
    }

    pub fn is_stopping(&self) -> bool {
        self.stopping
    }

    pub fn stop_progress(&self) -> f32 {
        if !self.stopping {
            0.0
        } else {
            (self.stop_elapsed / STOP_WAVE_DUR).clamp(0.0, 1.0)
        }
    }

    pub fn is_stop_complete(&self) -> bool {
        self.stopping && self.stop_elapsed >= STOP_TOTAL_DUR
    }

    pub fn apply_command(&mut self, cmd: CameraCommand) {
        match cmd {
            CameraCommand::SwitchCamera { camera_id, physical_id } => {
                self.state.camera_id = camera_id;
                self.state.physical_id = physical_id;
            }
            CameraCommand::SetStreamProfile { width, height, fps, codec, bitrate_kbps } => {
                self.state.width = width;
                self.state.height = height;
                self.state.fps = fps;
                self.state.codec = codec;
                self.state.bitrate_kbps = bitrate_kbps;
            }
            CameraCommand::SetBitrate { bitrate_kbps } => self.state.bitrate_kbps = bitrate_kbps,
            CameraCommand::SetZoom { ratio } => self.state.zoom_ratio = ratio.clamp(0.5, 30.0),
            CameraCommand::SetExposureMode { mode } => self.state.exposure_mode = mode,
            CameraCommand::SetManualExposure { iso, exposure_time_ns } => {
                self.state.exposure_mode = ExposureMode::Manual;
                self.state.manual_iso = iso;
                self.state.manual_exposure_ns = exposure_time_ns;
            }
            CameraCommand::SetExposureCompensation { ev_steps } => {
                self.state.ev_compensation = ev_steps;
            }
            CameraCommand::SetAeLock { locked } => self.state.ae_lock = locked,
            CameraCommand::SetFocusMode { mode } => self.state.focus_mode = mode,
            CameraCommand::SetManualFocus { diopters } => {
                self.state.focus_mode = FocusMode::Manual;
                self.state.manual_focus_diopters = diopters;
            }
            CameraCommand::TapToFocus { norm_x, norm_y } => {
                self.focus_ripple = Some((norm_x.clamp(0.0, 1.0), norm_y.clamp(0.0, 1.0), self.wave_phase));
            }
            CameraCommand::SetWhiteBalance { mode, kelvin } => {
                self.state.white_balance_mode = mode;
                if let Some(k) = kelvin {
                    self.state.manual_kelvin = k;
                }
            }
            CameraCommand::SetAwbLock { locked } => self.state.awb_lock = locked,
            CameraCommand::SetStabilization { mode } => self.state.stabilization = mode,
            CameraCommand::SetTorch { enabled, strength } => {
                self.state.torch_enabled = enabled;
                self.state.torch_strength = strength;
            }
            CameraCommand::SetHdr { enabled } => self.state.hdr_enabled = enabled,
            CameraCommand::SetTransform {
                rotation_deg,
                mirror_horizontal,
                mirror_vertical,
            } => {
                self.state.rotation_deg = rotation_deg;
                self.state.mirror_horizontal = mirror_horizontal;
                self.state.mirror_vertical = mirror_vertical;
            }
            CameraCommand::SetAudioEnabled { enabled } => {
                if enabled && !self.state.audio_enabled {
                    self.synth.trigger_fade_in();
                }
                self.state.audio_enabled = enabled;
            }
            CameraCommand::RequestKeyframe => {}
        }
    }

    /// Generates a slow, meditative 16:9 3D vertex wave frame in PirateCam's palette
    /// (Obsidian Black + Pirate Crimson Red + Warm Skin-Tone) with smooth ease-in/ease-out
    /// transitions seamlessly aligned to `render_idle_silk_frame()`.
    pub fn render_next_frame(&mut self) -> (u32, u32, Vec<u8>) {
        self.frame_counter = self.frame_counter.wrapping_add(1);
        let now = Instant::now();
        let dt = match self.last_frame_instant {
            Some(prev) => now.saturating_duration_since(prev).as_secs_f32().clamp(0.002, 0.05),
            None => 0.0,
        };
        self.last_frame_instant = Some(now);

        let w = SIM_W;
        let h = SIM_H;
        let wf = w as f32;
        let hf = h as f32;

        let zoom = self.state.zoom_ratio.clamp(0.5, 10.0);
        let exposure_gain = match self.state.exposure_mode {
            ExposureMode::Auto => (1.0 + (self.state.ev_compensation as f32) * 0.06).clamp(0.25, 2.2),
            ExposureMode::Manual => {
                let iso_f = (self.state.manual_iso as f32) / 400.0;
                let shut_f = (self.state.manual_exposure_ns as f32) / 16_666_666.0;
                (iso_f * shut_f).sqrt().clamp(0.25, 2.5)
            }
        } + if self.state.torch_enabled {
            0.14 * (self.state.torch_strength.max(1) as f32)
        } else {
            0.0
        };

        let (wb_r, wb_g, wb_b) = match self.state.white_balance_mode {
            WhiteBalanceMode::Auto => (1.0, 1.0, 1.0),
            WhiteBalanceMode::Daylight => (1.04, 1.0, 0.96),
            WhiteBalanceMode::Cloudy => (1.10, 1.02, 0.90),
            WhiteBalanceMode::Incandescent => (0.90, 0.96, 1.10),
            WhiteBalanceMode::Fluorescent => (0.97, 1.05, 1.00),
            WhiteBalanceMode::Shade => (1.12, 1.02, 0.90),
            WhiteBalanceMode::ManualKelvin => {
                let k = (self.state.manual_kelvin as f32).clamp(2500.0, 9000.0);
                let norm = (k - 5500.0) / 3500.0;
                (
                    (1.0 + norm * 0.22).clamp(0.75, 1.32),
                    1.0,
                    (1.0 - norm * 0.22).clamp(0.75, 1.25),
                )
            }
        };

        // Subtle camera personality per lens (all strictly Obsidian + Crimson + Warm Skin-Tone)
        let (fov_scale, pitch_bias, red_boost, skin_boost) = match self.state.physical_id.as_deref() {
            Some("3") => (0.82f32, 0.02f32, 1.08f32, 0.96f32), // Ultra-Wide 13mm
            Some("4") => (1.38f32, -0.03f32, 1.12f32, 1.04f32), // Telephoto 70mm
            None => (1.06f32, 0.04f32, 0.95f32, 1.16f32),       // Front Selfie: warmer skin-blush glow
            _ => (1.00f32, 0.00f32, 1.04f32, 1.04f32),          // Main 24mm balanced
        };

        // Advance motion phase, silk curves, & vertex ease-in/ease-out transition
        let settle_s = if self.stopping {
            self.stop_elapsed += dt;
            let p = (self.stop_elapsed / STOP_WAVE_DUR).clamp(0.0, 1.0);
            let s = smoothstep(p);
            let speed = (1.0 - s).powi(2);
            self.wave_phase += dt * speed;
            let vp = (self.stop_elapsed / STOP_VERTEX_DUR).clamp(0.0, 1.0);
            self.vertex_fade = self.stop_start_vertex_fade * (1.0 - vp).powf(1.8);
            s
        } else {
            self.start_elapsed += dt;
            let motion_speed = smoothstep(self.start_elapsed / START_WAVE_DUR);
            self.wave_phase += dt * motion_speed;
            self.vertex_fade =
                smoothstep((self.start_elapsed - START_VERTEX_DELAY) / START_VERTEX_DUR);
            0.0
        };

        let t = self.wave_phase;
        let stab_jitter = match self.state.stabilization {
            StabilizationMode::Off => (
                (t * 3.8).sin() * 7.0 * (1.0 - settle_s),
                (t * 3.1).cos() * 5.0 * (1.0 - settle_s),
            ),
            _ => (0.0, 0.0),
        };

        // --- LAYER 1: Obsidian Velvet Backdrop + Unified Crimson & Warm-Skin Silk Horizon Waves ---
        for x in 0..w {
            let u = (x as f32) / wf;
            let y1_cur = silk_wave_y1(u, hf, t);
            let y2_cur = silk_wave_y2(u, hf, t);
            if settle_s > 0.0 {
                let y1_rest = silk_wave_y1(u, hf, 0.0);
                let y2_rest = silk_wave_y2(u, hf, 0.0);
                self.silk_y1[x] = y1_cur + (y1_rest - y1_cur) * settle_s + stab_jitter.1 * 0.35;
                self.silk_y2[x] = y2_cur + (y2_rest - y2_cur) * settle_s + stab_jitter.1 * 0.45;
            } else {
                self.silk_y1[x] = y1_cur + stab_jitter.1 * 0.35;
                self.silk_y2[x] = y2_cur + stab_jitter.1 * 0.45;
            }
        }

        paint_silk_backdrop_into(
            &mut self.hdr_rgb,
            w,
            h,
            &self.silk_y1,
            &self.silk_y2,
            red_boost,
            skin_boost,
        );

        let vf = self.vertex_fade;
        if vf > 0.001 {
            // --- LAYER 2: Dual Intertwined 3D Undulating Vertex Waves (Crimson Red & Warm Skin-Tone) ---
            let cam_y = 1.92_f32;
            let cam_z = -2.05_f32;
            let pitch = 0.245_f32 + pitch_bias;
            let cos_p = pitch.cos();
            let sin_p = pitch.sin();
            let focal = 610.0 * fov_scale * zoom.powf(0.62);
            let cx = wf * 0.5 + stab_jitter.0;
            let cy = hf * 0.44 + stab_jitter.1;

            let active_ripple = self.focus_ripple.and_then(|(rx, ry, t0)| {
                let age = t - t0;
                if age >= 0.0 && age < 3.6 {
                    Some(((rx - 0.5) * 7.0, 1.4 + ry * 6.2, age))
                } else {
                    None
                }
            });

            // Sheet A: Pirate Crimson Red Vertex Field (68 x 24 = 1,632 vertices)
            const NX_A: usize = 68;
            const NZ_A: usize = 24;
            self.proj_sheet_a.clear();
            self.proj_sheet_a.resize(NX_A * NZ_A, ProjectedVertex::default());
            for iz in 0..NZ_A {
                let vz = (iz as f32) / ((NZ_A - 1) as f32);
                let wz = 1.10 + vz * 7.4;
                let half_w = 4.2 + wz * 0.74;
                let depth_fade = (1.0 - vz * 0.72).powf(0.70) * (vz * 6.5 + 0.18).min(1.0);

                for ix in 0..NX_A {
                    let ux = (ix as f32) / ((NX_A - 1) as f32);
                    let wx = (ux * 2.0 - 1.0) * half_w;
                    let edge_fade =
                        (1.0 - ((ux * 2.0 - 1.0).abs() - 0.84).max(0.0) / 0.16).clamp(0.0, 1.0);

                    let mut wy = 0.48 * (wx * 0.70 + t * 0.38 + wz * 0.34).sin()
                        + 0.28 * (wz * 0.86 - t * 0.27 + wx * 0.21).cos()
                        + 0.15 * ((wx * 0.52 - wz * 0.62) + t * 0.21).sin();

                    if let Some((rx, rz, age)) = active_ripple {
                        let dist = (wx - rx).hypot(wz - rz);
                        let wave_front = age * 2.4;
                        let ring =
                            (-(dist - wave_front).powi(2) * 1.4).exp() * (-age * 0.85).exp();
                        wy += ring * 0.42 * ((dist - wave_front) * 4.2).cos();
                    }

                    let dy = wy - cam_y;
                    let dz = wz - cam_z;
                    let cy_rot = dy * cos_p + dz * sin_p;
                    let cz_rot = -dy * sin_p + dz * cos_p;
                    if cz_rot <= 0.35 {
                        continue;
                    }
                    let inv_z = focal / cz_rot;
                    let sx = cx + wx * inv_z;
                    let sy = cy - cy_rot * inv_z;
                    if sx < -24.0 || sx > wf + 24.0 || sy < -24.0 || sy > hf + 24.0 {
                        continue;
                    }

                    let crest = ((wy + 0.78) / 1.56).clamp(0.0, 1.0);
                    let shimmer = 0.84 + 0.16 * (wx * 1.7 - wz * 1.2 + t * 0.65).sin();
                    let r = (172.0 + crest * 118.0) * red_boost;
                    let g = (22.0 + crest.powi(2) * 58.0) * red_boost;
                    let b = (24.0 + crest.powi(2) * 48.0) * red_boost;
                    let alpha = (0.44 + crest * 0.78) * depth_fade * edge_fade * shimmer * vf;
                    let radius = (5.4 / cz_rot).clamp(1.05, 2.75) * (0.88 + crest * 0.35);

                    self.proj_sheet_a[iz * NX_A + ix] = ProjectedVertex {
                        sx,
                        sy,
                        r,
                        g,
                        b,
                        alpha,
                        radius,
                        visible: true,
                    };
                }
            }

            // Sheet B: Warm Skin-Tone / Peach-Blush Vertex Field (64 x 22 = 1,408 vertices)
            const NX_B: usize = 64;
            const NZ_B: usize = 22;
            self.proj_sheet_b.clear();
            self.proj_sheet_b.resize(NX_B * NZ_B, ProjectedVertex::default());
            for iz in 0..NZ_B {
                let vz = (iz as f32) / ((NZ_B - 1) as f32);
                let wz = 1.20 + vz * 7.1;
                let half_w = 4.1 + wz * 0.72;
                let depth_fade = (1.0 - vz * 0.68).powf(0.68) * (vz * 6.5 + 0.18).min(1.0);

                for ix in 0..NX_B {
                    let ux = (ix as f32) / ((NX_B - 1) as f32);
                    let wx = (ux * 2.0 - 1.0) * half_w;
                    let edge_fade =
                        (1.0 - ((ux * 2.0 - 1.0).abs() - 0.84).max(0.0) / 0.16).clamp(0.0, 1.0);

                    let mut wy = 0.04
                        + 0.44 * (wx * 0.66 - t * 0.31 + wz * 0.38 + 1.55).sin()
                        + 0.30 * (wz * 0.82 + t * 0.23 - wx * 0.24).cos()
                        + 0.14 * ((wx * 0.58 + wz * 0.48) - t * 0.17).sin();

                    if let Some((rx, rz, age)) = active_ripple {
                        let dist = (wx - rx).hypot(wz - rz);
                        let wave_front = age * 2.2;
                        let ring =
                            (-(dist - wave_front).powi(2) * 1.3).exp() * (-age * 0.85).exp();
                        wy += ring * 0.36 * ((dist - wave_front) * 3.8).cos();
                    }

                    let dy = wy - cam_y;
                    let dz = wz - cam_z;
                    let cy_rot = dy * cos_p + dz * sin_p;
                    let cz_rot = -dy * sin_p + dz * cos_p;
                    if cz_rot <= 0.35 {
                        continue;
                    }
                    let inv_z = focal / cz_rot;
                    let sx = cx + wx * inv_z;
                    let sy = cy - cy_rot * inv_z;
                    if sx < -24.0 || sx > wf + 24.0 || sy < -24.0 || sy > hf + 24.0 {
                        continue;
                    }

                    let crest = ((wy + 0.78) / 1.56).clamp(0.0, 1.0);
                    let shimmer = 0.84 + 0.16 * (wx * 1.5 + wz * 1.4 - t * 0.52).cos();
                    let r = (198.0 + crest * 82.0) * skin_boost;
                    let g = (138.0 + crest * 86.0) * skin_boost;
                    let b = (114.0 + crest * 80.0) * skin_boost;
                    let alpha = (0.42 + crest * 0.78) * depth_fade * edge_fade * shimmer * vf;
                    let radius = (5.2 / cz_rot).clamp(1.05, 2.65) * (0.88 + crest * 0.35);

                    self.proj_sheet_b[iz * NX_B + ix] = ProjectedVertex {
                        sx,
                        sy,
                        r,
                        g,
                        b,
                        alpha,
                        radius,
                        visible: true,
                    };
                }
            }

            paint_vertex_sheet(
                &mut self.hdr_rgb,
                w,
                h,
                &self.proj_sheet_a,
                NX_A,
                NZ_A,
                0.28,
                0.11,
                1.18,
            );
            paint_vertex_sheet(
                &mut self.hdr_rgb,
                w,
                h,
                &self.proj_sheet_b,
                NX_B,
                NZ_B,
                0.25,
                0.10,
                1.10,
            );

            // --- LAYER 3: Ethereal Floating Red & Skin-Tone Bokeh Motes ---
            const MOTE_COUNT: usize = 54;
            for i in 0..MOTE_COUNT {
                let fi = i as f32;
                let seed1 = (fi * 12.9898).sin() * 43_758.547;
                let seed2 = (fi * 78.233).sin() * 29_341.173;
                let h1 = seed1.fract().abs();
                let h2 = seed2.fract().abs();
                let speed_x = 0.012 + h1 * 0.018;
                let speed_y = 0.008 + h2 * 0.014;

                let mx =
                    ((h1 + t * speed_x * if i % 2 == 0 { 1.0 } else { -0.7 }).rem_euclid(1.0)) * wf;
                let my = ((h2 - t * speed_y).rem_euclid(1.0)) * (hf * 0.86) + hf * 0.04;
                let sway_x = (t * (0.35 + h2 * 0.3) + fi).sin() * 14.0;
                let px = mx + sway_x + stab_jitter.0 * 0.5;
                let py = my + stab_jitter.1 * 0.5;

                let twinkle =
                    0.45 + 0.55 * (t * (0.45 + h1 * 0.55) + fi * 1.7).sin().powi(2);
                let is_skin = i % 2 == 0;
                let (mr, mg, mb) = if is_skin {
                    (244.0 * skin_boost, 198.0 * skin_boost, 174.0 * skin_boost)
                } else {
                    (238.0 * red_boost, 52.0 * red_boost, 54.0 * red_boost)
                };
                let mote_r = 1.2 + h2 * 2.2;
                let mote_a = (0.20 + h1 * 0.32) * twinkle * vf;
                splat_glow_vertex(&mut self.hdr_rgb, w, h, px, py, mote_r, mr, mg, mb, mote_a);
            }
        }

        // --- LAYER 4: Soft HDR Filmic Shoulder + Exposure + White Balance -> RGBA8 ---
        let mut rgba = vec![255u8; w * h * 4];
        let gain_r = exposure_gain * wb_r;
        let gain_g = exposure_gain * wb_g;
        let gain_b = exposure_gain * wb_b;

        for i in 0..(w * h) {
            let si = i * 3;
            let di = i * 4;
            let rr = (self.hdr_rgb[si] * gain_r).max(0.0);
            let gg = (self.hdr_rgb[si + 1] * gain_g).max(0.0);
            let bb = (self.hdr_rgb[si + 2] * gain_b).max(0.0);

            rgba[di] = soft_tonemap_u8(rr);
            rgba[di + 1] = soft_tonemap_u8(gg);
            rgba[di + 2] = soft_tonemap_u8(bb);
            rgba[di + 3] = 255;
        }

        // Visual simulation of low bitrate macroblock compression (< 2000 kbps)
        let block = if self.state.bitrate_kbps <= 650 {
            10usize
        } else if self.state.bitrate_kbps <= 1200 {
            6usize
        } else if self.state.bitrate_kbps < 2000 {
            3usize
        } else {
            1usize
        };
        if block > 1 {
            for by in (0..h).step_by(block) {
                for bx in (0..w).step_by(block) {
                    let sidx = (by * w + bx) * 4;
                    let (sr, sg, sb) = (rgba[sidx], rgba[sidx + 1], rgba[sidx + 2]);
                    let y_end = (by + block).min(h);
                    let x_end = (bx + block).min(w);
                    for yy in by..y_end {
                        for xx in bx..x_end {
                            let idx = (yy * w + xx) * 4;
                            rgba[idx] = sr;
                            rgba[idx + 1] = sg;
                            rgba[idx + 2] = sb;
                        }
                    }
                }
            }
        }

        // Visual simulation of Manual Focus Distance defocus blur
        if self.state.focus_mode == FocusMode::Manual {
            let blur_r = ((self.state.manual_focus_diopters - 2.0).abs() * 1.2)
                .round()
                .clamp(0.0, 6.0) as usize;
            if blur_r > 0 {
                apply_fast_box_blur(&mut rgba, w, h, blur_r);
            }
        }

        (w as u32, h as u32, rgba)
    }

    /// Generates `num_frames` stereo PCM i16 frames (interleaved L, R) of calm PS4-inspired
    /// ambient home-screen theme music at the exact WASAPI output `sample_rate`.
    pub fn next_audio_chunk_stereo(&mut self, num_frames: usize, sample_rate: u32) -> Vec<u8> {
        self.synth.ensure_sample_rate(sample_rate);
        self.synth.render_stereo_i16(num_frames)
    }

    pub fn telemetry(&self) -> StreamTelemetry {
        StreamTelemetry {
            actual_fps: self.state.fps as f32,
            bitrate_kbps: self.state.bitrate_kbps,
            dropped_frames: 0,
            battery_percent: 87,
            is_charging: true,
            thermal_celsius: 34.5,
            current_iso: self.state.manual_iso,
            current_exposure_ns: self.state.manual_exposure_ns,
            current_focus_diopters: self.state.manual_focus_diopters,
            current_zoom: self.state.zoom_ratio,
            wifi_rssi_dbm: Some(-42),
        }
    }
}

#[inline]
fn soft_tonemap_u8(v: f32) -> u8 {
    if v <= 185.0 {
        v.clamp(0.0, 255.0) as u8
    } else {
        let excess = (v - 185.0) / 70.0;
        let rolled = 185.0 + 70.0 * (excess / (1.0 + excess * 0.55));
        rolled.clamp(0.0, 255.0) as u8
    }
}

fn paint_vertex_sheet(
    hdr: &mut [f32],
    w: usize,
    h: usize,
    grid: &[ProjectedVertex],
    nx: usize,
    nz: usize,
    row_line_alpha: f32,
    col_line_alpha: f32,
    dot_intensity: f32,
) {
    for iz in 0..nz {
        let row = iz * nx;
        for ix in 0..nx {
            let a = grid[row + ix];
            if !a.visible || a.alpha <= 0.01 {
                continue;
            }
            if ix + 1 < nx {
                let b = grid[row + ix + 1];
                if b.visible && b.alpha > 0.01 {
                    let la = ((a.alpha + b.alpha) * 0.5) * row_line_alpha;
                    let lr = (a.r + b.r) * 0.5;
                    let lg = (a.g + b.g) * 0.5;
                    let lb = (a.b + b.b) * 0.5;
                    draw_additive_line(hdr, w, h, a.sx, a.sy, b.sx, b.sy, lr, lg, lb, la);
                }
            }
            if iz + 1 < nz && (ix % 2 == 0) {
                let c = grid[(iz + 1) * nx + ix];
                if c.visible && c.alpha > 0.01 {
                    let la = ((a.alpha + c.alpha) * 0.5) * col_line_alpha;
                    let lr = (a.r + c.r) * 0.5;
                    let lg = (a.g + c.g) * 0.5;
                    let lb = (a.b + c.b) * 0.5;
                    draw_additive_line(hdr, w, h, a.sx, a.sy, c.sx, c.sy, lr, lg, lb, la);
                }
            }
        }
    }

    for v in grid {
        if !v.visible || v.alpha <= 0.015 {
            continue;
        }
        splat_glow_vertex(
            hdr,
            w,
            h,
            v.sx,
            v.sy,
            v.radius,
            v.r,
            v.g,
            v.b,
            v.alpha * dot_intensity,
        );
    }
}

/// Fast anti-aliased additive line segment (fractional vertical/horizontal coverage).
fn draw_additive_line(
    hdr: &mut [f32],
    w: usize,
    h: usize,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    r: f32,
    g: f32,
    b: f32,
    alpha: f32,
) {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let steps = dx.abs().max(dy.abs()).ceil() as i32;
    if steps <= 0 || steps > 240 {
        return;
    }
    let inv = 1.0 / (steps as f32);
    let sx = dx * inv;
    let sy = dy * inv;
    let wi = w as i32;
    let hi = h as i32;
    let mut x = x0;
    let mut y = y0;

    for _ in 0..=steps {
        let ix = x.floor() as i32;
        let iy = y.floor() as i32;
        let fx = x - (ix as f32);
        let fy = y - (iy as f32);

        if ix >= 0 && ix + 1 < wi && iy >= 0 && iy + 1 < hi {
            let w00 = (1.0 - fx) * (1.0 - fy) * alpha;
            let w10 = fx * (1.0 - fy) * alpha;
            let w01 = (1.0 - fx) * fy * alpha;
            let w11 = fx * fy * alpha;

            let i00 = ((iy as usize) * w + (ix as usize)) * 3;
            let i10 = i00 + 3;
            let i01 = i00 + w * 3;
            let i11 = i01 + 3;

            hdr[i00] += r * w00;
            hdr[i00 + 1] += g * w00;
            hdr[i00 + 2] += b * w00;

            hdr[i10] += r * w10;
            hdr[i10 + 1] += g * w10;
            hdr[i10 + 2] += b * w10;

            hdr[i01] += r * w01;
            hdr[i01 + 1] += g * w01;
            hdr[i01 + 2] += b * w01;

            hdr[i11] += r * w11;
            hdr[i11 + 1] += g * w11;
            hdr[i11 + 2] += b * w11;
        }
        x += sx;
        y += sy;
    }
}

/// Stamps a crisp glowing circular vertex with a soft radial halo onto the HDR buffer.
fn splat_glow_vertex(
    hdr: &mut [f32],
    w: usize,
    h: usize,
    cx: f32,
    cy: f32,
    radius: f32,
    r: f32,
    g: f32,
    b: f32,
    alpha: f32,
) {
    let halo_r = (radius * 2.55).clamp(2.2, 7.5);
    let min_x = ((cx - halo_r).floor() as i32).max(0);
    let max_x = ((cx + halo_r).ceil() as i32).min(w as i32 - 1);
    let min_y = ((cy - halo_r).floor() as i32).max(0);
    let max_y = ((cy + halo_r).ceil() as i32).min(h as i32 - 1);
    if min_x > max_x || min_y > max_y {
        return;
    }

    let inv_core_sq = 1.0 / (radius * radius * 0.72).max(0.25);
    let inv_halo_sq = 1.0 / (halo_r * halo_r);

    for py in min_y..=max_y {
        let dy = (py as f32 + 0.5) - cy;
        let dy2 = dy * dy;
        let row = (py as usize) * w;
        for px in min_x..=max_x {
            let dx = (px as f32 + 0.5) - cx;
            let d2 = dx * dx + dy2;
            let norm_h = d2 * inv_halo_sq;
            if norm_h >= 1.0 {
                continue;
            }
            let halo = (1.0 - norm_h).powi(2) * 0.34;
            let core = (1.0 - (d2 * inv_core_sq).min(1.0)).powi(2);
            let w_tot = (core * 0.92 + halo) * alpha;
            let idx = (row + (px as usize)) * 3;
            let hi = core * 0.24 * alpha;
            hdr[idx] += r * w_tot + 255.0 * hi;
            hdr[idx + 1] += g * w_tot + 235.0 * hi;
            hdr[idx + 2] += b * w_tot + 225.0 * hi;
        }
    }
}

fn apply_fast_box_blur(rgba: &mut [u8], w: usize, h: usize, radius: usize) {
    let mut tmp = rgba.to_vec();
    let r = radius as isize;
    let count = (2 * r + 1) as u32;
    for y in 0..h {
        let row = y * w * 4;
        for x in 0..w {
            let (mut sr, mut sg, mut sb) = (0u32, 0u32, 0u32);
            for dx in -r..=r {
                let xx = ((x as isize + dx).clamp(0, w as isize - 1)) as usize;
                let idx = row + xx * 4;
                sr += rgba[idx] as u32;
                sg += rgba[idx + 1] as u32;
                sb += rgba[idx + 2] as u32;
            }
            let didx = row + x * 4;
            tmp[didx] = (sr / count) as u8;
            tmp[didx + 1] = (sg / count) as u8;
            tmp[didx + 2] = (sb / count) as u8;
        }
    }
    for y in 0..h {
        for x in 0..w {
            let (mut sr, mut sg, mut sb) = (0u32, 0u32, 0u32);
            for dy in -r..=r {
                let yy = ((y as isize + dy).clamp(0, h as isize - 1)) as usize;
                let idx = (yy * w + x) * 4;
                sr += tmp[idx] as u32;
                sg += tmp[idx + 1] as u32;
                sb += tmp[idx + 2] as u32;
            }
            let didx = (y * w + x) * 4;
            rgba[didx] = (sr / count) as u8;
            rgba[didx + 1] = (sg / count) as u8;
            rgba[didx + 2] = (sb / count) as u8;
        }
    }
}

// ============================================================================
// PS4-INSPIRED AMBIENT HOME SCREEN THEME MUSIC SYNTHESIZER (STEREO DSP)
// ============================================================================

const PS4_BAR_SECS: f32 = 4.8;
const PS4_CHORDS: [[f32; 5]; 8] = [
    // 0: EbMaj9  (Eb2, Bb2, F3, G3, D4)
    [77.78, 116.54, 174.61, 196.00, 293.66],
    // 1: Cm9     (C2, G2, D3, Eb3, Bb3)
    [65.41, 98.00, 146.83, 155.56, 233.08],
    // 2: AbMaj9  (Ab2, Eb3, G3, Bb3, C4)
    [103.83, 155.56, 196.00, 233.08, 261.63],
    // 3: Bb6add9 (Bb2, F3, G3, C4, D4)
    [116.54, 174.61, 196.00, 261.63, 293.66],
    // 4: Gm9     (G2, D3, F3, A3, Bb3)
    [98.00, 146.83, 174.61, 220.00, 233.08],
    // 5: Cm11    (C2, G2, Bb2, D3, F3)
    [65.41, 98.00, 116.54, 146.83, 174.61],
    // 6: AbMaj7#11 Lydian float (Ab2, Eb3, G3, C4, D4)
    [103.83, 155.56, 196.00, 261.63, 293.66],
    // 7: Bbadd9  (Bb2, F3, C4, D4, G4)
    [116.54, 174.61, 261.63, 293.66, 392.00],
];

const PS4_CHIME_PATTERNS: [[(f32, f32, f32, f32); 4]; 8] = [
    [(0.30, 349.23, 0.72, -0.42), (1.45, 392.00, 0.62, 0.35), (2.55, 587.33, 0.78, -0.22), (3.70, 466.16, 0.56, 0.48)],
    [(0.35, 311.13, 0.68, 0.38), (1.60, 392.00, 0.60, -0.45), (2.75, 466.16, 0.70, 0.25), (3.90, 587.33, 0.52, -0.30)],
    [(0.28, 392.00, 0.74, -0.35), (1.38, 523.25, 0.68, 0.42), (2.60, 622.25, 0.76, -0.18), (3.85, 466.16, 0.58, 0.40)],
    [(0.40, 349.23, 0.65, 0.44), (1.55, 392.00, 0.62, -0.32), (2.70, 523.25, 0.72, 0.28), (3.80, 587.33, 0.64, -0.40)],
    [(0.32, 440.00, 0.70, -0.46), (1.50, 466.16, 0.64, 0.34), (2.65, 587.33, 0.76, -0.24), (3.75, 698.46, 0.55, 0.45)],
    [(0.35, 349.23, 0.68, 0.36), (1.48, 392.00, 0.60, -0.42), (2.62, 466.16, 0.70, 0.22), (3.88, 587.33, 0.56, -0.36)],
    [(0.25, 523.25, 0.74, -0.38), (1.42, 587.33, 0.70, 0.45), (2.55, 783.99, 0.62, -0.20), (3.78, 622.25, 0.64, 0.36)],
    [(0.36, 587.33, 0.70, 0.40), (1.58, 523.25, 0.64, -0.34), (2.80, 392.00, 0.62, 0.28), (3.95, 349.23, 0.54, -0.44)],
];

#[derive(Clone, Copy, Default)]
struct ChimeVoice {
    active: bool,
    freq: f32,
    phase_c: f32,
    phase_m1: f32,
    phase_m2: f32,
    age: f32,
    vel: f32,
    pan_l: f32,
    pan_r: f32,
}

struct DampedComb {
    buf: Vec<f32>,
    idx: usize,
    filter_store: f32,
    feedback: f32,
    damp1: f32,
    damp2: f32,
}

impl DampedComb {
    fn new(delay_samples: usize, feedback: f32, damp: f32) -> Self {
        Self {
            buf: vec![0.0; delay_samples.max(16)],
            idx: 0,
            filter_store: 0.0,
            feedback,
            damp1: damp,
            damp2: 1.0 - damp,
        }
    }

    #[inline]
    fn process(&mut self, input: f32) -> f32 {
        let output = self.buf[self.idx];
        let mut fs = output * self.damp2 + self.filter_store * self.damp1;
        if fs.abs() < 1e-18 {
            fs = 0.0;
        }
        self.filter_store = fs;
        let mut next = input + fs * self.feedback;
        if next.abs() < 1e-18 {
            next = 0.0;
        }
        self.buf[self.idx] = next;
        self.idx += 1;
        if self.idx >= self.buf.len() {
            self.idx = 0;
        }
        output
    }
}

struct SchroederAllpass {
    buf: Vec<f32>,
    idx: usize,
    gain: f32,
}

impl SchroederAllpass {
    fn new(delay_samples: usize, gain: f32) -> Self {
        Self {
            buf: vec![0.0; delay_samples.max(8)],
            idx: 0,
            gain,
        }
    }

    #[inline]
    fn process(&mut self, input: f32) -> f32 {
        let delayed = self.buf[self.idx];
        let mut v = input + self.gain * delayed;
        if v.abs() < 1e-18 {
            v = 0.0;
        }
        let out = delayed - self.gain * v;
        self.buf[self.idx] = v;
        self.idx += 1;
        if self.idx >= self.buf.len() {
            self.idx = 0;
        }
        out
    }
}

struct StereoAmbientReverb {
    combs_l: [DampedComb; 4],
    combs_r: [DampedComb; 4],
    ap_l: [SchroederAllpass; 2],
    ap_r: [SchroederAllpass; 2],
    delay_l: Vec<f32>,
    delay_r: Vec<f32>,
    dl_idx: usize,
    dr_idx: usize,
    dl_lp: f32,
    dr_lp: f32,
}

impl StereoAmbientReverb {
    fn new(sr: u32) -> Self {
        let s = (sr as f32) / 48_000.0;
        let comb_ms = [29.7_f32, 37.1, 41.1, 43.7];
        let ap_ms = [5.0_f32, 1.7];
        let sr_f = sr as f32;

        let combs_l = [
            DampedComb::new((comb_ms[0] * 0.001 * sr_f) as usize, 0.82, 0.36),
            DampedComb::new((comb_ms[1] * 0.001 * sr_f) as usize, 0.82, 0.36),
            DampedComb::new((comb_ms[2] * 0.001 * sr_f) as usize, 0.81, 0.38),
            DampedComb::new((comb_ms[3] * 0.001 * sr_f) as usize, 0.81, 0.38),
        ];
        let combs_r = [
            DampedComb::new(((comb_ms[0] + 1.15) * 0.001 * sr_f) as usize, 0.82, 0.36),
            DampedComb::new(((comb_ms[1] + 1.23) * 0.001 * sr_f) as usize, 0.82, 0.36),
            DampedComb::new(((comb_ms[2] + 1.07) * 0.001 * sr_f) as usize, 0.81, 0.38),
            DampedComb::new(((comb_ms[3] + 1.31) * 0.001 * sr_f) as usize, 0.81, 0.38),
        ];
        let ap_l = [
            SchroederAllpass::new((ap_ms[0] * 0.001 * sr_f) as usize, 0.5),
            SchroederAllpass::new((ap_ms[1] * 0.001 * sr_f) as usize, 0.5),
        ];
        let ap_r = [
            SchroederAllpass::new(((ap_ms[0] + 0.42) * 0.001 * sr_f) as usize, 0.5),
            SchroederAllpass::new(((ap_ms[1] + 0.31) * 0.001 * sr_f) as usize, 0.5),
        ];

        let dl_len = ((18_240.0 * s) as usize).max(256);
        let dr_len = ((25_440.0 * s) as usize).max(256);

        Self {
            combs_l,
            combs_r,
            ap_l,
            ap_r,
            delay_l: vec![0.0; dl_len],
            delay_r: vec![0.0; dr_len],
            dl_idx: 0,
            dr_idx: 0,
            dl_lp: 0.0,
            dr_lp: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, pad_l: f32, pad_r: f32, chime_l: f32, chime_r: f32) -> (f32, f32) {
        let echo_l = self.delay_l[self.dl_idx];
        let echo_r = self.delay_r[self.dr_idx];
        self.dl_lp = self.dl_lp * 0.72 + echo_l * 0.28;
        self.dr_lp = self.dr_lp * 0.72 + echo_r * 0.28;
        self.delay_l[self.dl_idx] = chime_l * 0.42 + self.dr_lp * 0.34;
        self.delay_r[self.dr_idx] = chime_r * 0.42 + self.dl_lp * 0.34;
        self.dl_idx = (self.dl_idx + 1) % self.delay_l.len();
        self.dr_idx = (self.dr_idx + 1) % self.delay_r.len();

        let rev_in_l = pad_l * 0.52 + (chime_l + echo_l * 0.55) * 0.75;
        let rev_in_r = pad_r * 0.52 + (chime_r + echo_r * 0.55) * 0.75;

        let mut acc_l = 0.0_f32;
        let mut acc_r = 0.0_f32;
        for c in &mut self.combs_l {
            acc_l += c.process(rev_in_l);
        }
        for c in &mut self.combs_r {
            acc_r += c.process(rev_in_r);
        }
        let mut wet_l = acc_l * 0.25;
        let mut wet_r = acc_r * 0.25;
        for ap in &mut self.ap_l {
            wet_l = ap.process(wet_l);
        }
        for ap in &mut self.ap_r {
            wet_r = ap.process(wet_r);
        }

        let out_l = pad_l * 0.58 + chime_l * 0.55 + echo_l * 0.32 + wet_l * 0.52;
        let out_r = pad_r * 0.58 + chime_r * 0.55 + echo_r * 0.32 + wet_r * 0.52;
        (out_l, out_r)
    }
}

struct Ps4AmbientSynth {
    sample_rate: u32,
    song_time: f64,
    env_gain: f32,
    fade_in_elapsed: f32,
    fade_in_dur: f32,
    fade_in_start_gain: f32,
    fading_out: bool,
    fade_out_elapsed: f32,
    fade_out_dur: f32,
    fade_out_start_gain: f32,
    cur_bar: usize,
    prev_bar: usize,
    bar_elapsed: f32,
    next_chime_idx: usize,
    pad_curr_l: [f32; 5],
    pad_curr_r: [f32; 5],
    pad_prev_l: [f32; 5],
    pad_prev_r: [f32; 5],
    shimmer_phases: [f32; 3],
    pad_lp_l: f32,
    pad_lp_r: f32,
    chimes: [ChimeVoice; 10],
    reverb: StereoAmbientReverb,
}

impl Ps4AmbientSynth {
    fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(8_000);
        Self {
            sample_rate: sr,
            song_time: 0.0,
            env_gain: 0.0,
            fade_in_elapsed: 0.0,
            fade_in_dur: 1.85,
            fade_in_start_gain: 0.0,
            fading_out: false,
            fade_out_elapsed: 0.0,
            fade_out_dur: 1.40,
            fade_out_start_gain: 1.0,
            cur_bar: 0,
            prev_bar: 7,
            bar_elapsed: 0.0,
            next_chime_idx: 0,
            pad_curr_l: [0.0; 5],
            pad_curr_r: [0.0; 5],
            pad_prev_l: [0.0; 5],
            pad_prev_r: [0.0; 5],
            shimmer_phases: [0.0; 3],
            pad_lp_l: 0.0,
            pad_lp_r: 0.0,
            chimes: [ChimeVoice::default(); 10],
            reverb: StereoAmbientReverb::new(sr),
        }
    }

    fn ensure_sample_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.max(8_000);
        if sr != self.sample_rate {
            self.sample_rate = sr;
            self.reverb = StereoAmbientReverb::new(sr);
        }
    }

    fn trigger_fade_in(&mut self) {
        self.fading_out = false;
        self.fade_in_start_gain = self.env_gain;
        self.fade_in_elapsed = 0.0;
        self.fade_in_dur = 1.65;
    }

    fn begin_fade_out(&mut self, dur_secs: f32) {
        if !self.fading_out {
            self.fading_out = true;
            self.fade_out_elapsed = 0.0;
            self.fade_out_dur = dur_secs.max(0.15);
            self.fade_out_start_gain = self.env_gain;
        }
    }

    fn cancel_fade_out(&mut self) {
        if self.fading_out {
            self.fading_out = false;
            self.fade_in_start_gain = self.env_gain;
            self.fade_in_elapsed = 0.0;
            self.fade_in_dur = 1.25;
        }
    }

    fn spawn_chime(&mut self, freq: f32, vel: f32, pan: f32) {
        let slot = self
            .chimes
            .iter()
            .position(|v| !v.active)
            .unwrap_or_else(|| {
                self.chimes
                    .iter()
                    .enumerate()
                    .max_by(|a, b| a.1.age.total_cmp(&b.1.age))
                    .map(|(i, _)| i)
                    .unwrap_or(0)
            });
        let p = (pan.clamp(-1.0, 1.0) + 1.0) * 0.5;
        let angle = p * std::f32::consts::FRAC_PI_2;
        self.chimes[slot] = ChimeVoice {
            active: true,
            freq,
            phase_c: 0.0,
            phase_m1: 0.0,
            phase_m2: 0.0,
            age: 0.0,
            vel,
            pan_l: angle.cos(),
            pan_r: angle.sin(),
        };
    }

    fn render_stereo_i16(&mut self, num_frames: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(num_frames * 4);
        let sr = self.sample_rate as f32;
        let dt = 1.0 / sr;
        let shimmer_freqs = [622.25_f32, 932.33_f32, 698.46_f32];

        for _ in 0..num_frames {
            self.song_time += dt as f64;
            self.bar_elapsed += dt;
            if self.bar_elapsed >= PS4_BAR_SECS {
                self.bar_elapsed -= PS4_BAR_SECS;
                self.prev_bar = self.cur_bar;
                self.cur_bar = (self.cur_bar + 1) % PS4_CHORDS.len();
                self.pad_prev_l = self.pad_curr_l;
                self.pad_prev_r = self.pad_curr_r;
                self.next_chime_idx = 0;
            }

            let pattern = &PS4_CHIME_PATTERNS[self.cur_bar];
            while self.next_chime_idx < pattern.len()
                && self.bar_elapsed >= pattern[self.next_chime_idx].0
            {
                let (_, freq, vel, pan) = pattern[self.next_chime_idx];
                self.spawn_chime(freq, vel, pan);
                self.next_chime_idx += 1;
            }

            // Update smooth ease-in / ease-out envelope
            if self.fading_out {
                self.fade_out_elapsed = (self.fade_out_elapsed + dt).min(self.fade_out_dur);
                let u = (self.fade_out_elapsed / self.fade_out_dur).clamp(0.0, 1.0);
                let curve = (1.0 - u).powf(2.2);
                self.env_gain = if u >= 0.9999 {
                    0.0
                } else {
                    self.fade_out_start_gain * curve
                };
            } else {
                self.fade_in_elapsed = (self.fade_in_elapsed + dt).min(self.fade_in_dur);
                let u = (self.fade_in_elapsed / self.fade_in_dur).clamp(0.0, 1.0);
                let ease = smoothstep(u);
                let curve = ease * ease;
                self.env_gain = self.fade_in_start_gain + (1.0 - self.fade_in_start_gain) * curve;
            }

            let t_s = self.song_time as f32;
            let xfade = (self.bar_elapsed / 1.5).clamp(0.0, 1.0);
            let curr_w = 0.5 - 0.5 * (xfade * std::f32::consts::PI).cos();
            let prev_w = 1.0 - curr_w;

            let c_curr = &PS4_CHORDS[self.cur_bar];
            let c_prev = &PS4_CHORDS[self.prev_bar];

            let breath = 0.82 + 0.18 * (t_s * 0.34).sin();
            let mut pad_l = 0.0_f32;
            let mut pad_r = 0.0_f32;

            for v in 0..5 {
                let amp = match v {
                    0 => 0.24 * (0.78 + 0.22 * (t_s * 0.28).sin()),
                    1 => 0.14,
                    2 => 0.13,
                    3 => 0.12,
                    _ => 0.10,
                };
                let detune = if v == 0 {
                    0.0006
                } else {
                    0.0022 + (v as f32) * 0.00035
                };

                let fc = c_curr[v];
                self.pad_curr_l[v] = (self.pad_curr_l[v] + TAU * fc * (1.0 - detune) * dt) % TAU;
                self.pad_curr_r[v] = (self.pad_curr_r[v] + TAU * fc * (1.0 + detune) * dt) % TAU;
                let sc_l = warm_pad_wave(self.pad_curr_l[v], v == 0);
                let sc_r = warm_pad_wave(self.pad_curr_r[v], v == 0);

                let fp = c_prev[v];
                self.pad_prev_l[v] = (self.pad_prev_l[v] + TAU * fp * (1.0 - detune) * dt) % TAU;
                self.pad_prev_r[v] = (self.pad_prev_r[v] + TAU * fp * (1.0 + detune) * dt) % TAU;
                let sp_l = warm_pad_wave(self.pad_prev_l[v], v == 0);
                let sp_r = warm_pad_wave(self.pad_prev_r[v], v == 0);

                let vl = (sc_l * curr_w + sp_l * prev_w) * amp;
                let vr = (sc_r * curr_w + sp_r * prev_w) * amp;

                let (wl, wr) = match v {
                    0 => (1.0, 1.0),
                    1 => (1.12, 0.88),
                    2 => (0.86, 1.14),
                    3 => (1.15, 0.85),
                    _ => (0.88, 1.12),
                };
                pad_l += vl * wl;
                pad_r += vr * wr;
            }

            // Gently warm/darken the lowpass filter as volume eases out
            let lp_scale = if self.fading_out {
                0.55 + 0.45 * self.env_gain
            } else {
                0.70 + 0.30 * self.env_gain
            };
            let cutoff = (760.0 + 340.0 * (t_s * 0.19).sin()) * lp_scale;
            let lp_alpha = (TAU * cutoff * dt).clamp(0.01, 0.45);
            self.pad_lp_l += lp_alpha * (pad_l * breath - self.pad_lp_l);
            self.pad_lp_r += lp_alpha * (pad_r * breath - self.pad_lp_r);

            let mut shim_l = 0.0_f32;
            let mut shim_r = 0.0_f32;
            for i in 0..3 {
                self.shimmer_phases[i] =
                    (self.shimmer_phases[i] + TAU * shimmer_freqs[i] * dt) % TAU;
                let env = (0.5
                    + 0.5 * (t_s * (0.11 + (i as f32) * 0.04) + (i as f32) * 2.1).sin())
                .powi(2);
                let s = self.shimmer_phases[i].sin() * env * 0.022;
                if i % 2 == 0 {
                    shim_l += s * 1.15;
                    shim_r += s * 0.85;
                } else {
                    shim_l += s * 0.85;
                    shim_r += s * 1.15;
                }
            }

            let mut chime_l = 0.0_f32;
            let mut chime_r = 0.0_f32;
            for voice in &mut self.chimes {
                if !voice.active {
                    continue;
                }
                voice.age += dt;
                if voice.age > 6.5 {
                    voice.active = false;
                    continue;
                }
                voice.phase_c = (voice.phase_c + TAU * voice.freq * dt) % TAU;
                voice.phase_m1 = (voice.phase_m1 + TAU * voice.freq * 2.0 * dt) % TAU;
                voice.phase_m2 = (voice.phase_m2 + TAU * voice.freq * 3.0 * dt) % TAU;

                let atk = (voice.age / 0.022).min(1.0);
                let decay = (-voice.age * 0.58).exp();
                let env = atk * atk * decay * voice.vel * 0.23;

                let mod1 = 0.82 * (-voice.age * 3.6).exp();
                let mod2 = 0.28 * (-voice.age * 6.4).exp();
                let sample =
                    (voice.phase_c + mod1 * voice.phase_m1.sin() + mod2 * voice.phase_m2.sin())
                        .sin()
                        * env;

                chime_l += sample * voice.pan_l;
                chime_r += sample * voice.pan_r;
            }

            let (wet_l, wet_r) = self.reverb.process(
                self.pad_lp_l + shim_l,
                self.pad_lp_r + shim_r,
                chime_l,
                chime_r,
            );

            let out_l = (wet_l * self.env_gain * 0.72).tanh() * 0.78;
            let out_r = (wet_r * self.env_gain * 0.72).tanh() * 0.78;

            let il = (out_l * 32767.0).clamp(-32767.0, 32767.0) as i16;
            let ir = (out_r * 32767.0).clamp(-32767.0, 32767.0) as i16;
            out.extend_from_slice(&il.to_le_bytes());
            out.extend_from_slice(&ir.to_le_bytes());
        }

        out
    }
}

#[inline]
fn warm_pad_wave(phase: f32, sub_only: bool) -> f32 {
    if sub_only {
        phase.sin()
    } else {
        0.72 * phase.sin() + 0.20 * (phase * 2.0).sin() + 0.08 * (phase * 3.0).sin()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertex_wave_uses_crimson_and_skin_palette_without_blue_dominance() {
        let mut sim = PhoneSimulator::new();
        // Advance past smooth ease-in transition so crimson & skin-tone vertex fields are bright
        sim.start_elapsed = 3.0;
        sim.wave_phase = 2.4;
        let (w, h, rgba) = sim.render_next_frame();
        assert_eq!(w as usize, SIM_W);
        assert_eq!(h as usize, SIM_H);
        assert_eq!(rgba.len(), SIM_W * SIM_H * 4);

        let mut sum_r = 0u64;
        let mut sum_g = 0u64;
        let mut sum_b = 0u64;
        let mut bright_warm_pixels = 0usize;
        let mut blue_dominant_pixels = 0usize;

        for px in rgba.chunks_exact(4) {
            let (r, g, b, a) = (px[0], px[1], px[2], px[3]);
            assert_eq!(a, 255);
            sum_r += r as u64;
            sum_g += g as u64;
            sum_b += b as u64;
            if r > 90 && r > b.saturating_add(25) {
                bright_warm_pixels += 1;
            }
            if b > r.saturating_add(15) && b > g.saturating_add(15) {
                blue_dominant_pixels += 1;
            }
        }

        assert_eq!(
            blue_dominant_pixels, 0,
            "Test Camera frame should have zero blue-dominant pixels"
        );
        assert!(
            sum_r * 10 > sum_b * 16,
            "Red/warm channels ({sum_r}) should strongly exceed blue ({sum_b})"
        );
        assert!(
            bright_warm_pixels > 5_000,
            "Glowing crimson & warm skin-tone vertex wave should be clearly visible ({bright_warm_pixels} warm px)"
        );
        assert!(sum_g > 0);
    }

    #[test]
    fn ps4_ambient_synth_produces_clean_stereo_audio_without_clipping() {
        let mut sim = PhoneSimulator::new();
        let mut peak = 0i32;
        let mut energy_l = 0.0f64;
        let mut energy_r = 0.0f64;
        let mut diff_lr = 0.0f64;

        for _ in 0..150 {
            let pcm = sim.next_audio_chunk_stereo(960, 48_000);
            assert_eq!(pcm.len(), 960 * 4);
            for frame in pcm.chunks_exact(4) {
                let l = i16::from_le_bytes([frame[0], frame[1]]) as i32;
                let r = i16::from_le_bytes([frame[2], frame[3]]) as i32;
                peak = peak.max(l.abs()).max(r.abs());
                energy_l += (l as f64) * (l as f64);
                energy_r += (r as f64) * (r as f64);
                diff_lr += ((l - r) as f64).abs();
            }
        }

        let rms_l = (energy_l / 144_000.0).sqrt();
        let rms_r = (energy_r / 144_000.0).sqrt();
        assert!(
            rms_l > 500.0 && rms_r > 500.0,
            "Ambient music should be clearly audible (rms L={rms_l:.1}, R={rms_r:.1})"
        );
        assert!(
            peak < 31_500,
            "Soft limiter should keep peak well below digital clipping (peak={peak})"
        );
        assert!(
            diff_lr > 10_000.0,
            "Stereo reverb & detuned pad should produce rich stereo width"
        );
    }

    #[test]
    fn idle_silk_frame_matches_simulator_start_and_stop_transitions_smoothly() {
        let (iw, ih, idle_rgba) = PhoneSimulator::render_idle_silk_frame();
        let mut sim = PhoneSimulator::new();
        let (sw, sh, start_rgba) = sim.render_next_frame();
        assert_eq!((iw, ih), (sw, sh));
        assert_eq!(
            idle_rgba, start_rgba,
            "First frame of Test Camera must match idle No Signal wave pixel-for-pixel"
        );

        // Ramp up past ease-in
        for _ in 0..70 {
            sim.start_elapsed += 0.033;
            let _ = sim.next_audio_chunk_stereo(960, 48_000);
        }
        let _ = sim.render_next_frame();
        assert!(
            sim.vertex_fade > 0.9,
            "Vertex fade should reach >0.9 after ease-in (got {})",
            sim.vertex_fade
        );

        // Trigger smooth stop transition (audio fades over 1.40s = 70 chunks of 960 frames @ 48kHz)
        sim.begin_stop_transition();
        assert!(sim.is_stopping());
        for _ in 0..80 {
            sim.stop_elapsed += 0.030;
            let _ = sim.next_audio_chunk_stereo(960, 48_000);
        }
        let _ = sim.render_next_frame();
        assert!(
            sim.is_stop_complete(),
            "Stop transition should complete smoothly within 1.8s"
        );
        assert_eq!(
            sim.vertex_fade, 0.0,
            "Vertices should fade completely to zero on stop"
        );
        assert_eq!(
            sim.stop_progress(),
            1.0,
            "Stop progress should settle at 1.0"
        );

        // Audio should ease out smoothly to pure silence at end of fade-out
        let tail_pcm = sim.next_audio_chunk_stereo(480, 48_000);
        let tail_peak = tail_pcm
            .chunks_exact(2)
            .map(|b| (i16::from_le_bytes([b[0], b[1]]) as i32).abs())
            .max()
            .unwrap_or(0);
        assert_eq!(
            tail_peak, 0,
            "Audio tail after fade-out should be pure silence (got peak={tail_peak})"
        );
    }
}
