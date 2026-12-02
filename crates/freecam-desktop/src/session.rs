//! Background async session manager bridging UI <-> Transport <-> VideoDecoder <-> VCam SHM <-> Audio.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use freecam_protocol::DEFAULT_DISCOVERY_PORT;
use freecam_protocol::camera::{
    ActiveCameraState, CameraCommand, DeviceCapabilities, ExposureMode, FocusMode,
    StabilizationMode, StreamTelemetry, WhiteBalanceMode,
};
use freecam_protocol::frame::{PacketType, WireFrame, WireVideoCodec, frame_flags};
use freecam_protocol::relay::PeerRole;
use freecam_protocol::shm::{SHM_FORMAT_NV12, VCAM_FLAG_FLIP_V, VCAM_FLAG_MIRROR_H};
use freecam_transport::direct::{accept_reverse_phone, connect_direct, local_lan_ipv4};
use freecam_transport::discovery::{DiscoveredPhone, DiscoveryRegistry};
use freecam_transport::framing::now_micros;
use freecam_transport::public_net::{PublicRoute, connect_public_network};
use freecam_transport::usb::{AdbDevice, list_adb_devices, remove_adb_forward, setup_adb_forward};
use freecam_vcam::shm_io::{SharedFrameReader, SharedFrameWriter};

use crate::audio_output::{AudioOutputEngine, AudioPusher};
use crate::simulator::PhoneSimulator;
use crate::video_decoder::{
    DecodedFrame, VideoDecoder, apply_white_balance_rgba, transform_decoded_frame,
    transform_rgba_into, transformed_dims,
};

/// Advises Windows to trim unused pages from the process working set (e.g. cold GPU shader JIT pages).
pub fn trim_working_set() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Memory::{
            SETPROCESSWORKINGSETSIZEEX_FLAGS, SetProcessWorkingSetSizeEx,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;
        let _ = SetProcessWorkingSetSizeEx(
            GetCurrentProcess(),
            usize::MAX,
            usize::MAX,
            SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
        );
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ConnectOptions {
    pub video_enabled: bool,
    pub audio_enabled: bool,
    pub target_fps: u32,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self {
            video_enabled: true,
            audio_enabled: true,
            target_fps: 30,
        }
    }
}

pub fn recommended_bitrate_kbps(width: u32, height: u32, fps: u32) -> u32 {
    let pixels = (width as u64) * (height as u64);
    let base_30 = if pixels >= 3840 * 2160 {
        18_000
    } else if pixels >= 2560 * 1440 {
        10_000
    } else if pixels >= 1920 * 1080 {
        6_000
    } else {
        4_000
    };
    if fps >= 100 {
        ((base_30 as f32) * 2.35) as u32
    } else if fps >= 55 {
        ((base_30 as f32) * 1.65) as u32
    } else if fps <= 25 {
        ((base_30 as f32) * 0.85) as u32
    } else {
        base_30
    }
}

#[derive(Debug, Clone)]
pub enum ConnectTarget {
    Usb {
        serial: String,
        local_port: u16,
        remote_port: u16,
    },
    WifiDirectOrLan {
        addr: String,
        passphrase: String,
        e2ee: bool,
    },
    WifiServer {
        port: u16,
        passphrase: String,
        e2ee: bool,
    },
    PublicNetwork {
        relay_addr: String,
        room_code: String,
        passphrase: String,
    },
    Simulator,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionStatus {
    Disconnected,
    Connecting(String),
    Connected {
        peer_name: String,
        mode_badge: String,
        encrypted: bool,
    },
    Error(String),
}

pub struct SharedDesktopState {
    pub session_id: u64,
    pub status: ConnectionStatus,
    pub is_simulator: bool,
    pub sim_stopping: bool,
    pub sim_stop_progress: f32,
    pub capabilities: Option<DeviceCapabilities>,
    pub camera_state: ActiveCameraState,
    pub telemetry: StreamTelemetry,
    pub latest_preview: Option<egui::ColorImage>,
    pub frame_seq: u64,
    pub rx_fps: f32,
    pub out_fps: f32,
    pub rx_bitrate_kbps: u32,
    pub rtt_ms: f32,
    pub decoder_backend: String,
    pub vcam_active: bool,
    pub vcam_error: Option<String>,
    pub last_log: String,
}

impl Default for SharedDesktopState {
    fn default() -> Self {
        Self {
            session_id: 0,
            status: ConnectionStatus::Disconnected,
            is_simulator: false,
            sim_stopping: false,
            sim_stop_progress: 0.0,
            capabilities: None,
            camera_state: ActiveCameraState::default(),
            telemetry: StreamTelemetry::default(),
            latest_preview: None,
            frame_seq: 0,
            rx_fps: 0.0,
            out_fps: 0.0,
            rx_bitrate_kbps: 0,
            rtt_ms: 0.0,
            decoder_backend: "Ready".into(),
            vcam_active: false,
            vcam_error: None,
            last_log: "Ready".into(),
        }
    }
}

pub struct DesktopController {
    rt: tokio::runtime::Runtime,
    pub shared: Arc<Mutex<SharedDesktopState>>,
    pub discovery: DiscoveryRegistry,
    pub audio: Mutex<AudioOutputEngine>,
    audio_pusher: AudioPusher,
    pub vcam_enabled: Arc<AtomicBool>,
    pub vcam_mirror_h: Arc<AtomicBool>,
    pub vcam_flip_v: Arc<AtomicBool>,
    pub preview_visible: Arc<AtomicBool>,
    pub window_minimized: Arc<AtomicBool>,
    pub window_unfocused: Arc<AtomicBool>,
    pub manual_bitrate_kbps: Arc<AtomicU32>,
    last_user_cmd_ms: Arc<AtomicU64>,
    repaint_ctx: Arc<Mutex<Option<egui::Context>>>,
    cmd_tx: Mutex<Option<mpsc::UnboundedSender<CameraCommand>>>,
    stop_flag: Mutex<Option<Arc<AtomicBool>>>,
    graceful_stop: Mutex<Option<Arc<AtomicBool>>>,
    active_usb_forward: Mutex<Option<(String, u16)>>,
}

impl DesktopController {
    pub fn new() -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .thread_stack_size(1024 * 1024)
            .build()
            .expect("failed to build Tokio runtime");

        let discovery = DiscoveryRegistry::new();
        {
            let _guard = rt.enter();
            discovery.spawn_listener(DEFAULT_DISCOVERY_PORT);
        }

        let audio_engine = AudioOutputEngine::new();
        let audio_pusher = audio_engine.pusher();
        let audio = Mutex::new(audio_engine);
        let shared = Arc::new(Mutex::new(SharedDesktopState::default()));

        Self {
            rt,
            shared,
            discovery,
            audio,
            audio_pusher,
            vcam_enabled: Arc::new(AtomicBool::new(true)),
            vcam_mirror_h: Arc::new(AtomicBool::new(false)),
            vcam_flip_v: Arc::new(AtomicBool::new(false)),
            preview_visible: Arc::new(AtomicBool::new(true)),
            window_minimized: Arc::new(AtomicBool::new(false)),
            window_unfocused: Arc::new(AtomicBool::new(false)),
            manual_bitrate_kbps: Arc::new(AtomicU32::new(0)),
            last_user_cmd_ms: Arc::new(AtomicU64::new(0)),
            repaint_ctx: Arc::new(Mutex::new(None)),
            cmd_tx: Mutex::new(None),
            stop_flag: Mutex::new(None),
            graceful_stop: Mutex::new(None),
            active_usb_forward: Mutex::new(None),
        }
    }

    pub fn current_vcam_flags(&self) -> u32 {
        compute_vcam_flags(&self.vcam_mirror_h, &self.vcam_flip_v)
    }

    pub fn sync_vcam_flags(&self) {
        if let Ok(writer) = SharedFrameWriter::create_or_open() {
            writer.set_vcam_flags(self.current_vcam_flags());
        }
    }

    pub fn set_repaint_context(&self, ctx: egui::Context) {
        *self.repaint_ctx.lock() = Some(ctx);
    }

    pub fn scan_adb_devices(&self) -> Result<Vec<AdbDevice>, String> {
        list_adb_devices().map_err(|e| e.to_string())
    }

    pub fn discovered_wifi_phones(&self) -> Vec<DiscoveredPhone> {
        self.discovery.active_phones()
    }

    pub fn local_pc_ip(&self) -> String {
        local_lan_ipv4().unwrap_or_else(|| "127.0.0.1".to_string())
    }

    pub fn switch_next_lens(&self) {
        let next = {
            let st = self.shared.lock();
            let Some(caps) = st.capabilities.as_ref() else {
                return;
            };
            if caps.cameras.is_empty() {
                return;
            }
            let cur_idx = caps
                .cameras
                .iter()
                .position(|c| {
                    c.camera_id == st.camera_state.camera_id
                        && c.physical_id == st.camera_state.physical_id
                })
                .unwrap_or(0);
            let next_lens = &caps.cameras[(cur_idx + 1) % caps.cameras.len()];
            (next_lens.camera_id.clone(), next_lens.physical_id.clone())
        };
        self.send_command(CameraCommand::SwitchCamera {
            camera_id: next.0,
            physical_id: next.1,
        });
    }

    pub fn save_snapshot_jpg(&self) -> Result<PathBuf, String> {
        let mut rgba_buf = Vec::new();
        let (w, h) = if let Some((rw, rh, _seq, true)) =
            SharedFrameReader::try_open().and_then(|r| r.read_into(&mut rgba_buf))
        {
            (rw, rh)
        } else {
            let st = self.shared.lock();
            let prev = st
                .latest_preview
                .as_ref()
                .ok_or_else(|| "No camera frame available to save yet".to_string())?;
            let pw = prev.size[0] as u32;
            let ph = prev.size[1] as u32;
            rgba_buf.reserve(prev.pixels.len() * 4);
            for c in &prev.pixels {
                rgba_buf.extend_from_slice(&[c.r(), c.g(), c.b(), 255]);
            }
            (pw, ph)
        };

        let rgba_img = image::RgbaImage::from_raw(w, h, rgba_buf)
            .ok_or_else(|| "Invalid video frame dimensions".to_string())?;
        let rgb_img = image::DynamicImage::ImageRgba8(rgba_img).to_rgb8();

        let base_dir = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Pictures")
            .join("PirateCam");
        std::fs::create_dir_all(&base_dir)
            .map_err(|e| format!("Failed to create Pictures\\PirateCam: {e}"))?;

        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let out_path = base_dir.join(format!("PirateCam_{ts}.jpg"));
        rgb_img
            .save_with_format(&out_path, image::ImageFormat::Jpeg)
            .map_err(|e| format!("Failed to save JPG snapshot: {e}"))?;
        Ok(out_path)
    }

    pub fn send_command(&self, cmd: CameraCommand) {
        if let CameraCommand::SetAudioEnabled { enabled } = cmd {
            if enabled {
                self.audio.lock().ensure_started();
            } else {
                self.audio.lock().stop();
            }
        }
        if let CameraCommand::SetBitrate { bitrate_kbps } = cmd {
            self.manual_bitrate_kbps.store(bitrate_kbps, Ordering::Relaxed);
        }
        self.last_user_cmd_ms
            .store(now_micros() / 1000, Ordering::Relaxed);
        // Optimistically update local mirror for snappy UI sliders
        {
            let mut st = self.shared.lock();
            apply_optimistic(&mut st.camera_state, &cmd);
        }
        if let Some(tx) = self.cmd_tx.lock().as_ref() {
            let _ = tx.send(cmd);
        }
    }

    /// Requests a smooth fade-out when running Test Camera, or immediate disconnect for remote streams.
    pub fn stop_session(&self) {
        if let Some(g) = self.graceful_stop.lock().as_ref().cloned() {
            if !g.load(Ordering::SeqCst) {
                g.store(true, Ordering::SeqCst);
                self.shared.lock().sim_stopping = true;
                request_ui_repaint(&self.repaint_ctx);
                return;
            }
        }
        self.disconnect();
    }

    /// Closes the WASAPI audio device cleanly once an async fade-out completes.
    pub fn finalize_idle_audio(&self) {
        *self.graceful_stop.lock() = None;
        self.audio.lock().stop();
    }

    pub fn disconnect(&self) {
        if let Some(flag) = self.stop_flag.lock().take() {
            flag.store(true, Ordering::SeqCst);
        }
        *self.graceful_stop.lock() = None;
        *self.cmd_tx.lock() = None;
        self.audio.lock().stop();
        if let Some((serial, port)) = self.active_usb_forward.lock().take() {
            remove_adb_forward(&serial, port);
        }
        self.manual_bitrate_kbps.store(0, Ordering::Relaxed);
        let mut st = self.shared.lock();
        st.status = ConnectionStatus::Disconnected;
        st.is_simulator = false;
        st.sim_stopping = false;
        st.sim_stop_progress = 0.0;
        st.capabilities = None;
        st.telemetry = StreamTelemetry::default();
        st.latest_preview = None;
        st.frame_seq = 0;
        st.rx_fps = 0.0;
        st.out_fps = 0.0;
        st.rx_bitrate_kbps = 0;
        st.rtt_ms = 0.0;
        st.decoder_backend = "Ready".into();
        st.vcam_active = false;
        st.last_log = "Ready".into();
        drop(st);
        trim_working_set();
        request_ui_repaint(&self.repaint_ctx);
    }

    pub fn connect(&self, target: ConnectTarget, opts: ConnectOptions) {
        // If user restarts Test Camera mid fade-out, smoothly reverse the fade-out instead of resetting!
        if matches!(target, ConnectTarget::Simulator) {
            if let Some(g) = self.graceful_stop.lock().as_ref().cloned() {
                if g.load(Ordering::SeqCst) {
                    let mut st = self.shared.lock();
                    if st.is_simulator && matches!(st.status, ConnectionStatus::Connected { .. }) {
                        g.store(false, Ordering::SeqCst);
                        st.sim_stopping = false;
                        st.sim_stop_progress = 0.0;
                        st.session_id = st.session_id.wrapping_add(1).max(1);
                        drop(st);
                        if opts.audio_enabled {
                            self.audio.lock().ensure_started();
                        }
                        request_ui_repaint(&self.repaint_ctx);
                        return;
                    }
                }
            }
        }

        self.disconnect();

        if opts.audio_enabled {
            self.audio.lock().ensure_started();
        } else {
            self.audio.lock().stop();
        }

        let stop = Arc::new(AtomicBool::new(false));
        *self.stop_flag.lock() = Some(stop.clone());

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<CameraCommand>();
        *self.cmd_tx.lock() = Some(cmd_tx);

        let shared = self.shared.clone();
        let audio = self.audio_pusher.clone();
        let vcam_enabled = self.vcam_enabled.clone();
        let vcam_mirror_h = self.vcam_mirror_h.clone();
        let vcam_flip_v = self.vcam_flip_v.clone();
        let preview_visible = self.preview_visible.clone();
        let window_minimized = self.window_minimized.clone();
        let window_unfocused = self.window_unfocused.clone();
        let manual_bitrate = self.manual_bitrate_kbps.clone();
        let last_user_cmd_ms = self.last_user_cmd_ms.clone();
        let repaint_ctx = self.repaint_ctx.clone();

        if let ConnectTarget::Usb {
            ref serial,
            local_port,
            ..
        } = target
        {
            *self.active_usb_forward.lock() = Some((serial.clone(), local_port));
        }

        let graceful = if matches!(target, ConnectTarget::Simulator) {
            let g = Arc::new(AtomicBool::new(false));
            *self.graceful_stop.lock() = Some(g.clone());
            Some(g)
        } else {
            None
        };

        self.rt.spawn(async move {
            match target {
                ConnectTarget::Simulator => {
                    run_simulator_session(
                        shared,
                        audio,
                        vcam_enabled,
                        vcam_mirror_h,
                        vcam_flip_v,
                        preview_visible,
                        window_minimized,
                        window_unfocused,
                        repaint_ctx,
                        opts,
                        cmd_rx,
                        stop,
                        graceful.expect("graceful stop flag"),
                    )
                    .await;
                }
                other => {
                    run_network_session(
                        other,
                        shared,
                        audio,
                        vcam_enabled,
                        vcam_mirror_h,
                        vcam_flip_v,
                        preview_visible,
                        window_minimized,
                        window_unfocused,
                        manual_bitrate,
                        last_user_cmd_ms,
                        repaint_ctx,
                        opts,
                        cmd_rx,
                        stop,
                    )
                    .await;
                }
            }
        });
    }
}

fn compute_vcam_flags(mirror_h: &AtomicBool, flip_v: &AtomicBool) -> u32 {
    let mut f = 0u32;
    if mirror_h.load(Ordering::Relaxed) {
        f |= VCAM_FLAG_MIRROR_H;
    }
    if flip_v.load(Ordering::Relaxed) {
        f |= VCAM_FLAG_FLIP_V;
    }
    f
}

fn request_ui_repaint(repaint_ctx: &Arc<Mutex<Option<egui::Context>>>) {
    if let Some(ctx) = repaint_ctx.lock().as_ref() {
        ctx.request_repaint();
    }
}

/// Computes the GUI preview frame interval and max preview dimension cap based on focus & VCam load.
fn preview_budget(
    unfocused: bool,
    has_vcam_reader: bool,
    out_w: u32,
    target_fps: u32,
) -> (Duration, usize) {
    if unfocused {
        // Window is visible in the background (e.g. side-by-side with Discord):
        // throttle GUI preview to ~12 fps @ 640px while Virtual Camera stays full-rate & native-res.
        (Duration::from_millis(83), 640)
    } else if has_vcam_reader || out_w >= 2560 || target_fps > 60 {
        (Duration::from_millis(33), 960)
    } else {
        (Duration::ZERO, 960)
    }
}

/// Builds a crisp lightweight preview `ColorImage` (1:1 up to `max_dim_cap` wide, downsampled above) off the UI thread.
fn build_preview_color_image(
    width: u32,
    height: u32,
    rgba: &[u8],
    max_dim_cap: usize,
) -> egui::ColorImage {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || rgba.len() < w * h * 4 {
        return egui::ColorImage::default();
    }
    let cap = max_dim_cap.max(160);
    let max_dim = w.max(h);
    let step = if max_dim > cap { (max_dim + cap - 1) / cap } else { 1 };
    if step == 1 {
        return egui::ColorImage::from_rgba_unmultiplied([w, h], rgba);
    }

    let pw = (w + step - 1) / step;
    let ph = (h + step - 1) / step;
    let mut pixels = Vec::with_capacity(pw * ph);
    if step == 2 {
        for py in 0..ph {
            let sy0 = (py * 2).min(h - 1);
            let sy1 = (sy0 + 1).min(h - 1);
            let row0 = &rgba[sy0 * w * 4..(sy0 + 1) * w * 4];
            let row1 = &rgba[sy1 * w * 4..(sy1 + 1) * w * 4];
            for px in 0..pw {
                let sx0 = (px * 2).min(w - 1) * 4;
                let sx1 = ((px * 2) + 1).min(w - 1) * 4;
                let r = ((row0[sx0] as u16 + row0[sx1] as u16 + row1[sx0] as u16 + row1[sx1] as u16 + 2) >> 2) as u8;
                let g = ((row0[sx0 + 1] as u16 + row0[sx1 + 1] as u16 + row1[sx0 + 1] as u16 + row1[sx1 + 1] as u16 + 2) >> 2) as u8;
                let b = ((row0[sx0 + 2] as u16 + row0[sx1 + 2] as u16 + row1[sx0 + 2] as u16 + row1[sx1 + 2] as u16 + 2) >> 2) as u8;
                pixels.push(egui::Color32::from_rgba_premultiplied(r, g, b, 255));
            }
        }
    } else {
        let step_bytes = step * 4;
        for py in 0..ph {
            let sy = (py * step).min(h - 1);
            let row = &rgba[sy * w * 4..(sy + 1) * w * 4];
            let mut sx_off = 0usize;
            let row_len = row.len();
            for _ in 0..pw {
                let off = sx_off.min(row_len - 4);
                pixels.push(egui::Color32::from_rgba_premultiplied(
                    row[off],
                    row[off + 1],
                    row[off + 2],
                    255,
                ));
                sx_off += step_bytes;
            }
        }
    }
    egui::ColorImage {
        size: [pw, ph],
        pixels,
    }
}

/// Downsamples & converts NV12 directly to a lightweight <= `max_dim_cap`px GUI preview `ColorImage`,
/// skipping full-resolution RGBA conversion when Desktop preview is visible with NV12 SHM.
fn build_preview_color_image_from_nv12(
    width: u32,
    height: u32,
    stride: u32,
    nv12: &[u8],
    max_dim_cap: usize,
) -> egui::ColorImage {
    let w = width as usize;
    let h = height as usize;
    let st = (stride as usize).max(w);
    let uv_base = st * h;
    if w < 2 || h < 2 || nv12.len() < uv_base + st * (h / 2) {
        return egui::ColorImage::default();
    }
    let cap = max_dim_cap.max(160);
    let max_dim = w.max(h);
    let step = if max_dim > cap { (max_dim + cap - 1) / cap } else { 1 };
    let pw = (w + step - 1) / step;
    let ph = (h + step - 1) / step;
    let mut pixels = Vec::with_capacity(pw * ph);

    for py in 0..ph {
        let sy = (py * step).min(h - 1);
        let y_row = &nv12[sy * st..sy * st + w];
        let uv_row = &nv12[uv_base + (sy / 2) * st..uv_base + (sy / 2) * st + (w & !1)];
        let mut sx = 0usize;
        for _ in 0..pw {
            let csx = sx.min(w - 1);
            let uv_off = (csx & !1).min(uv_row.len().saturating_sub(2));
            let c = 298 * ((y_row[csx] as i32) - 16);
            let u = (uv_row[uv_off] as i32) - 128;
            let v = (uv_row[uv_off + 1] as i32) - 128;
            let r = ((c + 409 * v + 128) >> 8).clamp(0, 255) as u8;
            let g = ((c - 100 * u - 208 * v + 128) >> 8).clamp(0, 255) as u8;
            let b = ((c + 516 * u + 128) >> 8).clamp(0, 255) as u8;
            pixels.push(egui::Color32::from_rgba_premultiplied(r, g, b, 255));
            sx += step;
        }
    }

    egui::ColorImage {
        size: [pw, ph],
        pixels,
    }
}

async fn run_simulator_session(
    shared: Arc<Mutex<SharedDesktopState>>,
    audio: AudioPusher,
    vcam_enabled: Arc<AtomicBool>,
    vcam_mirror_h: Arc<AtomicBool>,
    vcam_flip_v: Arc<AtomicBool>,
    preview_visible: Arc<AtomicBool>,
    window_minimized: Arc<AtomicBool>,
    window_unfocused: Arc<AtomicBool>,
    repaint_ctx: Arc<Mutex<Option<egui::Context>>>,
    opts: ConnectOptions,
    mut cmd_rx: mpsc::UnboundedReceiver<CameraCommand>,
    stop: Arc<AtomicBool>,
    graceful_stop: Arc<AtomicBool>,
) {
    let mut sim = PhoneSimulator::new();
    sim.state.audio_enabled = opts.audio_enabled;
    sim.state.fps = opts.target_fps.clamp(24, 120);
    let mut shm = SharedFrameWriter::create_or_open();

    {
        let mut st = shared.lock();
        st.session_id = st.session_id.wrapping_add(1).max(1);
        st.status = ConnectionStatus::Connected {
            peer_name: sim.capabilities.device_name.clone(),
            mode_badge: "TEST CAMERA".into(),
            encrypted: true,
        };
        st.is_simulator = true;
        st.sim_stopping = false;
        st.sim_stop_progress = 0.0;
        st.capabilities = Some(sim.capabilities.clone());
        st.camera_state = sim.state.clone();
        st.decoder_backend = "Test Camera (Raw RGBA)".into();
        st.vcam_error = shm.as_ref().err().cloned();
        st.last_log = "Test Camera active".into();
    }
    request_ui_repaint(&repaint_ctx);

    let mut cur_fps = sim.state.fps.clamp(24, 120);
    let mut frame_interval =
        tokio::time::interval(Duration::from_micros(1_000_000 / (cur_fps as u64)));
    frame_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut audio_interval = tokio::time::interval(Duration::from_millis(12));
    audio_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut seq = 0u64;
    let mut fps_window_start = Instant::now();
    let mut fps_frames = 0u32;
    let mut last_preview_time = Instant::now() - Duration::from_secs(1);

    while !stop.load(Ordering::Relaxed) {
        let mut do_video = false;
        let mut do_audio = false;

        tokio::select! {
            _ = audio_interval.tick() => {
                do_audio = true;
            }
            _ = frame_interval.tick() => {
                do_video = true;
            }
            maybe_cmd = cmd_rx.recv() => {
                if let Some(cmd) = maybe_cmd {
                    sim.apply_command(cmd);
                }
            }
        }

        if stop.load(Ordering::Relaxed) {
            break;
        }

        if graceful_stop.load(Ordering::Relaxed) {
            sim.begin_stop_transition();
        } else if sim.is_stopping() {
            sim.cancel_stop_transition();
        }

        while let Ok(cmd) = cmd_rx.try_recv() {
            sim.apply_command(cmd);
        }
        let target_fps = sim.state.fps.clamp(24, 120);
        if target_fps != cur_fps {
            cur_fps = target_fps;
            frame_interval =
                tokio::time::interval(Duration::from_micros(1_000_000 / (cur_fps as u64)));
            frame_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        }

        // Feed stereo PS4-style ambient synth locked tightly to hardware DAC consumption
        if (do_audio || do_video) && sim.state.audio_enabled {
            let sr = audio.sample_rate_hz();
            let target_buf_frames = (sr as usize * 60) / 1000;
            let cur_buf_frames = audio.buffered_frames();
            if cur_buf_frames < target_buf_frames {
                let max_chunk = (sr as usize * 50) / 1000;
                let need = (target_buf_frames - cur_buf_frames).clamp(128, max_chunk);
                let pcm = sim.next_audio_chunk_stereo(need, sr);
                audio.push_pcm_i16(&pcm, true);
            }
        }

        if !do_video {
            continue;
        }

        let want_preview =
            preview_visible.load(Ordering::Relaxed) && !window_minimized.load(Ordering::Relaxed);
        let unfocused = window_unfocused.load(Ordering::Relaxed);
        let vcam_on = vcam_enabled.load(Ordering::Relaxed);
        let has_vcam_reader = vcam_on && shm.as_mut().ok().is_some_and(|w| w.has_active_readers());

        let mut preview_img: Option<egui::ColorImage> = None;
        let vcam_pushed = if want_preview || has_vcam_reader {
            let (raw_w, raw_h, raw_rgba) = sim.render_next_frame();
            let (out_w, out_h) = transformed_dims(raw_w, raw_h, sim.state.rotation_deg);
            let (preview_interval, preview_cap) =
                preview_budget(unfocused, has_vcam_reader, out_w, cur_fps);
            let build_preview_now =
                want_preview && last_preview_time.elapsed() >= preview_interval;
            if has_vcam_reader {
                if let Ok(ref mut writer) = shm {
                    writer.set_vcam_flags(compute_vcam_flags(&vcam_mirror_h, &vcam_flip_v));
                    let pushed = writer.write_frame_with(out_w, out_h, cur_fps, now_micros(), |dst| {
                        transform_rgba_into(
                            raw_w,
                            raw_h,
                            &raw_rgba,
                            sim.state.rotation_deg,
                            sim.state.mirror_horizontal,
                            sim.state.mirror_vertical,
                            dst,
                        );
                    });
                    if pushed && build_preview_now {
                        last_preview_time = Instant::now();
                        preview_img = writer.visit_published_front(|rgba, w, h| {
                            build_preview_color_image(w, h, rgba, preview_cap)
                        });
                    }
                    pushed
                } else {
                    false
                }
            } else {
                if !vcam_on {
                    if let Ok(ref mut writer) = shm {
                        writer.set_inactive();
                    }
                }
                if build_preview_now {
                    last_preview_time = Instant::now();
                    let frame = transform_decoded_frame(
                        DecodedFrame::new_unpooled(raw_w, raw_h, raw_rgba, "Test Camera"),
                        sim.state.rotation_deg,
                        sim.state.mirror_horizontal,
                        sim.state.mirror_vertical,
                    );
                    preview_img = Some(build_preview_color_image(
                        frame.width,
                        frame.height,
                        &frame.rgba,
                        preview_cap,
                    ));
                }
                false
            }
        } else {
            if !vcam_on {
                if let Ok(ref mut writer) = shm {
                    writer.set_inactive();
                }
            }
            false
        };

        if sim.is_stop_complete() {
            let mut st = shared.lock();
            st.status = ConnectionStatus::Disconnected;
            st.is_simulator = false;
            st.sim_stopping = false;
            st.sim_stop_progress = 0.0;
            st.capabilities = None;
            st.telemetry = StreamTelemetry::default();
            st.latest_preview = None;
            st.frame_seq = 0;
            st.rx_fps = 0.0;
            st.out_fps = 0.0;
            st.rx_bitrate_kbps = 0;
            st.rtt_ms = 0.0;
            st.decoder_backend = "Ready".into();
            st.vcam_active = false;
            st.last_log = "Ready".into();
            drop(st);
            request_ui_repaint(&repaint_ctx);
            break;
        }

        seq += 1;
        fps_frames += 1;
        let elapsed = fps_window_start.elapsed().as_secs_f32();
        let mut computed_fps = None;
        if elapsed >= 0.5 {
            computed_fps = Some((fps_frames as f32) / elapsed);
            fps_frames = 0;
            fps_window_start = Instant::now();
        }

        let has_preview = preview_img.is_some();
        {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let mut st = shared.lock();
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if has_preview {
                st.latest_preview = preview_img;
            } else if !want_preview {
                st.latest_preview = None;
            }
            st.sim_stopping = sim.is_stopping();
            st.sim_stop_progress = sim.stop_progress();
            st.frame_seq = seq;
            st.vcam_active = vcam_pushed;
            st.rtt_ms = 0.8;
            st.rx_bitrate_kbps = sim.state.bitrate_kbps;
            st.telemetry = sim.telemetry();
            if let Some(fps) = computed_fps {
                st.rx_fps = fps;
                st.out_fps = fps;
            }
        }
        if want_preview && (has_preview || computed_fps.is_some()) {
            request_ui_repaint(&repaint_ctx);
        }
    }

    if let Ok(ref mut writer) = shm {
        writer.set_inactive();
    }
    trim_working_set();
}

async fn run_network_session(
    target: ConnectTarget,
    shared: Arc<Mutex<SharedDesktopState>>,
    audio: AudioPusher,
    vcam_enabled: Arc<AtomicBool>,
    vcam_mirror_h: Arc<AtomicBool>,
    vcam_flip_v: Arc<AtomicBool>,
    preview_visible: Arc<AtomicBool>,
    window_minimized: Arc<AtomicBool>,
    window_unfocused: Arc<AtomicBool>,
    manual_bitrate: Arc<AtomicU32>,
    last_user_cmd_ms: Arc<AtomicU64>,
    repaint_ctx: Arc<Mutex<Option<egui::Context>>>,
    opts: ConnectOptions,
    mut cmd_rx: mpsc::UnboundedReceiver<CameraCommand>,
    stop: Arc<AtomicBool>,
) {
    const DESKTOP_READ_TIMEOUT: Duration = Duration::from_secs(8);
    const MAX_AUTO_RECONNECTS: u32 = 5;

    type SavedProfile = (
        u32,
        u32,
        u32,
        freecam_protocol::camera::VideoCodec,
        u32,
        String,
        Option<String>,
        bool,
    );

    let local_ip = local_lan_ipv4().unwrap_or_else(|| "127.0.0.1".into());
    let connect_label = match &target {
        ConnectTarget::Usb { serial, .. } => format!("Connecting via USB (ADB {serial})..."),
        ConnectTarget::WifiDirectOrLan { addr, .. } => format!("Connecting to {addr}..."),
        ConnectTarget::WifiServer { port, .. } => {
            format!("Server listening on {local_ip}:{port} — waiting for phone...")
        }
        ConnectTarget::PublicNetwork { relay_addr, room_code, .. } => {
            format!("Joining Public Room {room_code} via {relay_addr}...")
        }
        ConnectTarget::Simulator => unreachable!(),
    };

    let hostname = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PirateCam-Desktop".into());
    let mut shm = SharedFrameWriter::create_or_open();
    let reconnectable = matches!(
        target,
        ConnectTarget::WifiDirectOrLan { .. } | ConnectTarget::Usb { .. }
    );
    let mut reconnect_attempt: u32 = 0;
    let mut saved_profile: Option<SavedProfile> = None;

    'reconnect: while !stop.load(Ordering::Relaxed) {
        if reconnect_attempt == 0 {
            let mut st = shared.lock();
            st.status = ConnectionStatus::Connecting(connect_label.clone());
            st.last_log = connect_label.clone();
        }
        request_ui_repaint(&repaint_ctx);

        let established_res: Result<(_, _, String, String, bool), String> = match &target {
            ConnectTarget::Usb {
                serial,
                local_port,
                remote_port,
            } => {
                if let Err(e) = setup_adb_forward(serial, *local_port, *remote_port) {
                    Err(format!("ADB forward failed: {e}"))
                } else {
                    let addr: SocketAddr = format!("127.0.0.1:{local_port}").parse().unwrap();
                    match connect_direct(addr, &hostname, "", false).await {
                        Ok((tx, rx, hs)) => {
                            Ok((tx, rx, hs.peer_name, "USB ADB".to_string(), hs.encrypted))
                        }
                        Err(e) => Err(format!(
                            "USB connection failed (make sure PirateCam Android is open): {e}"
                        )),
                    }
                }
            }
            ConnectTarget::WifiDirectOrLan {
                addr,
                passphrase,
                e2ee,
            } => match addr.parse::<SocketAddr>() {
                Err(e) => Err(format!("Invalid IP:Port format '{addr}': {e}")),
                Ok(parsed) => {
                    let badge = if addr.starts_with("192.168.49.") {
                        "WI-FI DIRECT".to_string()
                    } else {
                        "WI-FI LAN".to_string()
                    };
                    match connect_direct(parsed, &hostname, passphrase, *e2ee).await {
                        Ok((tx, rx, hs)) => {
                            Ok((tx, rx, hs.peer_name, badge, hs.encrypted))
                        }
                        Err(e) => Err(format!("Wi-Fi connection to {addr} failed: {e}")),
                    }
                }
            },
            ConnectTarget::WifiServer {
                port,
                passphrase,
                e2ee,
            } => {
                let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), *port);
                match TcpListener::bind(bind_addr).await {
                    Err(e) => Err(format!("Failed to open server on port {port}: {e}")),
                    Ok(listener) => {
                        match accept_reverse_phone(&listener, &hostname, passphrase, *e2ee, &stop)
                            .await
                        {
                            Ok((tx, rx, hs, _peer)) => {
                                Ok((tx, rx, hs.peer_name, "WIFI SERVER".to_string(), hs.encrypted))
                            }
                            Err(freecam_transport::TransportError::Closed) => break 'reconnect,
                            Err(e) => Err(format!("WiFi Server failed: {e}")),
                        }
                    }
                }
            }
            ConnectTarget::PublicNetwork {
                relay_addr,
                room_code,
                passphrase,
            } => {
                match connect_public_network(
                    relay_addr,
                    room_code,
                    PeerRole::Desktop,
                    &hostname,
                    passphrase,
                )
                .await
                {
                    Ok((tx, rx, info)) => {
                        let badge = match info.route {
                            PublicRoute::DirectP2pVerified { .. } => "PUBLIC P2P+E2EE".to_string(),
                            PublicRoute::EncryptedRelay { .. } => "PUBLIC RELAY E2EE".to_string(),
                        };
                        Ok((tx, rx, info.peer_name, badge, info.handshake.encrypted))
                    }
                    Err(e) => Err(format!("Public Network failed: {e}")),
                }
            }
            ConnectTarget::Simulator => unreachable!(),
        };

        let (tx, mut rx, peer_name, mode_badge, encrypted) = match established_res {
            Ok(v) => {
                reconnect_attempt = 0;
                v
            }
            Err(err_msg) => {
                if stop.load(Ordering::Relaxed) {
                    break 'reconnect;
                }
                if reconnect_attempt > 0 && reconnect_attempt < MAX_AUTO_RECONNECTS {
                    reconnect_attempt += 1;
                    let msg = format!(
                        "Connection lost — reconnecting ({reconnect_attempt}/{MAX_AUTO_RECONNECTS})..."
                    );
                    {
                        let mut st = shared.lock();
                        st.status = ConnectionStatus::Connecting(msg.clone());
                        st.last_log = msg;
                        st.vcam_active = false;
                    }
                    request_ui_repaint(&repaint_ctx);
                    let delay_ms = 1500 + (reconnect_attempt - 1) * 500;
                    for _ in 0..(delay_ms / 100) {
                        if stop.load(Ordering::Relaxed) {
                            break 'reconnect;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    continue 'reconnect;
                }
                set_error(&shared, err_msg);
                request_ui_repaint(&repaint_ctx);
                break 'reconnect;
            }
        };

        let mut decoder = VideoDecoder::new();
        let (
            desired_w,
            desired_h,
            desired_fps,
            desired_codec,
            desired_bitrate,
            desired_cam,
            desired_phys,
            desired_audio,
        ) = if let Some((w, h, fps, codec, br, ref cam_id, ref phys_id, aud)) = saved_profile {
            (w, h, fps, codec, br, cam_id.clone(), phys_id.clone(), aud)
        } else {
            let fps = opts.target_fps.clamp(24, 120);
            (
                1920,
                1080,
                fps,
                freecam_protocol::camera::VideoCodec::H264,
                recommended_bitrate_kbps(1920, 1080, fps),
                "0".to_string(),
                None,
                opts.audio_enabled,
            )
        };

        let init_optics = shared.lock().camera_state.clone();
        {
            let mut st = shared.lock();
            st.session_id = st.session_id.wrapping_add(1).max(1);
            st.status = ConnectionStatus::Connected {
                peer_name: peer_name.clone(),
                mode_badge: mode_badge.clone(),
                encrypted,
            };
            st.camera_state.width = desired_w;
            st.camera_state.height = desired_h;
            st.camera_state.fps = desired_fps;
            st.camera_state.codec = desired_codec;
            st.camera_state.bitrate_kbps = desired_bitrate;
            st.camera_state.audio_enabled = desired_audio;
            st.camera_state.camera_id = desired_cam.clone();
            st.camera_state.physical_id = desired_phys.clone();
            st.decoder_backend = decoder.active_h264_backend().to_string();
            st.vcam_error = shm.as_ref().err().cloned();
            st.last_log = format!("Connected to {peer_name} ({mode_badge})");
        }
        request_ui_repaint(&repaint_ctx);

        // Apply initial audio toggle, camera lens (if restored), requested profile, optics & keyframe
        let mut cmd_seq = 1u32;
        if saved_profile.is_some() && (desired_cam != "0" || desired_phys.is_some()) {
            let _ = send_cmd_wire(
                &tx,
                cmd_seq,
                &CameraCommand::SwitchCamera {
                    camera_id: desired_cam,
                    physical_id: desired_phys,
                },
            )
            .await;
            cmd_seq = cmd_seq.wrapping_add(1);
        }
        let _ = send_cmd_wire(
            &tx,
            cmd_seq,
            &CameraCommand::SetAudioEnabled {
                enabled: desired_audio,
            },
        )
        .await;
        cmd_seq = cmd_seq.wrapping_add(1);
        let _ = send_cmd_wire(
            &tx,
            cmd_seq,
            &CameraCommand::SetStreamProfile {
                width: desired_w,
                height: desired_h,
                fps: desired_fps,
                codec: desired_codec,
                bitrate_kbps: desired_bitrate,
            },
        )
        .await;
        cmd_seq = cmd_seq.wrapping_add(1);

        // Apply any pre-configured Exposure / Focus / WB / Zoom / Stabilization / Torch immediately on connect
        if init_optics.exposure_mode == ExposureMode::Manual {
            let _ = send_cmd_wire(
                &tx,
                cmd_seq,
                &CameraCommand::SetManualExposure {
                    iso: init_optics.manual_iso,
                    exposure_time_ns: init_optics.manual_exposure_ns,
                },
            )
            .await;
            cmd_seq = cmd_seq.wrapping_add(1);
        } else {
            if init_optics.ev_compensation != 0 {
                let _ = send_cmd_wire(
                    &tx,
                    cmd_seq,
                    &CameraCommand::SetExposureCompensation {
                        ev_steps: init_optics.ev_compensation,
                    },
                )
                .await;
                cmd_seq = cmd_seq.wrapping_add(1);
            }
            if init_optics.ae_lock {
                let _ = send_cmd_wire(
                    &tx,
                    cmd_seq,
                    &CameraCommand::SetAeLock { locked: true },
                )
                .await;
                cmd_seq = cmd_seq.wrapping_add(1);
            }
        }
        match init_optics.focus_mode {
            FocusMode::Manual => {
                let _ = send_cmd_wire(
                    &tx,
                    cmd_seq,
                    &CameraCommand::SetManualFocus {
                        diopters: init_optics.manual_focus_diopters,
                    },
                )
                .await;
                cmd_seq = cmd_seq.wrapping_add(1);
            }
            FocusMode::ContinuousVideo => {}
            other => {
                let _ = send_cmd_wire(&tx, cmd_seq, &CameraCommand::SetFocusMode { mode: other }).await;
                cmd_seq = cmd_seq.wrapping_add(1);
            }
        }
        if init_optics.white_balance_mode != WhiteBalanceMode::Auto {
            let _ = send_cmd_wire(
                &tx,
                cmd_seq,
                &CameraCommand::SetWhiteBalance {
                    mode: init_optics.white_balance_mode,
                    kelvin: Some(init_optics.manual_kelvin),
                },
            )
            .await;
            cmd_seq = cmd_seq.wrapping_add(1);
        } else if init_optics.awb_lock {
            let _ = send_cmd_wire(&tx, cmd_seq, &CameraCommand::SetAwbLock { locked: true }).await;
            cmd_seq = cmd_seq.wrapping_add(1);
        }
        if (init_optics.zoom_ratio - 1.0).abs() > 0.01 {
            let _ = send_cmd_wire(
                &tx,
                cmd_seq,
                &CameraCommand::SetZoom {
                    ratio: init_optics.zoom_ratio,
                },
            )
            .await;
            cmd_seq = cmd_seq.wrapping_add(1);
        }
        if init_optics.stabilization != StabilizationMode::Off {
            let _ = send_cmd_wire(
                &tx,
                cmd_seq,
                &CameraCommand::SetStabilization {
                    mode: init_optics.stabilization,
                },
            )
            .await;
            cmd_seq = cmd_seq.wrapping_add(1);
        }
        if init_optics.torch_enabled {
            let _ = send_cmd_wire(
                &tx,
                cmd_seq,
                &CameraCommand::SetTorch {
                    enabled: true,
                    strength: init_optics.torch_strength,
                },
            )
            .await;
            cmd_seq = cmd_seq.wrapping_add(1);
        }

        let _ = send_cmd_wire(&tx, cmd_seq, &CameraCommand::RequestKeyframe).await;
        cmd_seq = cmd_seq.wrapping_add(1);

        let mut ping_interval = tokio::time::interval(Duration::from_secs(1));
        let mut frame_seq = 0u64;
        let mut active_target_fps = desired_fps;
        let mut frame_gate = freecam_protocol::pacing::FrameRateGate::new(desired_fps);
        let session_start = Instant::now();
        let mut last_rx_at = Instant::now();
        let mut fps_window_start = Instant::now();
        let mut rx_frames = 0u32;
        let mut out_frames = 0u32;
        let mut rx_bytes_window = 0usize;
        let mut pending_video: Vec<WireFrame> = Vec::with_capacity(16);
        let mut emit_flags: Vec<bool> = Vec::with_capacity(16);
        let mut last_preview_time = Instant::now() - Duration::from_secs(1);
        let mut caps_received_count = 0u32;
        let mut idle_decode_paused = false;
        let mut no_consumer_since: Option<Instant> = None;
        let mut transient_err: Option<String> = None;
        let mut clean_remote_stop = false;

        while !stop.load(Ordering::Relaxed) {
            tokio::select! {
                _ = ping_interval.tick() => {
                    if last_rx_at.elapsed() >= DESKTOP_READ_TIMEOUT {
                        transient_err = Some("Connection timed out (phone not responding)".into());
                        break;
                    }
                    let ts = now_micros();
                    let ping = WireFrame::new(PacketType::Ping, 0, cmd_seq, ts, ts.to_le_bytes().to_vec());
                    cmd_seq = cmd_seq.wrapping_add(1);
                    if tx.send_reliable(ping).await.is_err() {
                        transient_err = Some("Heartbeat failed".into());
                        break;
                    }
                }
                Some(cmd) = cmd_rx.recv() => {
                    if let CameraCommand::SetStreamProfile { fps, .. } = &cmd {
                        active_target_fps = (*fps).clamp(24, 120);
                        frame_gate.set_target_fps(active_target_fps);
                    }
                    if send_cmd_wire(&tx, cmd_seq, &cmd).await.is_err() {
                        transient_err = Some("Command send failed".into());
                        break;
                    }
                    cmd_seq = cmd_seq.wrapping_add(1);
                }
                maybe_frame = rx.recv() => {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let Some(frame_res) = maybe_frame else {
                        clean_remote_stop = true;
                        break;
                    };
                    let first_frame = match frame_res {
                        Ok(f) => {
                            last_rx_at = Instant::now();
                            f
                        }
                        Err(freecam_transport::TransportError::Closed) => {
                            clean_remote_stop = true;
                            break;
                        }
                        Err(e) => {
                            transient_err = Some(e.to_string());
                            break;
                        }
                    };

                    // Drain any immediately queued frames in one burst so we NEVER build a receive backlog!
                    pending_video.clear();
                    let mut stream_err: Option<String> = None;
                    let mut stream_clean_close = false;

                    let mut handle_non_video = |frame: WireFrame| {
                        match frame.header.packet_type {
                            PacketType::Capabilities => {
                                if let Ok(caps) = frame.parse_json::<DeviceCapabilities>() {
                                    caps_received_count = caps_received_count.saturating_add(1);
                                    let manual_bps = manual_bitrate.load(Ordering::Relaxed);
                                    let now_ms = now_micros() / 1000;
                                    let recent_cmd = now_ms
                                        .saturating_sub(last_user_cmd_ms.load(Ordering::Relaxed))
                                        < 750;
                                    let mut st = shared.lock();
                                    let prev_state = st.camera_state.clone();
                                    let active_lens = caps
                                        .cameras
                                        .iter()
                                        .find(|l| {
                                            l.camera_id == caps.active_state.camera_id
                                                && l.physical_id == caps.active_state.physical_id
                                        })
                                        .or_else(|| caps.cameras.first());
                                    let (clamped_w, clamped_h) = active_lens
                                        .map(|l| {
                                            l.clamp_resolution(
                                                caps.active_state.width,
                                                caps.active_state.height,
                                            )
                                        })
                                        .unwrap_or((
                                            caps.active_state.width,
                                            caps.active_state.height,
                                        ));
                                    let scan_msg = active_lens
                                        .map(|l| format!("HW Scan: {}", l.hardware_summary()))
                                        .unwrap_or_else(|| "Phone camera connected".into());

                                    if caps_received_count == 1 || recent_cmd {
                                        // First handshake or in-flight command: update lens metadata &
                                        // hardware caps without overwriting Desktop's active FPS/optics!
                                        let mut merged = prev_state.clone();
                                        merged.camera_id = caps.active_state.camera_id.clone();
                                        merged.physical_id = caps.active_state.physical_id.clone();
                                        merged.audio_enabled = desired_audio;
                                        if caps_received_count > 1 {
                                            merged.width = clamped_w;
                                            merged.height = clamped_h;
                                            if let Some(lens) = active_lens {
                                                let max_f = lens
                                                    .max_fps_for_resolution(clamped_w, clamped_h)
                                                    .unwrap_or_else(|| lens.max_fps_overall());
                                                if merged.fps > max_f {
                                                    merged.fps = max_f.clamp(24, 120);
                                                }
                                            }
                                            if !caps.supported_codecs.contains(&merged.codec) {
                                                merged.codec = caps.active_state.codec;
                                            }
                                        }
                                        active_target_fps = merged.fps.clamp(24, 120);
                                        frame_gate.set_target_fps(active_target_fps);
                                        st.camera_state = merged;
                                    } else {
                                        if caps.active_state.fps >= 24 {
                                            active_target_fps = caps.active_state.fps.clamp(24, 120);
                                        }
                                        frame_gate.set_target_fps(active_target_fps);
                                        st.camera_state = caps.active_state.clone();
                                        st.camera_state.audio_enabled = desired_audio;
                                        st.camera_state.width = clamped_w;
                                        st.camera_state.height = clamped_h;
                                        st.camera_state.fps = active_target_fps;
                                        st.camera_state.rotation_deg = prev_state.rotation_deg;
                                        st.camera_state.mirror_horizontal = prev_state.mirror_horizontal;
                                        st.camera_state.mirror_vertical = prev_state.mirror_vertical;
                                        st.camera_state.bitrate_kbps = if manual_bps > 0 {
                                            manual_bps
                                        } else {
                                            recommended_bitrate_kbps(
                                                clamped_w,
                                                clamped_h,
                                                active_target_fps,
                                            )
                                        };
                                    }
                                    st.capabilities = Some(caps);
                                    st.last_log = scan_msg;
                                }
                                request_ui_repaint(&repaint_ctx);
                            }
                            PacketType::Telemetry => {
                                if let Ok(tel) = frame.parse_json::<StreamTelemetry>() {
                                    shared.lock().telemetry = tel;
                                }
                            }
                            PacketType::Pong => {
                                if frame.payload.len() >= 8 {
                                    let sent_us = u64::from_le_bytes(frame.payload[0..8].try_into().unwrap());
                                    let rtt_us = now_micros().saturating_sub(sent_us);
                                    shared.lock().rtt_ms = (rtt_us as f32) / 1000.0;
                                }
                            }
                            PacketType::AudioFrame => {
                                if shared.lock().camera_state.audio_enabled {
                                    let stereo = (frame.header.flags & frame_flags::AUDIO_MASK)
                                        == frame_flags::AUDIO_PCM_I16_48K_STEREO;
                                    audio.push_pcm_i16(&frame.payload, stereo);
                                }
                            }
                            _ => {}
                        }
                    };

                    if first_frame.header.packet_type == PacketType::VideoFrame {
                        if opts.video_enabled {
                            pending_video.push(first_frame);
                        }
                    } else {
                        handle_non_video(first_frame);
                    }

                    while let Ok(next_res) = rx.try_recv() {
                        match next_res {
                            Ok(f) => {
                                last_rx_at = Instant::now();
                                if f.header.packet_type == PacketType::VideoFrame {
                                    if opts.video_enabled {
                                        pending_video.push(f);
                                    }
                                } else {
                                    handle_non_video(f);
                                }
                            }
                            Err(freecam_transport::TransportError::Closed) => {
                                stream_clean_close = true;
                                break;
                            }
                            Err(e) => {
                                stream_err = Some(e.to_string());
                                break;
                            }
                        }
                    }

                    if !pending_video.is_empty() {
                        for f in &pending_video {
                            rx_bytes_window += f.payload.len();
                            if !f.is_codec_config() {
                                rx_frames += 1;
                            }
                        }

                        // If a newer IDR keyframe arrived in this burst, skip all obsolete frames before it!
                        let start_idx = if let Some(last_key) = pending_video
                            .iter()
                            .rposition(|f| f.is_keyframe() && !f.is_codec_config())
                        {
                            if last_key > 0 && pending_video[last_key - 1].is_codec_config() {
                                last_key - 1
                            } else {
                                last_key
                            }
                        } else {
                            0
                        };

                        // Always feed any CODEC_CONFIG that came before start_idx so decoder stays synced
                        for f in &pending_video[..start_idx] {
                            if f.is_codec_config() {
                                let _ = decoder.decode(f.video_codec(), &f.payload, true, false);
                            }
                        }

                        let (rot, mh, mv, fps_target, sw_wb_kelvin) = {
                            let st = shared.lock();
                            let active_lens = st.capabilities.as_ref().and_then(|c| {
                                c.cameras
                                    .iter()
                                    .find(|l| {
                                        l.camera_id == st.camera_state.camera_id
                                            && l.physical_id == st.camera_state.physical_id
                                    })
                                    .or_else(|| c.cameras.first())
                            });
                            let needs_sw_wb = st.camera_state.white_balance_mode
                                == freecam_protocol::camera::WhiteBalanceMode::ManualKelvin
                                && !active_lens.map(|l| l.supports_manual_wb).unwrap_or(false);
                            (
                                st.camera_state.rotation_deg,
                                st.camera_state.mirror_horizontal,
                                st.camera_state.mirror_vertical,
                                st.camera_state.fps,
                                if needs_sw_wb {
                                    Some(st.camera_state.manual_kelvin)
                                } else {
                                    None
                                },
                            )
                        };
                        active_target_fps = fps_target.clamp(24, 120);
                        frame_gate.set_target_fps(active_target_fps);

                        let slice = &pending_video[start_idx..];
                        emit_flags.clear();
                        emit_flags.resize(slice.len(), false);
                        let mut last_emit_idx: Option<usize> = None;

                        for (idx, vf) in slice.iter().enumerate() {
                            if !vf.is_codec_config() {
                                let ts_us = if vf.header.timestamp_us > 0 {
                                    vf.header.timestamp_us
                                } else {
                                    session_start.elapsed().as_micros() as u64
                                };
                                if frame_gate.should_emit_us(ts_us) {
                                    emit_flags[idx] = true;
                                    last_emit_idx = Some(idx);
                                }
                            }
                        }

                        let want_preview = preview_visible.load(Ordering::Relaxed)
                            && !window_minimized.load(Ordering::Relaxed);
                        let unfocused = window_unfocused.load(Ordering::Relaxed);
                        let vcam_on = vcam_enabled.load(Ordering::Relaxed);
                        let has_vcam_reader =
                            vcam_on && shm.as_mut().ok().is_some_and(|w| w.has_active_readers());
                        let need_pixels = want_preview || has_vcam_reader;

                        if !need_pixels {
                            let since = no_consumer_since.get_or_insert_with(Instant::now);
                            if !idle_decode_paused && since.elapsed() >= Duration::from_secs(1) {
                                idle_decode_paused = true;
                                decoder.clear_frame_pool();
                            }
                        } else {
                            no_consumer_since = None;
                            if idle_decode_paused {
                                idle_decode_paused = false;
                                let _ = send_cmd_wire(&tx, cmd_seq, &CameraCommand::RequestKeyframe).await;
                                cmd_seq = cmd_seq.wrapping_add(1);
                            }
                        }

                        // Zero-copy direct-to-SHM fast paths (only when a Virtual Camera consumer
                        // such as OBS/Discord/Zoom actually has Shared Memory open!):
                        // 1. NV12 SHM fast path: writes tight NV12 directly from MF DXVA/MFT decoder
                        //    to SHM (zero full-frame RGB conversion on Desktop + lossless AVX2 in VCam).
                        // 2. RGBA SHM fast path: fallback for MJPEG / SW WB / older VCam DLL.
                        let readers_nv12 = has_vcam_reader
                            && shm.as_ref().ok().is_some_and(|w| w.readers_support_nv12());
                        let can_direct_nv12_shm = readers_nv12
                            && (rot % 360) == 0
                            && !mh
                            && !mv
                            && sw_wb_kelvin.is_none();
                        let can_direct_rgba_shm = has_vcam_reader
                            && !can_direct_nv12_shm
                            && (rot % 360) == 0
                            && !mh
                            && !mv
                            && shm.is_ok();

                        let mut direct_emitted: Option<(u32, u32, &'static str)> = None;
                        let mut last_emitted: Option<(DecodedFrame, u64)> = None;

                        for (idx, vf) in slice.iter().enumerate() {
                            let is_cfg = vf.is_codec_config();
                            if idle_decode_paused && !is_cfg {
                                if emit_flags[idx] {
                                    frame_seq += 1;
                                    out_frames += 1;
                                }
                                continue;
                            }
                            // Only convert/copy pixels for the newest emitted frame in this burst (earlier
                            // inter-coded frames still decode into the codec DPB to keep P-frames intact).
                            let produce_rgba = !is_cfg && need_pixels && (last_emit_idx == Some(idx));
                            let codec = vf.video_codec();
                            let use_nv12_shm = produce_rgba
                                && can_direct_nv12_shm
                                && matches!(codec, WireVideoCodec::H264 | WireVideoCodec::H265);

                            if use_nv12_shm {
                                if let Ok(ref mut writer) = shm {
                                    writer.set_vcam_flags(compute_vcam_flags(
                                        &vcam_mirror_h,
                                        &vcam_flip_v,
                                    ));
                                    let mut backend_out = decoder.active_h264_backend();
                                    let published = writer.write_nv12_frame_dynamic(
                                        active_target_fps,
                                        vf.header.timestamp_us,
                                        |dst| {
                                            let (w, h, bname) = decoder.decode_direct_nv12_into(
                                                codec,
                                                &vf.payload,
                                                is_cfg,
                                                true,
                                                dst,
                                            )?;
                                            backend_out = bname;
                                            Some((w, h))
                                        },
                                    );
                                    if let Some((w, h)) = published {
                                        frame_seq += 1;
                                        out_frames += 1;
                                        direct_emitted = Some((w, h, backend_out));
                                    }
                                }
                            } else if produce_rgba && can_direct_rgba_shm {
                                if let Ok(ref mut writer) = shm {
                                    writer.set_vcam_flags(compute_vcam_flags(
                                        &vcam_mirror_h,
                                        &vcam_flip_v,
                                    ));
                                    let mut backend_out = decoder.active_h264_backend();
                                    let published = writer.write_frame_dynamic(
                                        active_target_fps,
                                        vf.header.timestamp_us,
                                        |dst| {
                                            let (w, h, bname) = decoder.decode_direct_into(
                                                codec,
                                                &vf.payload,
                                                is_cfg,
                                                true,
                                                dst,
                                            )?;
                                            backend_out = bname;
                                            if let Some(k) = sw_wb_kelvin {
                                                let byte_len = (w as usize) * (h as usize) * 4;
                                                if byte_len <= dst.len() {
                                                    apply_white_balance_rgba(&mut dst[..byte_len], k);
                                                }
                                            }
                                            Some((w, h))
                                        },
                                    );
                                    if let Some((w, h)) = published {
                                        frame_seq += 1;
                                        out_frames += 1;
                                        direct_emitted = Some((w, h, backend_out));
                                    }
                                }
                            } else if let Some(dec) =
                                decoder.decode(codec, &vf.payload, is_cfg, produce_rgba)
                            {
                                if produce_rgba {
                                    frame_seq += 1;
                                    out_frames += 1;
                                    last_emitted = Some((dec, vf.header.timestamp_us));
                                }
                            } else if !is_cfg && !need_pixels && emit_flags[idx] {
                                frame_seq += 1;
                                out_frames += 1;
                            }
                        }

                        let elapsed = fps_window_start.elapsed().as_secs_f32();
                        let mut stats_update = None;
                        if elapsed >= 0.5 {
                            let rx_fps_val = (rx_frames as f32) / elapsed;
                            let out_fps_val = (out_frames as f32) / elapsed;
                            let kbps = (((rx_bytes_window as f32) * 8.0) / elapsed / 1000.0) as u32;
                            stats_update = Some((rx_fps_val, out_fps_val, kbps));
                            rx_frames = 0;
                            out_frames = 0;
                            rx_bytes_window = 0;
                            fps_window_start = Instant::now();
                        }

                        if let Some((out_w, _out_h, backend_name)) = direct_emitted {
                            // Virtual Camera was ALREADY woken via SetEvent above; now optionally
                            // downsample lightweight GUI preview using `preview_budget` so background/VCam
                            // streaming keeps GPU 3D & OpenGL usage minimal while VCam stays full-rate.
                            let (preview_interval, preview_cap) =
                                preview_budget(unfocused, has_vcam_reader, out_w, active_target_fps);
                            let preview_img = if want_preview
                                && last_preview_time.elapsed() >= preview_interval
                            {
                                last_preview_time = Instant::now();
                                shm.as_ref().ok().and_then(|writer| {
                                    writer.visit_published_front_ex(|bytes, w, h, stride, fmt| {
                                        if fmt == SHM_FORMAT_NV12 {
                                            build_preview_color_image_from_nv12(
                                                w,
                                                h,
                                                stride,
                                                bytes,
                                                preview_cap,
                                            )
                                        } else {
                                            build_preview_color_image(w, h, bytes, preview_cap)
                                        }
                                    })
                                })
                            } else {
                                None
                            };

                            let has_preview = preview_img.is_some();
                            {
                                if stop.load(Ordering::Relaxed) {
                                    break;
                                }
                                let mut st = shared.lock();
                                if stop.load(Ordering::Relaxed) {
                                    break;
                                }
                                st.decoder_backend = backend_name.to_string();
                                if has_preview {
                                    st.latest_preview = preview_img;
                                } else if !want_preview {
                                    st.latest_preview = None;
                                }
                                st.frame_seq = frame_seq;
                                st.vcam_active = true;
                                if let Some((rx_fps_val, out_fps_val, kbps)) = stats_update {
                                    st.rx_fps = rx_fps_val;
                                    st.out_fps = out_fps_val;
                                    st.rx_bitrate_kbps = kbps;
                                }
                            }
                            if want_preview && (has_preview || stats_update.is_some()) {
                                request_ui_repaint(&repaint_ctx);
                            }
                        } else if let Some((dec, ts_us)) = last_emitted {
                            let backend_name = dec.backend;
                            let (out_w, out_h) = transformed_dims(dec.width, dec.height, rot);
                            let (preview_interval, preview_cap) =
                                preview_budget(unfocused, has_vcam_reader, out_w, active_target_fps);
                            let build_preview_now =
                                want_preview && last_preview_time.elapsed() >= preview_interval;
                            let mut preview_img: Option<egui::ColorImage> = None;

                            let vcam_pushed = if has_vcam_reader {
                                if let Ok(ref mut writer) = shm {
                                    writer.set_vcam_flags(compute_vcam_flags(
                                        &vcam_mirror_h,
                                        &vcam_flip_v,
                                    ));
                                    let pushed = writer.write_frame_with(
                                        out_w,
                                        out_h,
                                        active_target_fps,
                                        ts_us,
                                        |dst| {
                                            transform_rgba_into(
                                                dec.width,
                                                dec.height,
                                                &dec.rgba,
                                                rot,
                                                mh,
                                                mv,
                                                dst,
                                            );
                                            if let Some(k) = sw_wb_kelvin {
                                                apply_white_balance_rgba(dst, k);
                                            }
                                        },
                                    );
                                    // Build preview AFTER SetEvent has already woken Virtual Camera!
                                    if pushed && build_preview_now {
                                        last_preview_time = Instant::now();
                                        preview_img = writer.visit_published_front(|rgba, w, h| {
                                            build_preview_color_image(w, h, rgba, preview_cap)
                                        });
                                    }
                                    pushed
                                } else {
                                    false
                                }
                            } else {
                                if !vcam_on {
                                    if let Ok(ref mut writer) = shm {
                                        writer.set_inactive();
                                    }
                                }
                                if build_preview_now {
                                    last_preview_time = Instant::now();
                                    let mut transformed = transform_decoded_frame(dec, rot, mh, mv);
                                    if let Some(k) = sw_wb_kelvin {
                                        apply_white_balance_rgba(&mut transformed.rgba, k);
                                    }
                                    preview_img = Some(build_preview_color_image(
                                        transformed.width,
                                        transformed.height,
                                        &transformed.rgba,
                                        preview_cap,
                                    ));
                                }
                                false
                            };

                            let has_preview = preview_img.is_some();
                            {
                                if stop.load(Ordering::Relaxed) {
                                    break;
                                }
                                let mut st = shared.lock();
                                if stop.load(Ordering::Relaxed) {
                                    break;
                                }
                                st.decoder_backend = backend_name.to_string();
                                if has_preview {
                                    st.latest_preview = preview_img;
                                } else if !want_preview {
                                    st.latest_preview = None;
                                }
                                st.frame_seq = frame_seq;
                                st.vcam_active = vcam_pushed;
                                if let Some((rx_fps_val, out_fps_val, kbps)) = stats_update {
                                    st.rx_fps = rx_fps_val;
                                    st.out_fps = out_fps_val;
                                    st.rx_bitrate_kbps = kbps;
                                }
                            }
                            if want_preview && (has_preview || stats_update.is_some()) {
                                request_ui_repaint(&repaint_ctx);
                            }
                        } else {
                            if !vcam_on {
                                if let Ok(ref mut writer) = shm {
                                    writer.set_inactive();
                                }
                            }
                            if !want_preview {
                                shared.lock().latest_preview = None;
                            }
                            if let Some((rx_fps_val, out_fps_val, kbps)) = stats_update {
                                let mut st = shared.lock();
                                st.rx_fps = rx_fps_val;
                                st.out_fps = out_fps_val;
                                st.rx_bitrate_kbps = kbps;
                                st.vcam_active = vcam_on && shm.is_ok();
                                drop(st);
                                if want_preview {
                                    request_ui_repaint(&repaint_ctx);
                                }
                            }
                        }
                    }

                    if stream_clean_close {
                        clean_remote_stop = true;
                        break;
                    }
                    if let Some(err_msg) = stream_err {
                        transient_err = Some(err_msg);
                        break;
                    }
                }
            }
        }

        if stop.load(Ordering::Relaxed) {
            break 'reconnect;
        }
        if clean_remote_stop {
            let mut st = shared.lock();
            st.status = ConnectionStatus::Disconnected;
            st.latest_preview = None;
            st.vcam_active = false;
            st.last_log = "Disconnected by phone".into();
            drop(st);
            request_ui_repaint(&repaint_ctx);
            break 'reconnect;
        }
        if let Some(err_msg) = transient_err {
            if reconnectable && reconnect_attempt < MAX_AUTO_RECONNECTS {
                {
                    let st = shared.lock();
                    saved_profile = Some((
                        st.camera_state.width,
                        st.camera_state.height,
                        st.camera_state.fps,
                        st.camera_state.codec,
                        st.camera_state.bitrate_kbps,
                        st.camera_state.camera_id.clone(),
                        st.camera_state.physical_id.clone(),
                        st.camera_state.audio_enabled,
                    ));
                }
                reconnect_attempt += 1;
                let msg = format!(
                    "Connection lost — reconnecting ({reconnect_attempt}/{MAX_AUTO_RECONNECTS})..."
                );
                {
                    let mut st = shared.lock();
                    st.status = ConnectionStatus::Connecting(msg.clone());
                    st.last_log = msg;
                    st.vcam_active = false;
                }
                request_ui_repaint(&repaint_ctx);
                let delay_ms = 1500 + (reconnect_attempt - 1) * 500;
                for _ in 0..(delay_ms / 100) {
                    if stop.load(Ordering::Relaxed) {
                        break 'reconnect;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                continue 'reconnect;
            }
            set_error(&shared, format!("Connection lost: {err_msg}"));
            request_ui_repaint(&repaint_ctx);
            break 'reconnect;
        }
        break 'reconnect;
    }

    if let Ok(ref mut writer) = shm {
        writer.set_inactive();
    }
    trim_working_set();
}

async fn send_cmd_wire(
    tx: &freecam_transport::framing::FrameSender,
    seq: u32,
    cmd: &CameraCommand,
) -> Result<(), freecam_transport::TransportError> {
    let frame = WireFrame::json(PacketType::Command, seq, now_micros(), cmd)?;
    tx.send_reliable(frame).await
}

fn set_error(shared: &Arc<Mutex<SharedDesktopState>>, msg: String) {
    let mut st = shared.lock();
    st.status = ConnectionStatus::Error(msg.clone());
    st.last_log = msg;
    st.vcam_active = false;
}

fn apply_optimistic(state: &mut ActiveCameraState, cmd: &CameraCommand) {
    match cmd {
        CameraCommand::SwitchCamera { camera_id, physical_id } => {
            state.camera_id = camera_id.clone();
            state.physical_id = physical_id.clone();
        }
        CameraCommand::SetStreamProfile { width, height, fps, codec, bitrate_kbps } => {
            state.width = *width;
            state.height = *height;
            state.fps = *fps;
            state.codec = *codec;
            state.bitrate_kbps = *bitrate_kbps;
        }
        CameraCommand::SetBitrate { bitrate_kbps } => state.bitrate_kbps = *bitrate_kbps,
        CameraCommand::SetZoom { ratio } => state.zoom_ratio = *ratio,
        CameraCommand::SetExposureMode { mode } => {
            state.exposure_mode = *mode;
            if *mode == freecam_protocol::camera::ExposureMode::Manual {
                state.ae_lock = false;
            }
        }
        CameraCommand::SetManualExposure { iso, exposure_time_ns } => {
            state.exposure_mode = freecam_protocol::camera::ExposureMode::Manual;
            state.ae_lock = false;
            state.manual_iso = *iso;
            state.manual_exposure_ns = *exposure_time_ns;
        }
        CameraCommand::SetExposureCompensation { ev_steps } => state.ev_compensation = *ev_steps,
        CameraCommand::SetAeLock { locked } => state.ae_lock = *locked,
        CameraCommand::SetFocusMode { mode } => state.focus_mode = *mode,
        CameraCommand::SetManualFocus { diopters } => {
            state.focus_mode = freecam_protocol::camera::FocusMode::Manual;
            state.manual_focus_diopters = *diopters;
        }
        CameraCommand::SetWhiteBalance { mode, kelvin } => {
            state.white_balance_mode = *mode;
            if *mode != freecam_protocol::camera::WhiteBalanceMode::Auto {
                state.awb_lock = false;
            }
            if let Some(k) = kelvin {
                state.manual_kelvin = *k;
            }
        }
        CameraCommand::SetAwbLock { locked } => state.awb_lock = *locked,
        CameraCommand::SetStabilization { mode } => state.stabilization = *mode,
        CameraCommand::SetTorch { enabled, strength } => {
            state.torch_enabled = *enabled;
            state.torch_strength = *strength;
        }
        CameraCommand::SetHdr { enabled } => state.hdr_enabled = *enabled,
        CameraCommand::SetTransform {
            rotation_deg,
            mirror_horizontal,
            mirror_vertical,
        } => {
            state.rotation_deg = *rotation_deg;
            state.mirror_horizontal = *mirror_horizontal;
            state.mirror_vertical = *mirror_vertical;
        }
        CameraCommand::SetAudioEnabled { enabled } => state.audio_enabled = *enabled,
        CameraCommand::TapToFocus { .. } => {
            state.focus_mode = freecam_protocol::camera::FocusMode::Auto;
        }
        CameraCommand::RequestKeyframe => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_budget_scales_down_when_unfocused_or_streaming_vcam() {
        assert_eq!(
            preview_budget(true, false, 1920, 60),
            (Duration::from_millis(83), 640)
        );
        assert_eq!(
            preview_budget(true, true, 1920, 30),
            (Duration::from_millis(83), 640)
        );
        assert_eq!(
            preview_budget(false, true, 1920, 30),
            (Duration::from_millis(33), 960)
        );
        assert_eq!(
            preview_budget(false, false, 3840, 30),
            (Duration::from_millis(33), 960)
        );
        assert_eq!(
            preview_budget(false, false, 1920, 60),
            (Duration::ZERO, 960)
        );
    }

    #[test]
    fn nv12_preview_respects_640_cap_for_1080p() {
        let w = 1920usize;
        let h = 1080usize;
        let nv12 = vec![128u8; w * h * 3 / 2];
        let img = build_preview_color_image_from_nv12(w as u32, h as u32, w as u32, &nv12, 640);
        assert_eq!(img.size, [640, 360]);
        assert_eq!(img.pixels.len(), 640 * 360);
    }
}
