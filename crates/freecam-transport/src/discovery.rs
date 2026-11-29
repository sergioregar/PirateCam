use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use tokio::net::UdpSocket;

use freecam_protocol::DEFAULT_DISCOVERY_PORT;
use freecam_protocol::discovery::{DISCOVERY_MAGIC, DiscoveryBeacon};

use crate::TransportError;

#[derive(Debug, Clone)]
pub struct DiscoveredPhone {
    pub ip: IpAddr,
    pub port: u16,
    pub device_name: String,
    pub model: String,
    pub transport_hint: String,
    pub wifi_direct_ssid: Option<String>,
    pub lens_count: u8,
    pub last_seen: Instant,
}

/// Desktop-side UDP discovery listener for LAN Wi-Fi and Wi-Fi Direct phones.
#[derive(Clone)]
pub struct DiscoveryRegistry {
    phones: Arc<RwLock<HashMap<IpAddr, DiscoveredPhone>>>,
}

impl DiscoveryRegistry {
    pub fn new() -> Self {
        Self {
            phones: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Returns phones heard from within the last 8 seconds.
    pub fn active_phones(&self) -> Vec<DiscoveredPhone> {
        let now = Instant::now();
        let mut map = self.phones.write();
        map.retain(|_, p| now.duration_since(p.last_seen) < Duration::from_secs(8));
        let mut list: Vec<_> = map.values().cloned().collect();
        list.sort_by(|a, b| a.device_name.cmp(&b.device_name));
        list
    }

    /// Spawns a background UDP listener on `0.0.0.0:DEFAULT_DISCOVERY_PORT`.
    pub fn spawn_listener(&self, port: u16) {
        let phones = self.phones.clone();
        tokio::spawn(async move {
            let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
            let socket = match UdpSocket::bind(bind_addr).await {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!("UDP discovery bind on {bind_addr} failed: {e}");
                    return;
                }
            };
            let _ = socket.set_broadcast(true);
            let mut buf = [0u8; 2048];
            loop {
                match socket.recv_from(&mut buf).await {
                    Ok((len, src)) => {
                        if let Ok(beacon) = serde_json::from_slice::<DiscoveryBeacon>(&buf[..len]) {
                            if beacon.magic == DISCOVERY_MAGIC {
                                let entry = DiscoveredPhone {
                                    ip: src.ip(),
                                    port: beacon.stream_port,
                                    device_name: beacon.device_name,
                                    model: beacon.model,
                                    transport_hint: beacon.transport_hint,
                                    wifi_direct_ssid: beacon.wifi_direct_ssid,
                                    lens_count: beacon.lens_count,
                                    last_seen: Instant::now(),
                                };
                                phones.write().insert(src.ip(), entry);
                            }
                        }
                    }
                    Err(e) => {
                        tracing::debug!("UDP discovery recv error: {e}");
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                }
            }
        });
    }
}

impl Default for DiscoveryRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Phone-side UDP discovery broadcaster for LAN + Wi-Fi Direct (`192.168.49.255`).
pub async fn run_beacon_broadcaster(
    beacon: DiscoveryBeacon,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> Result<(), TransportError> {
    let socket = UdpSocket::bind("0.0.0.0:0").await?;
    socket.set_broadcast(true)?;
    let payload = serde_json::to_vec(&beacon)
        .map_err(|e| TransportError::Frame(freecam_protocol::frame::FrameError::Json(e)))?;

    let targets = [
        SocketAddr::new(IpAddr::V4(Ipv4Addr::BROADCAST), DEFAULT_DISCOVERY_PORT),
        // Android Wi-Fi Direct Group Owner default subnet broadcast
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 49, 255)), DEFAULT_DISCOVERY_PORT),
    ];

    let mut interval = tokio::time::interval(Duration::from_millis(1500));
    loop {
        tokio::select! {
            _ = interval.tick() => {
                for target in &targets {
                    let _ = socket.send_to(&payload, target).await;
                }
            }
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
        }
    }
    Ok(())
}
