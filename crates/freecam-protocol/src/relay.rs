use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerRole {
    Phone,
    Desktop,
}

/// Control messages between a peer (Desktop or Android) and `freecam-relay`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RelayMessage {
    /// Join or create a pairing room on the relay server.
    Register {
        room_code: String,
        role: PeerRole,
        device_name: String,
        /// Optional local UDP port the peer is listening on for P2P hole-punching.
        local_udp_port: Option<u16>,
    },
    /// Confirmation from relay server.
    Registered {
        room_code: String,
        peer_present: bool,
        observed_ip: String,
    },
    /// Sent to both peers when both Phone and Desktop are present in the room.
    PeerReady {
        room_code: String,
        peer_name: String,
        /// Peer's public UDP `ip:port` learned by the relay's STUN-like UDP endpoint
        /// so both peers can attempt direct P2P hole-punching.
        peer_public_udp: Option<String>,
        /// True when the relay TCP bridge is active and ready for fallback forwarding.
        relay_ready: bool,
    },
    /// Peer notifies relay of its UDP probe token so relay maps its external UDP NAT addr.
    UdpProbeAck {
        observed_udp_addr: String,
    },
    /// Peer disconnected from the room.
    PeerDisconnected {
        reason: String,
    },
    /// Error from relay.
    Error {
        message: String,
    },
}

/// Compact UDP probe sent by a peer to `freecam-relay`'s UDP port so the relay
/// learns the peer's public NAT-mapped `ip:port` for P2P hole punching.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UdpPunchPacket {
    pub magic: String, // "FCHD_PUNCH"
    pub room_code: String,
    pub role: PeerRole,
    pub probe_id: u64,
}

pub const UDP_PUNCH_MAGIC: &str = "FCHD_PUNCH";
