//! Built-in realistic Android Multi-Camera Simulator for immediate end-to-end testing
//! of Desktop UI, Camera2 controls, DirectShow Virtual Camera, and WASAPI audio output.
//!
//! Renders a clean Y2K broadcast calibration chart (SMPTE color bars + subtle perspective
//! studio grid + smooth motion verification bar — no distracting floating/flickering orb).

use freecam_protocol::camera::{
    ActiveCameraState, CameraCommand, CameraLensInfo, DeviceCapabilities, ExposureMode, FocusMode,
    LensFacing, StabilizationMode, StreamTelemetry, VideoCodec, VideoProfile, WhiteBalanceMode,
};

pub struct PhoneSimulator {
    pub capabilities: DeviceCapabilities,
    pub state: ActiveCameraState,
    frame_counter: u64,
    audio_phase: f32,
    focus_point: Option<(f32, f32)>,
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
            fps: 60,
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
            audio_channels: 1,
            cameras,
            active_state: state.clone(),
        };

        Self {
            capabilities,
            state,
            frame_counter: 0,
            audio_phase: 0.0,
            focus_point: None,
        }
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
                self.focus_point = Some((norm_x.clamp(0.0, 1.0), norm_y.clamp(0.0, 1.0)));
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
            CameraCommand::SetAudioEnabled { enabled } => self.state.audio_enabled = enabled,
            CameraCommand::RequestKeyframe => {}
        }
    }

    /// Generates a rock-steady 16:9 SMPTE broadcast camera calibration chart
    /// that reacts smoothly to Zoom, Exposure/ISO/Shutter, White Balance Kelvin, Torch, and Lens.
    pub fn render_next_frame(&mut self) -> (u32, u32, Vec<u8>) {
        self.frame_counter = self.frame_counter.wrapping_add(1);
        let w = 960u32;
        let h = 540u32;
        let mut rgba = vec![255u8; (w * h * 4) as usize];

        let zoom = self.state.zoom_ratio.clamp(0.5, 10.0);

        let exposure_gain = match self.state.exposure_mode {
            ExposureMode::Auto => 1.0 + (self.state.ev_compensation as f32) * 0.06,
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
            WhiteBalanceMode::Incandescent => (0.86, 0.96, 1.18),
            WhiteBalanceMode::Fluorescent => (0.95, 1.08, 1.02),
            WhiteBalanceMode::Shade => (1.14, 1.02, 0.88),
            WhiteBalanceMode::ManualKelvin => {
                let k = (self.state.manual_kelvin as f32).clamp(2500.0, 9000.0);
                let norm = (k - 5500.0) / 3500.0;
                ((1.0 + norm * 0.25).clamp(0.7, 1.35), 1.0, (1.0 - norm * 0.25).clamp(0.7, 1.35))
            }
        };

        // Subtle distinct lens tint in top studio band
        let (band_r, band_g, band_b) = match self.state.physical_id.as_deref() {
            Some("3") => (38.0f32, 68.0, 118.0), // Ultra-Wide cobalt
            Some("4") => (64.0, 48.0, 98.0),    // Telephoto slate-violet
            None => (32.0, 82.0, 74.0),         // Front teal
            _ => (30.0, 56.0, 92.0),            // Main 24mm Y2K steel-blue
        };

        let t = (self.frame_counter as f32) * 0.04;
        let stab_jitter = match self.state.stabilization {
            StabilizationMode::Off => ((t * 4.7).sin() * 6.0, (t * 3.9).cos() * 4.0),
            _ => (0.0, 0.0),
        };

        let cx = (w as f32) * 0.5 + stab_jitter.0;
        let cy = (h as f32) * 0.5 + stab_jitter.1;
        let bar_pos = ((self.frame_counter * 6) % (w as u64)) as u32;

        for y in 0..h {
            let fy = y as f32;
            let v = (fy - cy) / ((h as f32) * 0.5 / zoom);
            let row_off = (y * w * 4) as usize;

            for x in 0..w {
                let fx = x as f32;
                let u = (fx - cx) / ((w as f32) * 0.5 / zoom);

                let (mut r, mut g, mut b): (f32, f32, f32) = if y >= h * 72 / 100 && y < h * 92 / 100 {
                    // Classic 7-column SMPTE broadcast color bars
                    let seg = (x * 7) / w;
                    match seg {
                        0 => (210.0, 214.0, 220.0),
                        1 => (216.0, 198.0, 42.0),
                        2 => (42.0, 188.0, 212.0),
                        3 => (52.0, 178.0, 86.0),
                        4 => (182.0, 64.0, 186.0),
                        5 => (204.0, 58.0, 58.0),
                        _ => (34.0, 96.0, 214.0),
                    }
                } else if y >= h * 92 / 100 {
                    // Smooth 60fps timing verification bar (proves live 60fps smoothness!)
                    let dist = x.abs_diff(bar_pos);
                    if dist < 44 {
                        (0.0, 118.0, 235.0)
                    } else {
                        let step = ((x * 10) / w) as f32 * 22.0 + 18.0;
                        (step, step, step)
                    }
                } else {
                    // Clean zoomed architectural studio calibration grid
                    let gx = ((u * 6.0).floor() as i32) & 1;
                    let gy = ((v * 4.0).floor() as i32) & 1;
                    let tile = if (gx ^ gy) == 0 { 1.0 } else { 0.88 };
                    let grad = 0.78 + (1.0 - fy / (h as f32)) * 0.35;
                    (band_r * tile * grad, band_g * tile * grad, band_b * tile * grad)
                };

                // Thin crisp horizontal divider above SMPTE bars
                if y == h * 72 / 100 || y == h * 92 / 100 {
                    r = 185.0;
                    g = 196.0;
                    b = 210.0;
                }

                let idx = row_off + (x as usize) * 4;
                rgba[idx] = (r * exposure_gain * wb_r).clamp(0.0, 255.0) as u8;
                rgba[idx + 1] = (g * exposure_gain * wb_g).clamp(0.0, 255.0) as u8;
                rgba[idx + 2] = (b * exposure_gain * wb_b).clamp(0.0, 255.0) as u8;
                rgba[idx + 3] = 255;
            }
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
            let wu = w as usize;
            let hu = h as usize;
            for by in (0..hu).step_by(block) {
                for bx in (0..wu).step_by(block) {
                    let sidx = (by * wu + bx) * 4;
                    let (sr, sg, sb) = (rgba[sidx], rgba[sidx + 1], rgba[sidx + 2]);
                    let y_end = (by + block).min(hu);
                    let x_end = (bx + block).min(wu);
                    for yy in by..y_end {
                        for xx in bx..x_end {
                            let idx = (yy * wu + xx) * 4;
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
                apply_fast_box_blur(&mut rgba, w as usize, h as usize, blur_r);
            }
        }

        (w, h, rgba)
    }

    /// Generates 20ms of gentle 48kHz mono PCM i16 test audio when audio is enabled.
    pub fn next_audio_chunk(&mut self) -> Vec<u8> {
        let samples = 960usize;
        let mut out = Vec::with_capacity(samples * 2);
        let freq = 220.0f32;
        for _ in 0..samples {
            self.audio_phase += 2.0 * std::f32::consts::PI * freq / 48_000.0;
            if self.audio_phase > 2.0 * std::f32::consts::PI {
                self.audio_phase -= 2.0 * std::f32::consts::PI;
            }
            let envelope = ((self.frame_counter as f32 * 0.08).sin().max(0.0)) * 0.06;
            let sample = (self.audio_phase.sin() * envelope * 32767.0) as i16;
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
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
