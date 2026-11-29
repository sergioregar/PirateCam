//! FreeCamHD Android Rust Native Core (`libfreecam_android.so`).
//!
//! Bridges zero-copy hardware MediaCodec video NALs, JPEG snapshots, and AudioRecord PCM
//! buffers from Kotlin/Camera2 directly into FreeCamHD's Rust transport layer:
//! - Mode 1: Wi-Fi LAN & Wi-Fi Direct server
//! - Mode 2: USB (ADB port forwarding)
//! - Mode 3: Reverse Connect (`Create WiFi Server` on Desktop -> Phone connects out)
//! - Mode 4: Public Network (P2P NAT + Zero-Knowledge E2EE Relay)
//! - Built-in HTTP/1.1 IP Cam server (`/`, `/video`, `/snapshot.jpg`) on the same port!

pub mod http_cam;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use jni::objects::{GlobalRef, JByteBuffer, JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jint, jlong};
use jni::{JNIEnv, JavaVM};
use parking_lot::Mutex;
use tokio::net::TcpListener;
use tokio::sync::watch;

use freecam_protocol::DEFAULT_STREAM_PORT;
use freecam_protocol::discovery::{DISCOVERY_MAGIC, DiscoveryBeacon};
use freecam_protocol::frame::{PacketType, WireFrame, WireVideoCodec, frame_flags};
use freecam_protocol::relay::PeerRole;
use freecam_transport::direct::{connect_reverse_to_desktop, perform_server_handshake};
use freecam_transport::discovery::run_beacon_broadcaster;
use freecam_transport::framing::{FrameReceiver, FrameSender, now_micros};
use freecam_transport::public_net::{PublicRoute, connect_public_network};

use crate::http_cam::{HttpCamHub, handle_http_connection};

struct AndroidCoreState {
    rt: tokio::runtime::Runtime,
    jvm: JavaVM,
    callback: GlobalRef,
    device_name: String,
    model: String,
    lens_count: u8,
    capabilities_json: Mutex<Option<String>>,
    active_sender: Mutex<Option<FrameSender>>,
    shutdown_tx: Mutex<Option<watch::Sender<bool>>>,
    session_cancel_tx: Mutex<Option<watch::Sender<bool>>>,
    active_session_id: AtomicU64,
    seq_counter: AtomicU32,
    http_hub: Arc<HttpCamHub>,
    native_client_connected: AtomicBool,
}

static CORE: OnceLock<Mutex<Option<Arc<AndroidCoreState>>>> = OnceLock::new();

fn core_slot() -> &'static Mutex<Option<Arc<AndroidCoreState>>> {
    CORE.get_or_init(|| Mutex::new(None))
}

impl AndroidCoreState {
    fn notify_status(&self, status: &str, connected: bool) {
        if let Ok(mut env) = self.jvm.attach_current_thread() {
            if let Ok(jstatus) = env.new_string(status) {
                let _ = env.call_method(
                    self.callback.as_obj(),
                    "onNativeStatusChanged",
                    "(Ljava/lang/String;Z)V",
                    &[JValue::Object(&jstatus), JValue::Bool(if connected { 1 } else { 0 })],
                );
            }
        }
    }

    fn notify_demand(&self) {
        let need_video = self.native_client_connected.load(Ordering::Acquire);
        let need_http_jpeg = self.http_hub.active_viewer_count() > 0;
        if let Ok(mut env) = self.jvm.attach_current_thread() {
            let _ = env.call_method(
                self.callback.as_obj(),
                "onNativeCameraDemandChanged",
                "(ZZ)V",
                &[
                    JValue::Bool(if need_video { 1 } else { 0 }),
                    JValue::Bool(if need_http_jpeg { 1 } else { 0 }),
                ],
            );
        }
    }

    fn dispatch_command_json(&self, cmd_json: &str) {
        if let Ok(mut env) = self.jvm.attach_current_thread() {
            if let Ok(jcmd) = env.new_string(cmd_json) {
                let _ = env.call_method(
                    self.callback.as_obj(),
                    "onNativeCameraCommand",
                    "(Ljava/lang/String;)V",
                    &[JValue::Object(&jcmd)],
                );
            }
        }
    }

    fn cancel_current_session(&self) {
        if let Some(tx) = self.session_cancel_tx.lock().take() {
            let _ = tx.send(true);
        }
    }

    fn stop_active_tasks(&self) {
        self.cancel_current_session();
        self.active_session_id.fetch_add(1, Ordering::SeqCst);
        if let Some(tx) = self.shutdown_tx.lock().take() {
            let _ = tx.send(true);
        }
        *self.active_sender.lock() = None;
        self.native_client_connected.store(false, Ordering::Release);
        self.http_hub.clear_cache();
        self.notify_demand();
    }

    fn install_session(
        self: &Arc<Self>,
        tx: FrameSender,
        mut rx: FrameReceiver,
        peer_label: String,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        const PEER_HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(8);
        let sid = self.active_session_id.fetch_add(1, Ordering::SeqCst) + 1;
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        if let Some(old_tx) = self.session_cancel_tx.lock().replace(cancel_tx) {
            let _ = old_tx.send(true);
        }

        *self.active_sender.lock() = Some(tx.clone());
        self.native_client_connected.store(true, Ordering::Release);
        self.notify_demand();
        self.notify_status(&peer_label, true);

        // Immediately send full Camera2 DeviceCapabilities JSON upon connection
        if let Some(caps) = self.capabilities_json.lock().clone() {
            let seq = self.seq_counter.fetch_add(1, Ordering::Relaxed);
            let frame = WireFrame::new(
                PacketType::Capabilities,
                0,
                seq,
                now_micros(),
                Bytes::from(caps.into_bytes()),
            );
            let tx_cap = tx.clone();
            self.rt.spawn(async move {
                let _ = tx_cap.send_reliable(frame).await;
            });
        }

        let core = self.clone();
        self.rt.spawn(async move {
            loop {
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    changed = cancel_rx.changed() => {
                        if changed.is_err() || *cancel_rx.borrow() {
                            break;
                        }
                    }
                    maybe_timed = tokio::time::timeout(PEER_HEARTBEAT_TIMEOUT, rx.recv()) => {
                        let Ok(Some(frame_res)) = maybe_timed else { break };
                        let frame = match frame_res {
                            Ok(f) => f,
                            Err(_) => break,
                        };
                        match frame.header.packet_type {
                            PacketType::Ping => {
                                let seq = core.seq_counter.fetch_add(1, Ordering::Relaxed);
                                let pong = WireFrame::new(
                                    PacketType::Pong,
                                    0,
                                    seq,
                                    now_micros(),
                                    frame.payload,
                                );
                                if tx.send_reliable(pong).await.is_err() {
                                    break;
                                }
                            }
                            PacketType::Command => {
                                if let Ok(json_str) = std::str::from_utf8(&frame.payload) {
                                    core.dispatch_command_json(json_str);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            if core.active_session_id.load(Ordering::SeqCst) == sid {
                *core.active_sender.lock() = None;
                core.native_client_connected.store(false, Ordering::Release);
                core.notify_demand();
                core.notify_status("", false);
            }
        });
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_freecamhd_android_bridge_RustNativeBridge_nativeInit(
    mut env: JNIEnv,
    _class: JClass,
    device_name: JString,
    model: JString,
    lens_count: jint,
    callback_obj: JObject,
) {
    let dev_name: String = env
        .get_string(&device_name)
        .map(|s| s.into())
        .unwrap_or_else(|_| "Android Phone".into());
    let dev_model: String = env
        .get_string(&model)
        .map(|s| s.into())
        .unwrap_or_else(|_| "Unknown".into());

    let Ok(jvm) = env.get_java_vm() else { return };
    let Ok(callback) = env.new_global_ref(callback_obj) else { return };

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()
    {
        Ok(r) => r,
        Err(_) => return,
    };

    let state = Arc::new(AndroidCoreState {
        rt,
        jvm,
        callback,
        device_name: dev_name,
        model: dev_model,
        lens_count: lens_count.clamp(1, 32) as u8,
        capabilities_json: Mutex::new(None),
        active_sender: Mutex::new(None),
        shutdown_tx: Mutex::new(None),
        session_cancel_tx: Mutex::new(None),
        active_session_id: AtomicU64::new(0),
        seq_counter: AtomicU32::new(1),
        http_hub: Arc::new(HttpCamHub::new()),
        native_client_connected: AtomicBool::new(false),
    });

    let mut slot = core_slot().lock();
    if let Some(old) = slot.take() {
        old.stop_active_tasks();
    }
    *slot = Some(state);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_freecamhd_android_bridge_RustNativeBridge_nativeUpdateCapabilities(
    mut env: JNIEnv,
    _class: JClass,
    caps_json: JString,
) {
    let Ok(json_str) = env.get_string(&caps_json).map(String::from) else {
        return;
    };
    let core = match core_slot().lock().clone() {
        Some(c) => c,
        None => return,
    };
    *core.capabilities_json.lock() = Some(json_str.clone());

    if let Some(tx) = core.active_sender.lock().clone() {
        let seq = core.seq_counter.fetch_add(1, Ordering::Relaxed);
        let frame = WireFrame::new(
            PacketType::Capabilities,
            0,
            seq,
            now_micros(),
            Bytes::from(json_str.into_bytes()),
        );
        core.rt.spawn(async move {
            let _ = tx.send_reliable(frame).await;
        });
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_freecamhd_android_bridge_RustNativeBridge_nativeStartServer(
    mut env: JNIEnv,
    _class: JClass,
    port: jint,
    passphrase: JString,
    enable_e2ee: jboolean,
    transport_hint: JString,
    wifi_direct_ssid: JString,
) {
    let core = match core_slot().lock().clone() {
        Some(c) => c,
        None => return,
    };
    let pass: String = env
        .get_string(&passphrase)
        .map(String::from)
        .unwrap_or_default();
    let hint: String = env
        .get_string(&transport_hint)
        .map(String::from)
        .unwrap_or_else(|_| "wifi_lan".into());
    let ssid: String = env
        .get_string(&wifi_direct_ssid)
        .map(String::from)
        .unwrap_or_default();
    let listen_port = if port > 0 && port <= 65535 {
        port as u16
    } else {
        DEFAULT_STREAM_PORT
    };
    let e2ee = enable_e2ee != 0;

    core.stop_active_tasks();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    *core.shutdown_tx.lock() = Some(shutdown_tx);

    // 1. Spawn UDP LAN + Wi-Fi Direct discovery beacon
    let beacon = DiscoveryBeacon {
        magic: DISCOVERY_MAGIC.into(),
        device_name: core.device_name.clone(),
        model: core.model.clone(),
        stream_port: listen_port,
        transport_hint: hint.clone(),
        wifi_direct_ssid: if ssid.is_empty() { None } else { Some(ssid) },
        lens_count: core.lens_count,
        app_version: env!("CARGO_PKG_VERSION").into(),
    };
    let beacon_rx = shutdown_rx.clone();
    core.rt.spawn(async move {
        let _ = run_beacon_broadcaster(beacon, beacon_rx).await;
    });

    // 2. Spawn single-port TCP server handling BOTH binary `FCHD` clients AND HTTP `/video` browsers
    let srv_core = core.clone();
    let mut srv_shutdown = shutdown_rx.clone();
    core.rt.spawn(async move {
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), listen_port);
        let listener = match TcpListener::bind(bind_addr).await {
            Ok(l) => l,
            Err(e) => {
                srv_core.notify_status(&format!("Failed to bind port {listen_port}: {e}"), false);
                return;
            }
        };
        srv_core.notify_status("", false);

        loop {
            tokio::select! {
                changed = srv_shutdown.changed() => {
                    if changed.is_err() || *srv_shutdown.borrow() {
                        break;
                    }
                }
                accepted = listener.accept() => {
                    let Ok((stream, remote_addr)) = accepted else { continue };
                    let conn_core = srv_core.clone();
                    let conn_pass = pass.clone();
                    let conn_hint = hint.clone();
                    let conn_shutdown = srv_shutdown.clone();

                    srv_core.rt.spawn(async move {
                        let mut peek_buf = [0u8; 4];
                        let peeked = tokio::time::timeout(
                            Duration::from_secs(3),
                            stream.peek(&mut peek_buf),
                        ).await;

                        let is_http = matches!(
                            peeked,
                            Ok(Ok(n)) if n >= 4 && (&peek_buf == b"GET " || &peek_buf == b"HEAD" || &peek_buf == b"POST")
                        );

                        if is_http {
                            let cmd_core = conn_core.clone();
                            let demand_core = conn_core.clone();
                            handle_http_connection(
                                stream,
                                conn_core.http_hub.clone(),
                                move |cmd_json| cmd_core.dispatch_command_json(cmd_json),
                                move |_need_http| demand_core.notify_demand(),
                            )
                            .await;
                        } else {
                            let is_usb_loopback = remote_addr.ip().is_loopback();
                            let use_e2ee = if is_usb_loopback { false } else { e2ee };
                            match perform_server_handshake(
                                stream,
                                &conn_core.device_name,
                                "android",
                                &conn_pass,
                                use_e2ee,
                            )
                            .await
                            {
                                Ok((tx, rx, hs)) => {
                                    let mode = if is_usb_loopback {
                                        "USB ADB"
                                    } else if conn_hint == "wifi_direct" {
                                        "Wi-Fi Direct"
                                    } else {
                                        "Wi-Fi LAN"
                                    };
                                    let label = format!(
                                        "Connected: {} ({mode}{})",
                                        hs.peer_name,
                                        if hs.encrypted { " • E2EE" } else { "" }
                                    );
                                    conn_core.install_session(tx, rx, label, conn_shutdown);
                                }
                                Err(e) => {
                                    conn_core.notify_status(&format!("Handshake failed: {e}"), false);
                                }
                            }
                        }
                    });
                }
            }
        }
    });
}

/// Mode 3 ("Create WiFi Server" / Reverse Connect): Phone connects outward to PC Desktop server.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_freecamhd_android_bridge_RustNativeBridge_nativeConnectToDesktopServer(
    mut env: JNIEnv,
    _class: JClass,
    pc_addr: JString,
    passphrase: JString,
    enable_e2ee: jboolean,
) {
    let core = match core_slot().lock().clone() {
        Some(c) => c,
        None => return,
    };
    let addr_str: String = env
        .get_string(&pc_addr)
        .map(String::from)
        .unwrap_or_default();
    let pass: String = env
        .get_string(&passphrase)
        .map(String::from)
        .unwrap_or_default();
    let e2ee = enable_e2ee != 0;

    let parsed: SocketAddr = match addr_str.trim().parse() {
        Ok(a) => a,
        Err(e) => {
            core.notify_status(&format!("Invalid PC address '{addr_str}': {e}"), false);
            return;
        }
    };

    core.stop_active_tasks();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    *core.shutdown_tx.lock() = Some(shutdown_tx);

    let rev_core = core.clone();
    core.rt.spawn(async move {
        rev_core.notify_status(&format!("Connecting to PC {parsed}..."), false);
        match connect_reverse_to_desktop(parsed, &rev_core.device_name, &pass, e2ee).await {
            Ok((tx, rx, hs)) => {
                let label = format!(
                    "Connected to PC: {}{}",
                    hs.peer_name,
                    if hs.encrypted { " (Wi-Fi Server · E2EE)" } else { " (Wi-Fi Server)" }
                );
                rev_core.install_session(tx, rx, label, shutdown_rx);
            }
            Err(e) => {
                rev_core.notify_status(&format!("Failed to connect to PC {parsed}: {e}"), false);
            }
        }
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_freecamhd_android_bridge_RustNativeBridge_nativeConnectPublicRelay(
    mut env: JNIEnv,
    _class: JClass,
    relay_addr: JString,
    room_code: JString,
    passphrase: JString,
) {
    let core = match core_slot().lock().clone() {
        Some(c) => c,
        None => return,
    };
    let relay: String = env
        .get_string(&relay_addr)
        .map(String::from)
        .unwrap_or_default();
    let room: String = env
        .get_string(&room_code)
        .map(String::from)
        .unwrap_or_default();
    let pass: String = env
        .get_string(&passphrase)
        .map(String::from)
        .unwrap_or_default();

    core.stop_active_tasks();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    *core.shutdown_tx.lock() = Some(shutdown_tx);

    let pub_core = core.clone();
    core.rt.spawn(async move {
        pub_core.notify_status(&format!("Joining Room {room} via {relay}..."), false);
        match connect_public_network(&relay, &room, PeerRole::Phone, &pub_core.device_name, &pass)
            .await
        {
            Ok((tx, rx, info)) => {
                let route_label = match info.route {
                    PublicRoute::DirectP2pVerified { .. } => "Public P2P + E2EE",
                    PublicRoute::EncryptedRelay { .. } => "Public Relay E2EE",
                };
                let label = format!("Connected: {} ({route_label})", info.peer_name);
                pub_core.install_session(tx, rx, label, shutdown_rx);
            }
            Err(e) => {
                pub_core.notify_status(&format!("Public Network failed: {e}"), false);
            }
        }
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_freecamhd_android_bridge_RustNativeBridge_nativeStop(
    _env: JNIEnv,
    _class: JClass,
) {
    if let Some(core) = core_slot().lock().clone() {
        core.stop_active_tasks();
        core.notify_status("Connection stopped", false);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_freecamhd_android_bridge_RustNativeBridge_nativePushVideoFrame(
    env: JNIEnv,
    _class: JClass,
    direct_buffer: JByteBuffer,
    size: jint,
    timestamp_us: jlong,
    is_keyframe: jboolean,
    is_codec_config: jboolean,
    codec_id: jint,
) -> jboolean {
    if size <= 0 {
        return 0;
    }
    let core = match core_slot().lock().clone() {
        Some(c) => c,
        None => return 0,
    };
    let sender = match core.active_sender.lock().clone() {
        Some(s) => s,
        None => return 0,
    };

    let ptr = match env.get_direct_buffer_address(&direct_buffer) {
        Ok(p) if !p.is_null() => p,
        _ => return 0,
    };
    let cap = env.get_direct_buffer_capacity(&direct_buffer).unwrap_or(0);
    let len = (size as usize).min(cap);
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };

    let codec = match codec_id {
        1 => WireVideoCodec::H265,
        2 => WireVideoCodec::Mjpeg,
        3 => WireVideoCodec::RawRgba,
        _ => WireVideoCodec::H264,
    };
    let mut flags = codec.to_flags();
    if is_keyframe != 0 {
        flags |= frame_flags::KEYFRAME;
    }
    if is_codec_config != 0 {
        flags |= frame_flags::CODEC_CONFIG;
    }

    let seq = core.seq_counter.fetch_add(1, Ordering::Relaxed);
    let frame = WireFrame::new(
        PacketType::VideoFrame,
        flags,
        seq,
        timestamp_us.max(0) as u64,
        Bytes::copy_from_slice(slice),
    );
    match sender.try_send_media(frame) {
        Ok(true) => 1,
        Ok(false) => 0,
        Err(_) => {
            core.cancel_current_session();
            0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_freecamhd_android_bridge_RustNativeBridge_nativePushHttpJpegFrame(
    env: JNIEnv,
    _class: JClass,
    direct_buffer: JByteBuffer,
    size: jint,
) {
    if size <= 0 {
        return;
    }
    let core = match core_slot().lock().clone() {
        Some(c) => c,
        None => return,
    };
    let ptr = match env.get_direct_buffer_address(&direct_buffer) {
        Ok(p) if !p.is_null() => p,
        _ => return,
    };
    let cap = env.get_direct_buffer_capacity(&direct_buffer).unwrap_or(0);
    let len = (size as usize).min(cap);
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    core.http_hub.push_jpeg(Bytes::copy_from_slice(slice));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_freecamhd_android_bridge_RustNativeBridge_nativePushAudioFrame(
    env: JNIEnv,
    _class: JClass,
    direct_buffer: JByteBuffer,
    size: jint,
    timestamp_us: jlong,
    stereo: jboolean,
) -> jboolean {
    if size <= 0 {
        return 0;
    }
    let core = match core_slot().lock().clone() {
        Some(c) => c,
        None => return 0,
    };
    let sender = match core.active_sender.lock().clone() {
        Some(s) => s,
        None => return 0,
    };
    let ptr = match env.get_direct_buffer_address(&direct_buffer) {
        Ok(p) if !p.is_null() => p,
        _ => return 0,
    };
    let cap = env.get_direct_buffer_capacity(&direct_buffer).unwrap_or(0);
    let len = (size as usize).min(cap);
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };

    let flags = if stereo != 0 {
        frame_flags::AUDIO_PCM_I16_48K_STEREO
    } else {
        frame_flags::AUDIO_PCM_I16_48K_MONO
    };
    let seq = core.seq_counter.fetch_add(1, Ordering::Relaxed);
    let frame = WireFrame::new(
        PacketType::AudioFrame,
        flags,
        seq,
        timestamp_us.max(0) as u64,
        Bytes::copy_from_slice(slice),
    );
    match sender.try_send_media(frame) {
        Ok(true) => 1,
        Ok(false) => 0,
        Err(_) => {
            core.cancel_current_session();
            0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_freecamhd_android_bridge_RustNativeBridge_nativePushTelemetry(
    mut env: JNIEnv,
    _class: JClass,
    telemetry_json: JString,
) {
    let Ok(json_str) = env.get_string(&telemetry_json).map(String::from) else {
        return;
    };
    let core = match core_slot().lock().clone() {
        Some(c) => c,
        None => return,
    };
    if let Some(sender) = core.active_sender.lock().clone() {
        let seq = core.seq_counter.fetch_add(1, Ordering::Relaxed);
        let frame = WireFrame::new(
            PacketType::Telemetry,
            0,
            seq,
            now_micros(),
            Bytes::from(json_str.into_bytes()),
        );
        let _ = sender.try_send_media(frame);
    }
}
