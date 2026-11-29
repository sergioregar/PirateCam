use bytes::{Buf, BufMut, Bytes, BytesMut};
use thiserror::Error;

use crate::{MAX_PAYLOAD_SIZE, PROTOCOL_VERSION};

/// 4-byte wire magic: ASCII "FCHD".
pub const FRAME_MAGIC: [u8; 4] = *b"FCHD";

/// Fixed binary header size in bytes.
pub const FRAME_HEADER_SIZE: usize = 24;

#[derive(Debug, Error)]
pub enum FrameError {
    #[error("invalid frame magic bytes")]
    InvalidMagic,
    #[error("unsupported protocol version: {0}")]
    UnsupportedVersion(u8),
    #[error("unknown packet type: {0}")]
    UnknownPacketType(u8),
    #[error("payload exceeds maximum size: {0} bytes")]
    PayloadTooLarge(usize),
    #[error("incomplete frame header or payload")]
    Incomplete,
    #[error("json serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketType {
    /// Initial handshake & ephemeral X25519 public key exchange.
    Hello = 1,
    /// Handshake acknowledgment & session key confirmation.
    HelloAck = 2,
    /// Full Android Camera2 device + physical lenses capabilities JSON.
    Capabilities = 3,
    /// Desktop -> Phone camera control command JSON.
    Command = 4,
    /// Phone -> Desktop command execution result JSON.
    CommandAck = 5,

    /// Encoded video access unit (H.264/HEVC Annex-B, MJPEG, or Raw RGBA).
    VideoFrame = 10,
    /// Encoded/PCM audio frame from phone microphone.
    AudioFrame = 11,
    /// Periodic phone telemetry (FPS, bitrate, battery, temp, sensor readouts).
    Telemetry = 12,

    /// Latency measurement / keepalive request.
    Ping = 20,
    /// Latency measurement / keepalive reply.
    Pong = 21,

    /// Relay control message (room registration, peer join, NAT endpoint info).
    RelayControl = 30,
    /// End-to-end encrypted packet envelope (`nonce[12] || ciphertext+tag`).
    EncryptedEnvelope = 40,
}

impl TryFrom<u8> for PacketType {
    type Error = FrameError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Hello),
            2 => Ok(Self::HelloAck),
            3 => Ok(Self::Capabilities),
            4 => Ok(Self::Command),
            5 => Ok(Self::CommandAck),
            10 => Ok(Self::VideoFrame),
            11 => Ok(Self::AudioFrame),
            12 => Ok(Self::Telemetry),
            20 => Ok(Self::Ping),
            21 => Ok(Self::Pong),
            30 => Ok(Self::RelayControl),
            40 => Ok(Self::EncryptedEnvelope),
            other => Err(FrameError::UnknownPacketType(other)),
        }
    }
}

/// Bitflags carried in `FrameHeader::flags`.
pub mod frame_flags {
    /// Video frame is a Random Access / IDR keyframe.
    pub const KEYFRAME: u16 = 1 << 0;
    /// Video payload is codec config (SPS/PPS/VPS).
    pub const CODEC_CONFIG: u16 = 1 << 1;
    /// Codec field mask (bits 2..=4).
    pub const CODEC_MASK: u16 = 0b111 << 2;
    pub const CODEC_H264: u16 = 0 << 2;
    pub const CODEC_H265: u16 = 1 << 2;
    pub const CODEC_MJPEG: u16 = 2 << 2;
    pub const CODEC_RAW_RGBA: u16 = 3 << 2;
    /// Audio format bits (when PacketType == AudioFrame).
    pub const AUDIO_PCM_I16_48K_MONO: u16 = 0 << 5;
    pub const AUDIO_PCM_I16_48K_STEREO: u16 = 1 << 5;
    pub const AUDIO_OPUS_48K: u16 = 2 << 5;
    pub const AUDIO_MASK: u16 = 0b11 << 5;
    /// Indicates payload is end-to-end encrypted.
    pub const ENCRYPTED: u16 = 1 << 8;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireVideoCodec {
    H264,
    H265,
    Mjpeg,
    RawRgba,
}

impl WireVideoCodec {
    pub fn to_flags(self) -> u16 {
        match self {
            Self::H264 => frame_flags::CODEC_H264,
            Self::H265 => frame_flags::CODEC_H265,
            Self::Mjpeg => frame_flags::CODEC_MJPEG,
            Self::RawRgba => frame_flags::CODEC_RAW_RGBA,
        }
    }

    pub fn from_flags(flags: u16) -> Self {
        match flags & frame_flags::CODEC_MASK {
            frame_flags::CODEC_H265 => Self::H265,
            frame_flags::CODEC_MJPEG => Self::Mjpeg,
            frame_flags::CODEC_RAW_RGBA => Self::RawRgba,
            _ => Self::H264,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub version: u8,
    pub packet_type: PacketType,
    pub flags: u16,
    pub sequence: u32,
    pub timestamp_us: u64,
    pub payload_len: u32,
}

impl FrameHeader {
    pub fn encode(&self, dst: &mut BytesMut) {
        dst.put_slice(&FRAME_MAGIC);
        dst.put_u8(self.version);
        dst.put_u8(self.packet_type as u8);
        dst.put_u16_le(self.flags);
        dst.put_u32_le(self.sequence);
        dst.put_u64_le(self.timestamp_us);
        dst.put_u32_le(self.payload_len);
    }

    pub fn decode(mut src: &[u8]) -> Result<Self, FrameError> {
        if src.len() < FRAME_HEADER_SIZE {
            return Err(FrameError::Incomplete);
        }
        let mut magic = [0u8; 4];
        src.copy_to_slice(&mut magic);
        if magic != FRAME_MAGIC {
            return Err(FrameError::InvalidMagic);
        }
        let version = src.get_u8();
        if version != PROTOCOL_VERSION {
            return Err(FrameError::UnsupportedVersion(version));
        }
        let packet_type = PacketType::try_from(src.get_u8())?;
        let flags = src.get_u16_le();
        let sequence = src.get_u32_le();
        let timestamp_us = src.get_u64_le();
        let payload_len = src.get_u32_le();
        if (payload_len as usize) > MAX_PAYLOAD_SIZE {
            return Err(FrameError::PayloadTooLarge(payload_len as usize));
        }
        Ok(Self {
            version,
            packet_type,
            flags,
            sequence,
            timestamp_us,
            payload_len,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireFrame {
    pub header: FrameHeader,
    pub payload: Bytes,
}

impl WireFrame {
    pub fn new(
        packet_type: PacketType,
        flags: u16,
        sequence: u32,
        timestamp_us: u64,
        payload: impl Into<Bytes>,
    ) -> Self {
        let payload = payload.into();
        Self {
            header: FrameHeader {
                version: PROTOCOL_VERSION,
                packet_type,
                flags,
                sequence,
                timestamp_us,
                payload_len: payload.len() as u32,
            },
            payload,
        }
    }

    pub fn json<T: serde::Serialize>(
        packet_type: PacketType,
        sequence: u32,
        timestamp_us: u64,
        value: &T,
    ) -> Result<Self, FrameError> {
        let bytes = serde_json::to_vec(value)?;
        Ok(Self::new(packet_type, 0, sequence, timestamp_us, bytes))
    }

    pub fn parse_json<T: serde::de::DeserializeOwned>(&self) -> Result<T, FrameError> {
        Ok(serde_json::from_slice(&self.payload)?)
    }

    pub fn encode_to_bytes(&self) -> Bytes {
        let mut buf = BytesMut::with_capacity(FRAME_HEADER_SIZE + self.payload.len());
        self.header.encode(&mut buf);
        buf.put_slice(&self.payload);
        buf.freeze()
    }

    pub fn decode_from_slice(buf: &[u8]) -> Result<Self, FrameError> {
        let header = FrameHeader::decode(buf)?;
        let total = FRAME_HEADER_SIZE + header.payload_len as usize;
        if buf.len() < total {
            return Err(FrameError::Incomplete);
        }
        let payload = Bytes::copy_from_slice(&buf[FRAME_HEADER_SIZE..total]);
        Ok(Self { header, payload })
    }

    pub fn is_keyframe(&self) -> bool {
        (self.header.flags & frame_flags::KEYFRAME) != 0
    }

    pub fn is_codec_config(&self) -> bool {
        (self.header.flags & frame_flags::CODEC_CONFIG) != 0
    }

    pub fn video_codec(&self) -> WireVideoCodec {
        WireVideoCodec::from_flags(self.header.flags)
    }
}

/// Video metadata prepended for RawRgba frames (8 bytes: width u32 LE, height u32 LE).
pub fn pack_raw_rgba_frame(width: u32, height: u32, rgba: &[u8]) -> Bytes {
    let mut buf = BytesMut::with_capacity(8 + rgba.len());
    buf.put_u32_le(width);
    buf.put_u32_le(height);
    buf.put_slice(rgba);
    buf.freeze()
}

pub fn unpack_raw_rgba_frame(payload: &[u8]) -> Option<(u32, u32, &[u8])> {
    if payload.len() < 8 {
        return None;
    }
    let width = u32::from_le_bytes(payload[0..4].try_into().ok()?);
    let height = u32::from_le_bytes(payload[4..8].try_into().ok()?);
    let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if payload.len() < 8 + expected {
        return None;
    }
    Some((width, height, &payload[8..8 + expected]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_wire_frame() {
        let frame = WireFrame::new(
            PacketType::VideoFrame,
            frame_flags::KEYFRAME | frame_flags::CODEC_H264,
            42,
            1_234_567,
            vec![0, 0, 0, 1, 0x65, 0x88],
        );
        let encoded = frame.encode_to_bytes();
        let decoded = WireFrame::decode_from_slice(&encoded).expect("decode must succeed");
        assert_eq!(frame, decoded);
        assert!(decoded.is_keyframe());
        assert_eq!(decoded.video_codec(), WireVideoCodec::H264);
    }
}
