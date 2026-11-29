use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream, UdpSocket};

use freecam_protocol::frame::{PacketType, WireFrame};
use freecam_protocol::relay::{PeerRole, RelayMessage, UDP_PUNCH_MAGIC, UdpPunchPacket};
use freecam_transport::framing::{now_micros, read_raw_frame, write_raw_frame};

struct WaitingPeer {
    role: PeerRole,
    device_name: String,
    stream: TcpStream,
    joined_at: Instant,
}

#[derive(Default)]
struct RelayState {
    waiting_rooms: HashMap<String, WaitingPeer>,
    /// Maps `(room_code, role)` -> observed public UDP `SocketAddr` from STUN-like probes.
    udp_endpoints: HashMap<(String, u8), (SocketAddr, Instant)>,
}

fn role_key(role: PeerRole) -> u8 {
    match role {
        PeerRole::Phone => 1,
        PeerRole::Desktop => 2,
    }
}

/// Runs the FreeCamHD Public Network Signaling + NAT Discovery + Zero-Knowledge Relay Server.
pub async fn run_relay_server(tcp_bind: SocketAddr, udp_bind: SocketAddr) -> anyhow::Result<()> {
    let tcp_listener = TcpListener::bind(tcp_bind).await?;
    let udp_socket = Arc::new(UdpSocket::bind(udp_bind).await?);

    tracing::info!("FreeCamHD Relay TCP listening on {tcp_bind}");
    tracing::info!("FreeCamHD Relay UDP NAT-probe listening on {udp_bind}");

    run_relay_with_listeners(tcp_listener, udp_socket).await
}

/// Starts the relay using already-bound listeners (also convenient for tests with port 0).
pub async fn run_relay_with_listeners(
    tcp_listener: TcpListener,
    udp_socket: Arc<UdpSocket>,
) -> anyhow::Result<()> {
    let state = Arc::new(Mutex::new(RelayState::default()));

    // Spawn UDP NAT endpoint discovery loop
    let udp_state = state.clone();
    let udp_rx = udp_socket.clone();
    tokio::spawn(async move {
        let mut buf = [0u8; 1024];
        loop {
            match udp_rx.recv_from(&mut buf).await {
                Ok((len, src_addr)) => {
                    if let Ok(pkt) = serde_json::from_slice::<UdpPunchPacket>(&buf[..len]) {
                        if pkt.magic == UDP_PUNCH_MAGIC {
                            let room = pkt.room_code.trim().to_uppercase();
                            let key = (room, role_key(pkt.role));
                            udp_state.lock().udp_endpoints.insert(key, (src_addr, Instant::now()));
                            tracing::debug!("Observed UDP NAT endpoint {src_addr} for {:?}", pkt.role);
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("Relay UDP recv error: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    });

    // Periodic cleanup of stale unpaired rooms (> 15 minutes)
    let cleanup_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            let now = Instant::now();
            let mut guard = cleanup_state.lock();
            guard
                .waiting_rooms
                .retain(|_, p| now.duration_since(p.joined_at) < Duration::from_secs(900));
            guard
                .udp_endpoints
                .retain(|_, (_, ts)| now.duration_since(*ts) < Duration::from_secs(900));
        }
    });

    // Accept incoming TCP peer connections
    loop {
        let (stream, peer_addr) = tcp_listener.accept().await?;
        let _ = stream.set_nodelay(true);
        let conn_state = state.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_peer_connection(stream, peer_addr, conn_state).await {
                tracing::debug!("Peer {peer_addr} finished: {e}");
            }
        });
    }
}

async fn handle_peer_connection(
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    state: Arc<Mutex<RelayState>>,
) -> anyhow::Result<()> {
    let first_frame = tokio::time::timeout(Duration::from_secs(15), read_raw_frame(&mut stream))
        .await
        .map_err(|_| anyhow::anyhow!("registration timeout"))??;

    if first_frame.header.packet_type != PacketType::RelayControl {
        let err = RelayMessage::Error {
            message: "expected RelayControl Register packet".into(),
        };
        let f = WireFrame::json(PacketType::RelayControl, 0, now_micros(), &err)?;
        let _ = write_raw_frame(&mut stream, &f).await;
        return Ok(());
    }

    let msg: RelayMessage = first_frame.parse_json()?;
    let (room_code, role, device_name) = match msg {
        RelayMessage::Register {
            room_code,
            role,
            device_name,
            ..
        } => (room_code.trim().to_uppercase(), role, device_name),
        _ => {
            let err = RelayMessage::Error {
                message: "first message must be Register".into(),
            };
            let f = WireFrame::json(PacketType::RelayControl, 0, now_micros(), &err)?;
            let _ = write_raw_frame(&mut stream, &f).await;
            return Ok(());
        }
    };

    if room_code.len() < 4 || room_code.len() > 32 {
        let err = RelayMessage::Error {
            message: "room_code must be 4..32 characters".into(),
        };
        let f = WireFrame::json(PacketType::RelayControl, 0, now_micros(), &err)?;
        let _ = write_raw_frame(&mut stream, &f).await;
        return Ok(());
    }

    // Attempt to pair with an already-waiting opposite peer in the same room
    enum PairDecision {
        Matched(WaitingPeer),
        ParkNew,
    }

    let decision = {
        let mut guard = state.lock();
        if let Some(existing) = guard.waiting_rooms.remove(&room_code) {
            if existing.role != role {
                PairDecision::Matched(existing)
            } else {
                guard.waiting_rooms.insert(
                    room_code.clone(),
                    WaitingPeer {
                        role,
                        device_name: device_name.clone(),
                        stream,
                        joined_at: Instant::now(),
                    },
                );
                return Ok(());
            }
        } else {
            PairDecision::ParkNew
        }
    };

    let matched_peer = match decision {
        PairDecision::Matched(existing) => Some(existing),
        PairDecision::ParkNew => {
            let ack = RelayMessage::Registered {
                room_code: room_code.clone(),
                peer_present: false,
                observed_ip: peer_addr.ip().to_string(),
            };
            let f = WireFrame::json(PacketType::RelayControl, 0, now_micros(), &ack)?;
            write_raw_frame(&mut stream, &f).await?;

            tracing::info!(
                "Room {room_code}: {:?} '{device_name}' ({peer_addr}) waiting for peer",
                role
            );
            state.lock().waiting_rooms.insert(
                room_code,
                WaitingPeer {
                    role,
                    device_name,
                    stream,
                    joined_at: Instant::now(),
                },
            );
            return Ok(());
        }
    };

    if let Some(mut other) = matched_peer {
        // Send Registered ack to the second peer
        let ack = RelayMessage::Registered {
            room_code: room_code.clone(),
            peer_present: true,
            observed_ip: peer_addr.ip().to_string(),
        };
        let f = WireFrame::json(PacketType::RelayControl, 0, now_micros(), &ack)?;
        write_raw_frame(&mut stream, &f).await?;

        // Give UDP probes a tiny window to arrive so both peers receive each other's public UDP addr
        tokio::time::sleep(Duration::from_millis(80)).await;

        let (my_udp, other_udp) = {
            let guard = state.lock();
            let my_u = guard
                .udp_endpoints
                .get(&(room_code.clone(), role_key(role)))
                .map(|(a, _)| a.to_string());
            let other_u = guard
                .udp_endpoints
                .get(&(room_code.clone(), role_key(other.role)))
                .map(|(a, _)| a.to_string());
            (my_u, other_u)
        };

        let ready_for_me = RelayMessage::PeerReady {
            room_code: room_code.clone(),
            peer_name: other.device_name.clone(),
            peer_public_udp: other_udp,
            relay_ready: true,
        };
        let ready_for_other = RelayMessage::PeerReady {
            room_code: room_code.clone(),
            peer_name: device_name.clone(),
            peer_public_udp: my_udp,
            relay_ready: true,
        };

        let f_me = WireFrame::json(PacketType::RelayControl, 0, now_micros(), &ready_for_me)?;
        let f_other = WireFrame::json(PacketType::RelayControl, 0, now_micros(), &ready_for_other)?;

        write_raw_frame(&mut stream, &f_me).await?;
        write_raw_frame(&mut other.stream, &f_other).await?;

        tracing::info!(
            "Room {room_code} paired: '{}' <-> '{}'. Starting zero-knowledge E2EE bridge.",
            device_name,
            other.device_name
        );

        // Zero-knowledge bidirectional byte bridge (all subsequent frames are X25519+ChaCha20 E2EE!)
        match copy_bidirectional(&mut stream, &mut other.stream).await {
            Ok((a_to_b, b_to_a)) => {
                tracing::info!(
                    "Room {room_code} closed cleanly (relayed {} KB / {} KB)",
                    a_to_b / 1024,
                    b_to_a / 1024
                );
            }
            Err(e) => {
                tracing::debug!("Room {room_code} bridge ended: {e}");
            }
        }
    }

    Ok(())
}
