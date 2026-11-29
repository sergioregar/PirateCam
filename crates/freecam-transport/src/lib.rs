//! FreeCamHD multi-transport engine:
//! - End-to-end encryption (`X25519 + HKDF-SHA256 + ChaCha20-Poly1305`)
//! - USB transport via automatic ADB port forwarding
//! - LAN & Wi-Fi Direct auto-discovery (UDP beacons) and low-latency TCP
//! - Public Network transport via P2P UDP NAT hole-punching + encrypted relay fallback

pub mod crypto;
pub mod direct;
pub mod discovery;
pub mod framing;
pub mod public_net;
pub mod usb;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol frame error: {0}")]
    Frame(#[from] freecam_protocol::frame::FrameError),
    #[error("encryption/decryption error: {0}")]
    Crypto(String),
    #[error("handshake failed: {0}")]
    Handshake(String),
    #[error("ADB error: {0}")]
    Adb(String),
    #[error("relay error: {0}")]
    Relay(String),
    #[error("connection closed")]
    Closed,
}
