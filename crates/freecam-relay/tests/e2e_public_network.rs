use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use tokio::net::{TcpListener, UdpSocket};

use freecam_protocol::camera::CameraCommand;
use freecam_protocol::frame::{PacketType, WireFrame, frame_flags};
use freecam_protocol::relay::PeerRole;
use freecam_transport::public_net::connect_public_network;

#[tokio::test]
async fn e2e_public_network_relay_and_e2ee_camera_stream() {
    // Bind ephemeral TCP port & adjacent UDP port (port + 1)
    let (tcp_listener, tcp_addr, udp_socket) = loop {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let udp_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), addr.port().saturating_add(1));
        if let Ok(u) = UdpSocket::bind(udp_addr).await {
            break (l, addr, Arc::new(u));
        }
    };

    // Launch real `freecam-relay` server in background
    tokio::spawn(async move {
        let _ = freecam_relay::run_relay_with_listeners(tcp_listener, udp_socket).await;
    });

    let relay_str = tcp_addr.to_string();
    let room = "TEST-9876";
    let passphrase = "ultra-secret-camera-pass";

    let relay_phone = relay_str.clone();
    let phone_task = tokio::spawn(async move {
        connect_public_network(&relay_phone, room, PeerRole::Phone, "Pixel-9-Pro", passphrase)
            .await
            .expect("phone must join public room")
    });

    // Small delay so phone registers first
    tokio::time::sleep(std::time::Duration::from_millis(60)).await;

    let (desktop_tx, mut desktop_rx, desktop_info) =
        connect_public_network(&relay_str, room, PeerRole::Desktop, "Studio-PC", passphrase)
            .await
            .expect("desktop must pair with phone");

    let (phone_tx, mut phone_rx, phone_info) = phone_task.await.unwrap();

    assert!(desktop_info.handshake.encrypted, "public session must be E2EE");
    assert!(phone_info.handshake.encrypted, "public session must be E2EE");
    assert_eq!(desktop_info.peer_name, "Pixel-9-Pro");
    assert_eq!(phone_info.peer_name, "Studio-PC");

    // 1. Desktop sends Camera2 Manual ISO/Shutter command -> Phone receives decrypted command
    let cmd = CameraCommand::SetManualExposure {
        iso: 800,
        exposure_time_ns: 8_333_333,
    };
    let cmd_frame = WireFrame::json(PacketType::Command, 1, 1000, &cmd).unwrap();
    desktop_tx.send_reliable(cmd_frame).await.unwrap();

    let received_on_phone = phone_rx.recv().await.unwrap().unwrap();
    assert_eq!(received_on_phone.header.packet_type, PacketType::Command);
    let parsed_cmd: CameraCommand = received_on_phone.parse_json().unwrap();
    assert_eq!(parsed_cmd, cmd);

    // 2. Phone streams encrypted H.264 keyframe -> Desktop receives decrypted NAL payload
    let fake_h264_idr = vec![0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21, 0xAA, 0xBB];
    let vid_frame = WireFrame::new(
        PacketType::VideoFrame,
        frame_flags::KEYFRAME | frame_flags::CODEC_H264,
        2,
        2000,
        fake_h264_idr.clone(),
    );
    assert!(phone_tx.try_send_media(vid_frame).unwrap());

    let received_on_desktop = desktop_rx.recv().await.unwrap().unwrap();
    assert_eq!(received_on_desktop.header.packet_type, PacketType::VideoFrame);
    assert!(received_on_desktop.is_keyframe());
    assert_eq!(received_on_desktop.payload.as_ref(), fake_h264_idr.as_slice());
}
