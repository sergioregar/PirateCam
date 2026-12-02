//! Lock-free Double-Buffered Shared Memory IPC between `freecam-desktop` (writer)
//! and `freecam-vcam` DirectShow Virtual Camera COM DLL (reader).
//!
//! Why Double-Buffered (2 full frame slots) instead of single-slot seqlock?
//! - Copying a 1080p/4K frame takes ~0.2–1.0 ms. With a single-slot seqlock, a 60fps
//!   reader frequently wakes mid-memcpy, fails retries, and flickers to standby.
//! - With 2 slots, the writer ALWAYS writes completely into the back slot (`1 - front`),
//!   executes a Release fence, and atomically publishes `front_slot = back`.
//! - The reader ALWAYS reads the completed `front_slot` with ZERO blocking, ZERO
//!   failed reads, ZERO tearing, and ZERO standby flicker!

/// Named Windows File Mapping object (session-local, no admin needed for IPC).
pub const SHARED_MEM_NAME: &str = "Local\\FreeCamHD_SharedFrame_v3";
/// Legacy fallback auto-reset Event name (used only if per-reader event slots are exhausted).
pub const SHARED_EVENT_NAME: &str = "Local\\FreeCamHD_FrameEvent_v3";
/// Per-reader auto-reset Event prefix signaled whenever a new frame is published.
/// Up to `READER_EVENT_SLOTS` concurrent DirectShow readers claim their own slot via mutex
/// so Discord, Chrome/Edge, OBS, and WebRTC wake independently on every frame without stealing events.
pub const READER_EVENT_PREFIX: &str = "Local\\FreeCamHD_ReaderEvent_v3_";
/// Per-reader claim Mutex prefix paired with `READER_EVENT_PREFIX`.
pub const READER_MUTEX_PREFIX: &str = "Local\\FreeCamHD_ReaderMutex_v3_";
pub const READER_EVENT_SLOTS: usize = 8;
pub const SHARED_MEM_MAGIC: u32 = 0x4643_5633; // "FCV3"
pub const SHARED_MEM_VERSION: u32 = 3;

/// Triple-buffered slot count: guarantees readers holding the previous front frame never race
/// with the writer preparing the next back frame even when readers wake asynchronously.
pub const SLOT_COUNT: usize = 3;

/// Supports up to 4K UHD (3840 x 2160 x 4 bytes RGBA = 33,177,600 bytes per slot).
pub const MAX_SHM_WIDTH: u32 = 3840;
pub const MAX_SHM_HEIGHT: u32 = 2160;
pub const MAX_SHM_FRAME_BYTES: usize = (MAX_SHM_WIDTH as usize) * (MAX_SHM_HEIGHT as usize) * 4;

pub const SHARED_HEADER_SIZE: usize = 64;
pub const SLOT_META_SIZE: usize = 64;
pub const SLOT_TOTAL_SIZE: usize = SLOT_META_SIZE + MAX_SHM_FRAME_BYTES;
pub const SHARED_MEM_TOTAL_SIZE: usize = SHARED_HEADER_SIZE + (SLOT_TOTAL_SIZE * SLOT_COUNT);

/// Pixel format stored inside shared memory slots.
pub const SHM_FORMAT_RGBA8: u32 = 1;
/// Tight NV12 (Y plane followed by interleaved UV plane, 1.5 bytes/pixel).
pub const SHM_FORMAT_NV12: u32 = 2;

/// Reader capability bitmask stored in `SharedMemHeader::reader_caps`.
pub const SHM_CAP_NV12: u64 = 1 << 0;

/// Bitflags written by `freecam-desktop` to control DirectShow Virtual Camera orientation.
pub const VCAM_FLAG_MIRROR_H: u32 = 1 << 0;
pub const VCAM_FLAG_FLIP_V: u32 = 1 << 1;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SharedMemHeader {
    pub magic: u32,
    pub version: u32,
    /// Index (`0..SLOT_COUNT`) of the most recently completed, stable readable frame slot.
    pub front_slot: u32,
    /// 1 while Desktop is actively streaming frames, 0 when standby/stopped.
    pub active: u32,
    /// Monotonically increasing frame counter updated atomically on publish.
    pub frame_counter: u64,
    pub vcam_flags: u32,
    /// Bitmask of active `SharedFrameReader` slots (`1 << slot`) for O(1) event signaling.
    pub reader_slot_mask: u32,
    /// Last reader heartbeat timestamp (`UNIX_EPOCH` microseconds).
    pub last_reader_heartbeat_us: u64,
    /// Capability bitmask advertised by connected VCam readers (e.g. `SHM_CAP_NV12`).
    pub reader_caps: u64,
    pub _reserved: [u64; 2],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FrameSlotMeta {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub timestamp_us: u64,
    pub sequence: u64,
    pub _reserved: [u64; 3],
}

const _: () = assert!(core::mem::size_of::<SharedMemHeader>() == SHARED_HEADER_SIZE);
const _: () = assert!(core::mem::size_of::<FrameSlotMeta>() == SLOT_META_SIZE);
