//! Background async session manager for FreeCamHD Lite.
//! Zero-delay 60fps pipeline: Transport -> MF Low-Latency + AVX2 -> SharedFrameWriter (<0.05ms VCam wakeup)
//! + ultra-light throttled 480x270 GDI BGRA preview (or 0% GPU when Preview is off / minimized!).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use freecam_protocol::DEFAULT_DISCOVERY_PORT;
use freecam_protocol::camera::{
    ActiveCameraState, CameraCommand, DeviceCapabilities, StreamTelemetry, VideoCodec,
};
use freecam_protocol::frame::{PacketType, WireFrame, frame_flags};
use freecam_protocol::relay::PeerRole;
use freecam_transport::direct::{accept_reverse_phone, connect_direct, local_lan_ipv4};
use freecam_transport::discovery::{DiscoveredPhone, DiscoveryRegistry};
use freecam_transport::framing::now_micros;
use freecam_transport::public_net::{PublicRoute, connect_public_network};
use freecam_transport::usb::{AdbDevice, list_adb_devices, remove_adb_forward, setup_adb_forward};
use freecam_vcam::shm_io::{SharedFrameReader, SharedFrameWriter};

use crate::audio_output::{AudioOutputEngine, AudioPusher};
use crate::simulator::PhoneSimulator;
use crate::video_decoder::{
    DecodedFrame, VideoDecoder, transform_decoded_frame, transform_rgba_into, transformed_dims,
};

/// Advises Windows to trim unused pages from the process working set.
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

/// Custom Win32 message posted to the preview HWND when a fresh GDI preview frame is ready.
pub const WM_APP_PREVIEW_READY: u32 = 0x8000 + 101;
/// Custom Win32 message posted to the main HWND when connection status changes.
pub const WM_APP_STATUS_CHANGED: u32 = 0x8000 + 102;

/// Compact top-down BGRA32 preview buffer (max 480px wide = ~500 KB) for near-0% GPU GDI blitting.
#[derive(Default)]
pub struct PreviewDib {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    pub seq: u64,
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
            target_fps: 60,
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
    pub capabilities: Option<DeviceCapabilities>,
    pub camera_state: ActiveCameraState,
    pub telemetry: StreamTelemetry,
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
            capabilities: None,
            camera_state: ActiveCameraState::default(),
            telemetry: StreamTelemetry::default(),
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

#[derive(Default)]
pub struct UiNotifyHandles {
    pub main_hwnd: AtomicIsize,
    pub preview_hwnd: AtomicIsize,
    pub preview_enabled: AtomicBool,
    pub minimized: AtomicBool,
}

impl UiNotifyHandles {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            main_hwnd: AtomicIsize::new(0),
            preview_hwnd: AtomicIsize::new(0),
            preview_enabled: AtomicBool::new(true),
            minimized: AtomicBool::new(false),
        })
    }

    pub fn notify_preview_ready(&self) {
        #[cfg(windows)]
        {
            let raw = self.preview_hwnd.load(Ordering::Acquire);
            if raw != 0 {
                use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
                use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
                let hwnd = HWND(raw as *mut core::ffi::c_void);
                let _ = unsafe { PostMessageW(hwnd, WM_APP_PREVIEW_READY, WPARAM(0), LPARAM(0)) };
            }
        }
    }

    pub fn notify_status_changed(&self) {
        #[cfg(windows)]
        {
            let raw = self.main_hwnd.load(Ordering::Acquire);
            if raw != 0 {
                use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
                use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
                let hwnd = HWND(raw as *mut core::ffi::c_void);
                let _ = unsafe { PostMessageW(hwnd, WM_APP_STATUS_CHANGED, WPARAM(0), LPARAM(0)) };
            }
        }
    }
}

pub struct DesktopController {
    rt: tokio::runtime::Runtime,
    pub shared: Arc<Mutex<SharedDesktopState>>,
    pub preview_dib: Arc<Mutex<PreviewDib>>,
    pub ui_notify: Arc<UiNotifyHandles>,
    pub discovery: DiscoveryRegistry,
    pub audio: Mutex<AudioOutputEngine>,
    audio_pusher: AudioPusher,
    pub vcam_enabled: Arc<AtomicBool>,
    pub manual_bitrate_kbps: Arc<AtomicU32>,
    cmd_tx: Mutex<Option<mpsc::UnboundedSender<CameraCommand>>>,
    stop_flag: Mutex<Option<Arc<AtomicBool>>>,
    active_usb_forward: Mutex<Option<(String, u16)>>,
}

impl DesktopController {
    pub fn new() -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(1)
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
            preview_dib: Arc::new(Mutex::new(PreviewDib::default())),
            ui_notify: UiNotifyHandles::new(),
            discovery,
            audio,
            audio_pusher,
            vcam_enabled: Arc::new(AtomicBool::new(true)),
            manual_bitrate_kbps: Arc::new(AtomicU32::new(0)),
            cmd_tx: Mutex::new(None),
            stop_flag: Mutex::new(None),
            active_usb_forward: Mutex::new(None),
        }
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
            let dib = self.preview_dib.lock();
            if dib.width == 0 || dib.height == 0 || dib.bgra.is_empty() {
                return Err("No camera frame available to save yet".to_string());
            }
            rgba_buf.reserve(dib.bgra.len());
            for px in dib.bgra.chunks_exact(4) {
                rgba_buf.extend_from_slice(&[px[2], px[1], px[0], 255]);
            }
            (dib.width, dib.height)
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
        {
            let mut st = self.shared.lock();
            apply_optimistic(&mut st.camera_state, &cmd);
        }
        if let Some(tx) = self.cmd_tx.lock().as_ref() {
            let _ = tx.send(cmd);
        }
    }

    pub fn disconnect(&self) {
        if let Some(flag) = self.stop_flag.lock().take() {
            flag.store(true, Ordering::SeqCst);
        }
        *self.cmd_tx.lock() = None;
        self.audio.lock().stop();
        if let Some((serial, port)) = self.active_usb_forward.lock().take() {
            remove_adb_forward(&serial, port);
        }
        self.manual_bitrate_kbps.store(0, Ordering::Relaxed);
        {
            let mut st = self.shared.lock();
            st.status = ConnectionStatus::Disconnected;
            st.capabilities = None;
            st.telemetry = StreamTelemetry::default();
            st.frame_seq = 0;
            st.rx_fps = 0.0;
            st.out_fps = 0.0;
            st.rx_bitrate_kbps = 0;
            st.rtt_ms = 0.0;
            st.decoder_backend = "Ready".into();
            st.vcam_active = false;
            st.last_log = "Ready".into();
        }
        {
            let mut dib = self.preview_dib.lock();
            dib.width = 0;
            dib.height = 0;
            dib.bgra.clear();
            dib.bgra.shrink_to_fit();
        }
        trim_working_set();
        self.ui_notify.notify_preview_ready();
        self.ui_notify.notify_status_changed();
    }

    pub fn connect(&self, target: ConnectTarget, opts: ConnectOptions) {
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
        let preview_dib = self.preview_dib.clone();
        let ui_notify = self.ui_notify.clone();
        let audio = self.audio_pusher.clone();
        let vcam_enabled = self.vcam_enabled.clone();
        let manual_bitrate = self.manual_bitrate_kbps.clone();

        if let ConnectTarget::Usb {
            ref serial,
            local_port,
            ..
        } = target
        {
            *self.active_usb_forward.lock() = Some((serial.clone(), local_port));
        }

        self.rt.spawn(async move {
            match target {
                ConnectTarget::Simulator => {
                    run_simulator_session(
                        shared,
                        preview_dib,
                        ui_notify,
                        audio,
                        vcam_enabled,
                        opts,
                        cmd_rx,
                        stop,
                    )
                    .await;
                }
                other => {
                    run_network_session(
                        other,
                        shared,
                        preview_dib,
                        ui_notify,
                        audio,
                        vcam_enabled,
                        manual_bitrate,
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

/// Downsamples full-res RGBA8 (e.g. 1920x1080) into a compact top-down BGRA32 preview buffer
/// (<= 480px wide = ~500 KB) so Win32 GDI uses <1% GPU while OBS VCam receives native resolution.
fn maybe_update_preview_dib_from_rgba(
    width: u32,
    height: u32,
    rgba: &[u8],
    seq: u64,
    preview_dib: &Arc<Mutex<PreviewDib>>,
    ui_notify: &Arc<UiNotifyHandles>,
    last_preview_at: &mut Instant,
) {
    if !ui_notify.preview_enabled.load(Ordering::Relaxed)
        || ui_notify.minimized.load(Ordering::Relaxed)
    {
        return;
    }
    if last_preview_at.elapsed() < Duration::from_millis(14) {
        return;
    }
    *last_preview_at = Instant::now();

    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || rgba.len() < w * h * 4 {
        return;
    }
    let max_dim = w.max(h);
    let step = if max_dim > 480 { (max_dim + 479) / 480 } else { 1 };
    let pw = (w + step - 1) / step;
    let ph = (h + step - 1) / step;
    let need = pw * ph * 4;

    {
        let mut dib = preview_dib.lock();
        dib.width = pw as u32;
        dib.height = ph as u32;
        dib.seq = seq;
        if dib.bgra.len() != need {
            dib.bgra.resize(need, 255);
        }
        let dst = &mut dib.bgra;
        for py in 0..ph {
            let sy = (py * step).min(h - 1);
            let srow = &rgba[sy * w * 4..(sy + 1) * w * 4];
            let drow = &mut dst[py * pw * 4..(py + 1) * pw * 4];
            for px in 0..pw {
                let si = (px * step).min(w - 1) * 4;
                let di = px * 4;
                drow[di] = srow[si + 2];     // B
                drow[di + 1] = srow[si + 1]; // G
                drow[di + 2] = srow[si];     // R
                drow[di + 3] = 255;          // A
            }
        }
    }
    ui_notify.notify_preview_ready();
}

async fn run_simulator_session(
    shared: Arc<Mutex<SharedDesktopState>>,
    preview_dib: Arc<Mutex<PreviewDib>>,
    ui_notify: Arc<UiNotifyHandles>,
    audio: AudioPusher,
    vcam_enabled: Arc<AtomicBool>,
    opts: ConnectOptions,
    mut cmd_rx: mpsc::UnboundedReceiver<CameraCommand>,
    stop: Arc<AtomicBool>,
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
            mode_badge: "LOCAL SIMULATOR".into(),
            encrypted: true,
        };
        st.capabilities = Some(sim.capabilities.clone());
        st.camera_state = sim.state.clone();
        st.decoder_backend = "Studio Simulator (GDI Lite)".into();
        st.vcam_error = shm.as_ref().err().cloned();
        st.last_log = "Test Camera active — Virtual Camera receives full native FPS.".into();
    }
    ui_notify.notify_status_changed();

    let mut cur_fps = sim.state.fps.clamp(24, 120);
    let mut frame_interval =
        tokio::time::interval(Duration::from_micros(1_000_000 / (cur_fps as u64)));
    let mut seq = 0u64;
    let mut fps_window_start = Instant::now();
    let mut fps_frames = 0u32;
    let mut last_preview_at = Instant::now() - Duration::from_secs(1);

    while !stop.load(Ordering::Relaxed) {
        frame_interval.tick().await;
        if stop.load(Ordering::Relaxed) {
            break;
        }

        while let Ok(cmd) = cmd_rx.try_recv() {
            sim.apply_command(cmd);
        }
        let target_fps = sim.state.fps.clamp(24, 120);
        if target_fps != cur_fps {
            cur_fps = target_fps;
            frame_interval =
                tokio::time::interval(Duration::from_micros(1_000_000 / (cur_fps as u64)));
        }

        let want_preview = ui_notify.preview_enabled.load(Ordering::Relaxed)
            && !ui_notify.minimized.load(Ordering::Relaxed);
        let want_vcam = vcam_enabled.load(Ordering::Relaxed);

        let vcam_pushed = if want_preview || want_vcam {
            let (raw_w, raw_h, raw_rgba) = sim.render_next_frame();
            let (out_w, out_h) = transformed_dims(raw_w, raw_h, sim.state.rotation_deg);
            if want_vcam {
                if let Ok(ref mut writer) = shm {
                    writer.write_frame_with(out_w, out_h, cur_fps, now_micros(), |dst| {
                        transform_rgba_into(
                            raw_w,
                            raw_h,
                            &raw_rgba,
                            sim.state.rotation_deg,
                            sim.state.mirror_horizontal,
                            sim.state.mirror_vertical,
                            dst,
                        );
                        maybe_update_preview_dib_from_rgba(
                            out_w,
                            out_h,
                            dst,
                            seq + 1,
                            &preview_dib,
                            &ui_notify,
                            &mut last_preview_at,
                        );
                    })
                } else {
                    false
                }
            } else {
                if let Ok(ref mut writer) = shm {
                    writer.set_inactive();
                }
                if want_preview {
                    let frame = transform_decoded_frame(
                        DecodedFrame::new_unpooled(raw_w, raw_h, raw_rgba, "Studio Simulator"),
                        sim.state.rotation_deg,
                        sim.state.mirror_horizontal,
                        sim.state.mirror_vertical,
                    );
                    maybe_update_preview_dib_from_rgba(
                        frame.width,
                        frame.height,
                        &frame.rgba,
                        seq + 1,
                        &preview_dib,
                        &ui_notify,
                        &mut last_preview_at,
                    );
                }
                false
            }
        } else {
            if let Ok(ref mut writer) = shm {
                writer.set_inactive();
            }
            false
        };

        if sim.state.audio_enabled {
            let pcm = sim.next_audio_chunk();
            audio.push_pcm_i16(&pcm, false);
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

        {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let mut st = shared.lock();
            if stop.load(Ordering::Relaxed) {
                break;
            }
            st.frame_seq = seq;
            st.vcam_active = vcam_pushed;
            st.rtt_ms = 0.5;
            st.rx_bitrate_kbps = sim.state.bitrate_kbps;
            st.telemetry = sim.telemetry();
            if let Some(fps) = computed_fps {
                st.rx_fps = fps;
                st.out_fps = fps;
            }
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
    preview_dib: Arc<Mutex<PreviewDib>>,
    ui_notify: Arc<UiNotifyHandles>,
    audio: AudioPusher,
    vcam_enabled: Arc<AtomicBool>,
    manual_bitrate: Arc<AtomicU32>,
    opts: ConnectOptions,
    mut cmd_rx: mpsc::UnboundedReceiver<CameraCommand>,
    stop: Arc<AtomicBool>,
) {
    let local_ip = local_lan_ipv4().unwrap_or_else(|| "127.0.0.1".into());
    let connect_label = match &target {
        ConnectTarget::Usb { serial, .. } => format!("Connecting via USB (ADB {serial})..."),
        ConnectTarget::WifiDirectOrLan { addr, .. } => format!("Connecting to {addr}..."),
        ConnectTarget::WifiServer { port, .. } => {
            format!("Server listening on {local_ip}:{port} — waiting for phone...")
        }
        ConnectTarget::PublicNetwork {
            relay_addr,
            room_code,
            ..
        } => {
            format!("Joining Public Room {room_code} via {relay_addr}...")
        }
        ConnectTarget::Simulator => unreachable!(),
    };
    {
        let mut st = shared.lock();
        st.status = ConnectionStatus::Connecting(connect_label.clone());
        st.last_log = connect_label;
    }
    ui_notify.notify_status_changed();

    let hostname = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PirateCam-Lite".into());

    let established = match target {
        ConnectTarget::Usb {
            serial,
            local_port,
            remote_port,
        } => {
            if let Err(e) = setup_adb_forward(&serial, local_port, remote_port) {
                set_error(&shared, &ui_notify, format!("ADB forward failed: {e}"));
                return;
            }
            let addr: SocketAddr = format!("127.0.0.1:{local_port}").parse().unwrap();
            match connect_direct(addr, &hostname, "", false).await {
                Ok((tx, rx, hs)) => (tx, rx, hs.peer_name, "USB ADB".to_string(), hs.encrypted),
                Err(e) => {
                    set_error(
                        &shared,
                        &ui_notify,
                        format!("USB connection failed (open PirateCam on phone first): {e}"),
                    );
                    return;
                }
            }
        }
        ConnectTarget::WifiDirectOrLan {
            addr,
            passphrase,
            e2ee,
        } => {
            let parsed: SocketAddr = match addr.parse() {
                Ok(a) => a,
                Err(e) => {
                    set_error(&shared, &ui_notify, format!("Invalid IP:Port '{addr}': {e}"));
                    return;
                }
            };
            let badge = if addr.starts_with("192.168.49.") {
                "WI-FI DIRECT".to_string()
            } else {
                "WI-FI LAN".to_string()
            };
            match connect_direct(parsed, &hostname, &passphrase, e2ee).await {
                Ok((tx, rx, hs)) => (tx, rx, hs.peer_name, badge, hs.encrypted),
                Err(e) => {
                    set_error(&shared, &ui_notify, format!("Wi-Fi to {addr} failed: {e}"));
                    return;
                }
            }
        }
        ConnectTarget::WifiServer {
            port,
            passphrase,
            e2ee,
        } => {
            let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
            let listener = match TcpListener::bind(bind_addr).await {
                Ok(l) => l,
                Err(e) => {
                    set_error(&shared, &ui_notify, format!("Failed to open port {port}: {e}"));
                    return;
                }
            };
            match accept_reverse_phone(&listener, &hostname, &passphrase, e2ee, &stop).await {
                Ok((tx, rx, hs, _peer)) => {
                    (tx, rx, hs.peer_name, "WIFI SERVER".to_string(), hs.encrypted)
                }
                Err(freecam_transport::TransportError::Closed) => return,
                Err(e) => {
                    set_error(&shared, &ui_notify, format!("WiFi Server failed: {e}"));
                    return;
                }
            }
        }
        ConnectTarget::PublicNetwork {
            relay_addr,
            room_code,
            passphrase,
        } => {
            match connect_public_network(
                &relay_addr,
                &room_code,
                PeerRole::Desktop,
                &hostname,
                &passphrase,
            )
            .await
            {
                Ok((tx, rx, info)) => {
                    let badge = match info.route {
                        PublicRoute::DirectP2pVerified { .. } => "PUBLIC P2P+E2EE".to_string(),
                        PublicRoute::EncryptedRelay { .. } => "PUBLIC RELAY E2EE".to_string(),
                    };
                    (tx, rx, info.peer_name, badge, info.handshake.encrypted)
                }
                Err(e) => {
                    set_error(&shared, &ui_notify, format!("Public Network failed: {e}"));
                    return;
                }
            }
        }
        ConnectTarget::Simulator => unreachable!(),
    };

    let (tx, mut rx, peer_name, mode_badge, encrypted) = established;
    let mut decoder = VideoDecoder::new();
    let mut shm = SharedFrameWriter::create_or_open();
    let desired_fps = opts.target_fps.clamp(24, 120);
    let desired_bitrate = recommended_bitrate_kbps(1920, 1080, desired_fps);

    {
        let mut st = shared.lock();
        st.session_id = st.session_id.wrapping_add(1).max(1);
        st.status = ConnectionStatus::Connected {
            peer_name: peer_name.clone(),
            mode_badge: mode_badge.clone(),
            encrypted,
        };
        st.camera_state.audio_enabled = opts.audio_enabled;
        st.camera_state.fps = desired_fps;
        st.camera_state.bitrate_kbps = desired_bitrate;
        st.decoder_backend = decoder.active_h264_backend().to_string();
        st.vcam_error = shm.as_ref().err().cloned();
        st.last_log = format!("Connected to {peer_name} ({mode_badge})");
    }
    ui_notify.notify_status_changed();

    let _ = send_cmd_wire(
        &tx,
        1,
        &CameraCommand::SetAudioEnabled {
            enabled: opts.audio_enabled,
        },
    )
    .await;
    let _ = send_cmd_wire(
        &tx,
        2,
        &CameraCommand::SetStreamProfile {
            width: 1920,
            height: 1080,
            fps: desired_fps,
            codec: VideoCodec::H264,
            bitrate_kbps: desired_bitrate,
        },
    )
    .await;
    let _ = send_cmd_wire(&tx, 3, &CameraCommand::RequestKeyframe).await;

    let mut ping_interval = tokio::time::interval(Duration::from_secs(1));
    let mut cmd_seq = 4u32;
    let mut frame_seq = 0u64;
    let mut active_target_fps = desired_fps;
    let mut frame_gate = freecam_protocol::pacing::FrameRateGate::new(desired_fps);
    let session_start = Instant::now();
    let mut fps_window_start = Instant::now();
    let mut rx_frames = 0u32;
    let mut out_frames = 0u32;
    let mut rx_bytes_window = 0usize;
    let mut pending_video: Vec<WireFrame> = Vec::with_capacity(8);
    let mut last_preview_at = Instant::now() - Duration::from_secs(1);

    while !stop.load(Ordering::Relaxed) {
        tokio::select! {
            _ = ping_interval.tick() => {
                let ts = now_micros();
                let ping = WireFrame::new(PacketType::Ping, 0, cmd_seq, ts, ts.to_le_bytes().to_vec());
                cmd_seq = cmd_seq.wrapping_add(1);
                if tx.send_reliable(ping).await.is_err() {
                    break;
                }
            }
            Some(cmd) = cmd_rx.recv() => {
                if let CameraCommand::SetStreamProfile { fps, .. } = &cmd {
                    active_target_fps = (*fps).clamp(24, 120);
                    frame_gate.set_target_fps(active_target_fps);
                }
                if send_cmd_wire(&tx, cmd_seq, &cmd).await.is_err() {
                    break;
                }
                cmd_seq = cmd_seq.wrapping_add(1);
            }
            maybe_frame = rx.recv() => {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let Some(frame_res) = maybe_frame else { break };
                let first_frame = match frame_res {
                    Ok(f) => f,
                    Err(e) => {
                        set_error(&shared, &ui_notify, format!("Connection lost: {e}"));
                        break;
                    }
                };

                pending_video.clear();
                let mut stream_err: Option<String> = None;

                let mut handle_non_video = |frame: WireFrame| {
                    match frame.header.packet_type {
                        PacketType::Capabilities => {
                            if let Ok(caps) = frame.parse_json::<DeviceCapabilities>() {
                                let manual_bps = manual_bitrate.load(Ordering::Relaxed);
                                let mut st = shared.lock();
                                let prev_rot = st.camera_state.rotation_deg;
                                let prev_mh = st.camera_state.mirror_horizontal;
                                let prev_mv = st.camera_state.mirror_vertical;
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
                                frame_gate.set_target_fps(active_target_fps);
                                st.camera_state = caps.active_state.clone();
                                st.camera_state.audio_enabled = opts.audio_enabled;
                                st.camera_state.width = clamped_w;
                                st.camera_state.height = clamped_h;
                                st.camera_state.fps = active_target_fps;
                                st.camera_state.rotation_deg = prev_rot;
                                st.camera_state.mirror_horizontal = prev_mh;
                                st.camera_state.mirror_vertical = prev_mv;
                                st.camera_state.bitrate_kbps = if manual_bps > 0 {
                                    manual_bps
                                } else {
                                    desired_bitrate
                                };
                                st.capabilities = Some(caps);
                                st.last_log = scan_msg;
                            }
                            ui_notify.notify_status_changed();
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
                            if f.header.packet_type == PacketType::VideoFrame {
                                if opts.video_enabled {
                                    pending_video.push(f);
                                }
                            } else {
                                handle_non_video(f);
                            }
                        }
                        Err(e) => {
                            stream_err = Some(format!("Connection lost: {e}"));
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

                    for f in &pending_video[..start_idx] {
                        if f.is_codec_config() {
                            let _ = decoder.decode(f.video_codec(), &f.payload, true, false);
                        }
                    }

                    let (rot, mh, mv, fps_target) = {
                        let st = shared.lock();
                        (
                            st.camera_state.rotation_deg,
                            st.camera_state.mirror_horizontal,
                            st.camera_state.mirror_vertical,
                            st.camera_state.fps,
                        )
                    };
                    active_target_fps = fps_target.clamp(24, 120);
                    frame_gate.set_target_fps(active_target_fps);

                    let slice = &pending_video[start_idx..];
                    let non_config_count = slice.iter().filter(|f| !f.is_codec_config()).count();
                    let mut emit_flags = vec![false; slice.len()];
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

                    let want_preview = ui_notify.preview_enabled.load(Ordering::Relaxed)
                        && !ui_notify.minimized.load(Ordering::Relaxed);
                    let want_vcam = vcam_enabled.load(Ordering::Relaxed);
                    let need_pixels = want_preview || want_vcam;
                    if !need_pixels {
                        decoder.clear_frame_pool();
                    }

                    let backlog_mode = non_config_count >= 3;
                    let mut last_emitted: Option<(DecodedFrame, u64)> = None;

                    for (idx, vf) in slice.iter().enumerate() {
                        let is_cfg = vf.is_codec_config();
                        let produce_rgba = if is_cfg || !need_pixels {
                            false
                        } else if backlog_mode {
                            last_emit_idx == Some(idx)
                        } else {
                            emit_flags[idx]
                        };
                        if let Some(dec) = decoder.decode(vf.video_codec(), &vf.payload, is_cfg, produce_rgba) {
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

                    if let Some((dec, ts_us)) = last_emitted {
                        let backend_name = dec.backend;
                        let (out_w, out_h) = transformed_dims(dec.width, dec.height, rot);
                        let vcam_pushed = if want_vcam {
                            if let Ok(ref mut writer) = shm {
                                writer.write_frame_with(out_w, out_h, active_target_fps, ts_us, |dst| {
                                    transform_rgba_into(
                                        dec.width,
                                        dec.height,
                                        &dec.rgba,
                                        rot,
                                        mh,
                                        mv,
                                        dst,
                                    );
                                    maybe_update_preview_dib_from_rgba(
                                        out_w,
                                        out_h,
                                        dst,
                                        frame_seq,
                                        &preview_dib,
                                        &ui_notify,
                                        &mut last_preview_at,
                                    );
                                })
                            } else {
                                false
                            }
                        } else {
                            if let Ok(ref mut writer) = shm {
                                writer.set_inactive();
                            }
                            if want_preview {
                                let transformed = transform_decoded_frame(dec, rot, mh, mv);
                                maybe_update_preview_dib_from_rgba(
                                    transformed.width,
                                    transformed.height,
                                    &transformed.rgba,
                                    frame_seq,
                                    &preview_dib,
                                    &ui_notify,
                                    &mut last_preview_at,
                                );
                            }
                            false
                        };

                        {
                            if stop.load(Ordering::Relaxed) {
                                break;
                            }
                            let mut st = shared.lock();
                            if stop.load(Ordering::Relaxed) {
                                break;
                            }
                            st.decoder_backend = backend_name.to_string();
                            st.frame_seq = frame_seq;
                            st.vcam_active = vcam_pushed;
                            if let Some((rx_fps_val, out_fps_val, kbps)) = stats_update {
                                st.rx_fps = rx_fps_val;
                                st.out_fps = out_fps_val;
                                st.rx_bitrate_kbps = kbps;
                            }
                        }
                    } else {
                        if !want_vcam {
                            if let Ok(ref mut writer) = shm {
                                writer.set_inactive();
                            }
                        }
                        if let Some((rx_fps_val, out_fps_val, kbps)) = stats_update {
                            let mut st = shared.lock();
                            st.rx_fps = rx_fps_val;
                            st.out_fps = out_fps_val;
                            st.rx_bitrate_kbps = kbps;
                            st.vcam_active = want_vcam && shm.is_ok();
                        }
                    }
                }

                if let Some(err_msg) = stream_err {
                    set_error(&shared, &ui_notify, err_msg);
                    break;
                }
            }
        }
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

fn set_error(
    shared: &Arc<Mutex<SharedDesktopState>>,
    ui_notify: &Arc<UiNotifyHandles>,
    msg: String,
) {
    let mut st = shared.lock();
    st.status = ConnectionStatus::Error(msg.clone());
    st.last_log = msg;
    st.vcam_active = false;
    drop(st);
    ui_notify.notify_status_changed();
}

fn apply_optimistic(state: &mut ActiveCameraState, cmd: &CameraCommand) {
    match cmd {
        CameraCommand::SwitchCamera {
            camera_id,
            physical_id,
        } => {
            state.camera_id = camera_id.clone();
            state.physical_id = physical_id.clone();
        }
        CameraCommand::SetStreamProfile {
            width,
            height,
            fps,
            codec,
            bitrate_kbps,
        } => {
            state.width = *width;
            state.height = *height;
            state.fps = *fps;
            state.codec = *codec;
            state.bitrate_kbps = *bitrate_kbps;
        }
        CameraCommand::SetBitrate { bitrate_kbps } => state.bitrate_kbps = *bitrate_kbps,
        CameraCommand::SetZoom { ratio } => state.zoom_ratio = *ratio,
        CameraCommand::SetExposureMode { mode } => state.exposure_mode = *mode,
        CameraCommand::SetManualExposure {
            iso,
            exposure_time_ns,
        } => {
            state.exposure_mode = freecam_protocol::camera::ExposureMode::Manual;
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
        CameraCommand::TapToFocus { .. } | CameraCommand::RequestKeyframe => {}
    }
}
