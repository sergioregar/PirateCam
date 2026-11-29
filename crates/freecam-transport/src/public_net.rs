use std::net::SocketAddr;
use std::time::Duration;

use tokio::net::{TcpStream, UdpSocket};
use tokio::time::timeout;

use freecam_protocol::frame::{PacketType, WireFrame};
use freecam_protocol::relay::{PeerRole, RelayMessage, UDP_PUNCH_MAGIC, UdpPunchPacket};

use crate::TransportError;
use crate::direct::{HandshakeInfo, perform_client_handshake, perform_server_handshake};
use crate::framing::{FrameReceiver, FrameSender, now_micros, read_raw_frame, write_raw_frame};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublicRoute {
    /// Direct P2P UDP NAT hole-punch succeeded (lowest possible Internet RTT).
    DirectP2pVerified { peer_udp: SocketAddr, relay_fallback_active: bool },
    /// Routed through `freecam-relay` with full X25519 + ChaCha20-Poly1305 E2EE.
    EncryptedRelay { relay_addr: String },
}

#[derive(Debug, Clone)]
pub struct PublicSessionInfo {
    pub room_code: String,
    pub peer_name: String,
    pub route: PublicRoute,
    pub handshake: HandshakeInfo,
}

/// Connects either Phone or Desktop over Public Network via `freecam-relay`:
/// 1. Registers the `room_code` over TCP with `freecam-relay`.
/// 2. Sends UDP NAT-discovery probe to `relay_udp_addr` (port + 1) so relay learns public UDP NAT addr.
/// 3. Once the remote peer joins, performs a fast P2P UDP hole-punch check.
/// 4. Immediately executes X25519 + ChaCha20-Poly1305 End-to-End Encryption handshake so
///    not even the relay server can decrypt a single video/audio/control packet.
pub async fn connect_public_network(
    relay_host_port: &str,
    room_code: &str,
    role: PeerRole,
    device_name: &str,
    passphrase: &str,
) -> Result<(FrameSender, FrameReceiver, PublicSessionInfo), TransportError> {
    let mut stream = TcpStream::connect(relay_host_port)
        .await
        .map_err(|e| TransportError::Relay(format!("gagal konek ke relay {relay_host_port}: {e}")))?;
    let _ = stream.set_nodelay(true);

    let relay_tcp_peer = stream.peer_addr()?;
    let relay_udp_addr = SocketAddr::new(relay_tcp_peer.ip(), relay_tcp_peer.port().saturating_add(1));

    // Bind local UDP socket for STUN-like external address discovery & P2P hole punch
    let udp_sock = UdpSocket::bind("0.0.0.0:0").await.ok();
    let local_udp_port = udp_sock.as_ref().and_then(|s| s.local_addr().ok()).map(|a| a.port());

    let normalized_room = room_code.trim().to_uppercase();
    let reg = RelayMessage::Register {
        room_code: normalized_room.clone(),
        role,
        device_name: device_name.to_string(),
        local_udp_port,
    };
    let reg_frame = WireFrame::json(PacketType::RelayControl, 0, now_micros(), &reg)?;
    write_raw_frame(&mut stream, &reg_frame).await?;

    // Fire UDP probes to relay's UDP port so relay learns our NAT-mapped external UDP endpoint
    if let Some(ref sock) = udp_sock {
        let probe = UdpPunchPacket {
            magic: UDP_PUNCH_MAGIC.to_string(),
            room_code: normalized_room.clone(),
            role,
            probe_id: now_micros(),
        };
        if let Ok(bytes) = serde_json::to_vec(&probe) {
            for _ in 0..3 {
                let _ = sock.send_to(&bytes, relay_udp_addr).await;
            }
        }
    }

    // Wait for Registered & PeerReady messages from relay
    let (peer_name, peer_public_udp): (String, Option<SocketAddr>) = loop {
        let frame = read_raw_frame(&mut stream).await?;
        if frame.header.packet_type != PacketType::RelayControl {
            return Err(TransportError::Relay(format!(
                "unexpected packet during relay signaling: {:?}",
                frame.header.packet_type
            )));
        }
        let msg: RelayMessage = frame.parse_json()?;
        match msg {
            RelayMessage::Registered { observed_ip, .. } => {
                tracing::info!(
                    "Registered in public room {normalized_room} (public IP: {observed_ip}), waiting for peer..."
                );
            }
            RelayMessage::UdpProbeAck { observed_udp_addr } => {
                tracing::debug!("Relay observed our public UDP addr: {observed_udp_addr}");
            }
            RelayMessage::PeerReady {
                peer_name: p_name,
                peer_public_udp: p_udp,
                ..
            } => {
                break (p_name, p_udp.and_then(|s| s.parse::<SocketAddr>().ok()));
            }
            RelayMessage::Error { message } => {
                return Err(TransportError::Relay(message));
            }
            RelayMessage::PeerDisconnected { reason } => {
                return Err(TransportError::Relay(format!("peer disconnected: {reason}")));
            }
            RelayMessage::Register { .. } => {}
        }
    };

    // Fast P2P UDP hole-punch verification probe (non-blocking if symmetric NAT blocks it)
    let mut route = PublicRoute::EncryptedRelay {
        relay_addr: relay_host_port.to_string(),
    };
    if let (Some(sock), Some(target_udp)) = (udp_sock, peer_public_udp) {
        let punch = UdpPunchPacket {
            magic: UDP_PUNCH_MAGIC.to_string(),
            room_code: normalized_room.clone(),
            role,
            probe_id: 0x5032_5001,
        };
        if let Ok(bytes) = serde_json::to_vec(&punch) {
            for _ in 0..4 {
                let _ = sock.send_to(&bytes, target_udp).await;
            }
            let mut recv_buf = [0u8; 512];
            if let Ok(Ok((n, from))) = timeout(Duration::from_millis(350), sock.recv_from(&mut recv_buf)).await {
                if let Ok(pkt) = serde_json::from_slice::<UdpPunchPacket>(&recv_buf[..n]) {
                    if pkt.magic == UDP_PUNCH_MAGIC && pkt.room_code == normalized_room {
                        tracing::info!("Direct P2P UDP NAT hole-punch succeeded with {from}!");
                        route = PublicRoute::DirectP2pVerified {
                            peer_udp: from,
                            relay_fallback_active: true,
                        };
                    }
                }
            }
        }
    }

    // Now the relay switches this TCP socket into transparent raw byte bridging between
    // Phone and Desktop. Perform full X25519 + ChaCha20-Poly1305 E2EE handshake!
    // Mix room code + user passphrase into key derivation so only matching room+passphrase decrypts.
    let e2ee_secret = format!("{normalized_room}:{passphrase}");
    let (tx, rx, handshake) = match role {
        PeerRole::Desktop => {
            perform_client_handshake(stream, device_name, "desktop", &e2ee_secret, true).await?
        }
        PeerRole::Phone => {
            perform_server_handshake(stream, device_name, "android", &e2ee_secret, true).await?
        }
    };

    Ok((
        tx,
        rx,
        PublicSessionInfo {
            room_code: normalized_room,
            peer_name,
            route,
            handshake,
        },
    ))
}

/// Generate a human-friendly 8-character room code (e.g., `FCHD-4829`).
pub fn generate_room_code() -> String {
    use rand::Rng;
    const CHARSET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = rand::thread_rng();
    let part1: String = (0..4)
        .map(|_| CHARSET[rng.gen_range(0..CHARSET.len())] as char)
        .collect();
    let part2: String = (0..4)
        .map(|_| CHARSET[rng.gen_range(0..CHARSET.len())] as char)
        .collect();
    format!("{part1}-{part2}")
}
