use std::net::{IpAddr, SocketAddr, UdpSocket as StdUdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};

use freecam_protocol::camera::SessionHello;
use freecam_protocol::frame::{PacketType, WireFrame};

use crate::TransportError;
use crate::crypto::EphemeralKeypair;
use crate::framing::{FrameReceiver, FrameSender, now_micros, read_raw_frame, spawn_tcp_session, write_raw_frame};

const CONNECT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(6);

fn io_timeout(msg: &'static str) -> TransportError {
    TransportError::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, msg))
}

#[derive(Debug, Clone)]
pub struct HandshakeInfo {
    pub peer_name: String,
    pub peer_role: String,
    pub encrypted: bool,
}

/// Desktop-side direct connection (USB via ADB forward, Wi-Fi LAN, or Wi-Fi Direct).
pub async fn connect_direct(
    addr: SocketAddr,
    client_name: &str,
    passphrase: &str,
    enable_e2ee: bool,
) -> Result<(FrameSender, FrameReceiver, HandshakeInfo), TransportError> {
    let stream = tokio::time::timeout(CONNECT_HANDSHAKE_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| io_timeout("connection timed out"))??;
    let _ = stream.set_nodelay(true);
    perform_client_handshake(stream, client_name, "desktop", passphrase, enable_e2ee).await
}

/// Client-side handshake over an already connected `TcpStream` (used by direct + relay modes).
pub async fn perform_client_handshake(
    mut stream: TcpStream,
    client_name: &str,
    role: &str,
    passphrase: &str,
    enable_e2ee: bool,
) -> Result<(FrameSender, FrameReceiver, HandshakeInfo), TransportError> {
    let kp = EphemeralKeypair::generate();
    let hello = SessionHello {
        client_name: client_name.to_string(),
        role: role.to_string(),
        public_key_hex: kp.public_key_hex(),
        supports_e2ee: enable_e2ee,
    };
    let hello_frame = WireFrame::json(PacketType::Hello, 0, now_micros(), &hello)?;
    tokio::time::timeout(CONNECT_HANDSHAKE_TIMEOUT, write_raw_frame(&mut stream, &hello_frame))
        .await
        .map_err(|_| io_timeout("handshake write timed out"))??;

    let ack_frame = tokio::time::timeout(CONNECT_HANDSHAKE_TIMEOUT, read_raw_frame(&mut stream))
        .await
        .map_err(|_| io_timeout("handshake read timed out"))??;
    if ack_frame.header.packet_type != PacketType::HelloAck {
        return Err(TransportError::Handshake(format!(
            "expected HelloAck, got {:?}",
            ack_frame.header.packet_type
        )));
    }
    let peer_hello: SessionHello = ack_frame.parse_json()?;
    let use_e2ee = enable_e2ee && peer_hello.supports_e2ee;
    let cipher = if use_e2ee {
        Some(Arc::new(kp.derive_session(
            &peer_hello.public_key_hex,
            passphrase,
            true,
        )?))
    } else {
        None
    };

    let info = HandshakeInfo {
        peer_name: peer_hello.client_name,
        peer_role: peer_hello.role,
        encrypted: use_e2ee,
    };
    let (tx, rx) = spawn_tcp_session(stream, cipher);
    Ok((tx, rx, info))
}

/// Phone-side handshake over an accepted `TcpStream` (USB, LAN, Wi-Fi Direct, or Relay).
pub async fn perform_server_handshake(
    mut stream: TcpStream,
    device_name: &str,
    role: &str,
    passphrase: &str,
    enable_e2ee: bool,
) -> Result<(FrameSender, FrameReceiver, HandshakeInfo), TransportError> {
    let _ = stream.set_nodelay(true);
    let hello_frame = tokio::time::timeout(CONNECT_HANDSHAKE_TIMEOUT, read_raw_frame(&mut stream))
        .await
        .map_err(|_| io_timeout("handshake read timed out"))??;
    if hello_frame.header.packet_type != PacketType::Hello {
        return Err(TransportError::Handshake(format!(
            "expected Hello, got {:?}",
            hello_frame.header.packet_type
        )));
    }
    let peer_hello: SessionHello = hello_frame.parse_json()?;
    let kp = EphemeralKeypair::generate();
    let use_e2ee = enable_e2ee && peer_hello.supports_e2ee;

    let ack = SessionHello {
        client_name: device_name.to_string(),
        role: role.to_string(),
        public_key_hex: kp.public_key_hex(),
        supports_e2ee: use_e2ee,
    };
    let ack_frame = WireFrame::json(PacketType::HelloAck, 0, now_micros(), &ack)?;
    tokio::time::timeout(CONNECT_HANDSHAKE_TIMEOUT, write_raw_frame(&mut stream, &ack_frame))
        .await
        .map_err(|_| io_timeout("handshake write timed out"))??;

    let cipher = if use_e2ee {
        Some(Arc::new(kp.derive_session(
            &peer_hello.public_key_hex,
            passphrase,
            false,
        )?))
    } else {
        None
    };

    let info = HandshakeInfo {
        peer_name: peer_hello.client_name,
        peer_role: peer_hello.role,
        encrypted: use_e2ee,
    };
    let (tx, rx) = spawn_tcp_session(stream, cipher);
    Ok((tx, rx, info))
}

/// Detects the primary outbound LAN IPv4 address of this machine without external network traffic.
pub fn local_lan_ipv4() -> Option<String> {
    let sock = StdUdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    let addr = sock.local_addr().ok()?;
    match addr.ip() {
        IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_unspecified() => Some(v4.to_string()),
        _ => None,
    }
}

/// Mode 3 ("Create WiFi Server" / Reverse Connect): Desktop listens for an incoming Phone TCP
/// connection, then runs `perform_client_handshake` so Desktop remains the E2EE initiator.
pub async fn accept_reverse_phone(
    listener: &TcpListener,
    desktop_name: &str,
    passphrase: &str,
    enable_e2ee: bool,
    stop: &AtomicBool,
) -> Result<(FrameSender, FrameReceiver, HandshakeInfo, SocketAddr), TransportError> {
    while !stop.load(Ordering::Relaxed) {
        match tokio::time::timeout(Duration::from_millis(250), listener.accept()).await {
            Ok(Ok((stream, peer_addr))) => {
                let _ = stream.set_nodelay(true);
                let (tx, rx, info) = perform_client_handshake(
                    stream,
                    desktop_name,
                    "desktop",
                    passphrase,
                    enable_e2ee,
                )
                .await?;
                return Ok((tx, rx, info, peer_addr));
            }
            Ok(Err(e)) => return Err(TransportError::Io(e)),
            Err(_) => continue,
        }
    }
    Err(TransportError::Closed)
}

/// Mode 3 ("Create WiFi Server" / Reverse Connect): Phone initiates TCP connection outward to the
/// Desktop listener, then runs `perform_server_handshake` (Phone remains E2EE responder).
pub async fn connect_reverse_to_desktop(
    desktop_addr: SocketAddr,
    device_name: &str,
    passphrase: &str,
    enable_e2ee: bool,
) -> Result<(FrameSender, FrameReceiver, HandshakeInfo), TransportError> {
    let stream = tokio::time::timeout(CONNECT_HANDSHAKE_TIMEOUT, TcpStream::connect(desktop_addr))
        .await
        .map_err(|_| io_timeout("connection timed out"))??;
    let _ = stream.set_nodelay(true);
    perform_server_handshake(stream, device_name, "android", passphrase, enable_e2ee).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reverse_wifi_server_e2ee_roundtrip() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = AtomicBool::new(false);

        let phone_task = tokio::spawn(async move {
            connect_reverse_to_desktop(addr, "Pixel-Test", "y2k-pass", true)
                .await
                .expect("phone must connect to desktop reverse server")
        });

        let (d_tx, mut d_rx, d_info, _peer_addr) =
            accept_reverse_phone(&listener, "Desktop-Test", "y2k-pass", true, &stop)
                .await
                .expect("desktop must accept phone");
        let (p_tx, mut p_rx, p_info) = phone_task.await.unwrap();

        assert!(d_info.encrypted);
        assert!(p_info.encrypted);
        assert_eq!(d_info.peer_name, "Pixel-Test");
        assert_eq!(p_info.peer_name, "Desktop-Test");

        let ping = WireFrame::new(PacketType::Ping, 0, 1, 100, b"ping".as_slice());
        d_tx.send_reliable(ping.clone()).await.unwrap();
        let got_phone = p_rx.recv().await.unwrap().unwrap();
        assert_eq!(got_phone.payload.as_ref(), b"ping");

        let pong = WireFrame::new(PacketType::Pong, 0, 2, 200, b"pong".as_slice());
        p_tx.send_reliable(pong).await.unwrap();
        let got_desktop = d_rx.recv().await.unwrap().unwrap();
        assert_eq!(got_desktop.payload.as_ref(), b"pong");
    }
}
