//! FreeCamHD shared protocol definitions.
//!
//! Used across `freecam-desktop`, `freecam-android`, `freecam-transport`,
//! `freecam-relay`, and `freecam-vcam`.

pub mod camera;
pub mod discovery;
pub mod frame;
pub mod pacing;
pub mod relay;
pub mod shm;

pub const PROTOCOL_VERSION: u8 = 1;
pub const DEFAULT_STREAM_PORT: u16 = 7878;
pub const DEFAULT_DISCOVERY_PORT: u16 = 7879;
pub const DEFAULT_RELAY_PORT: u16 = 7890;
pub const DEFAULT_RELAY_UDP_PORT: u16 = 7891;
pub const MAX_PAYLOAD_SIZE: usize = 16 * 1024 * 1024; // 16 MiB
