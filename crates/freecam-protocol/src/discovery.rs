use serde::{Deserialize, Serialize};

/// UDP broadcast beacon emitted periodically by Android over LAN / Wi-Fi Direct
/// so FreeCamHD Desktop discovers nearby phones with zero manual IP typing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryBeacon {
    pub magic: String, // "FREECAMHD_DISCOVER_V1"
    pub device_name: String,
    pub model: String,
    pub stream_port: u16,
    pub transport_hint: String, // "wifi_lan" | "wifi_direct"
    pub wifi_direct_ssid: Option<String>,
    pub lens_count: u8,
    pub app_version: String,
}

pub const DISCOVERY_MAGIC: &str = "FREECAMHD_DISCOVER_V1";
