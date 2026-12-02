use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::BytesMut;
use parking_lot::Mutex;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc, watch};

use freecam_protocol::frame::{
    FRAME_HEADER_SIZE, FrameHeader, PacketType, WireFrame, WireVideoCodec,
};

use crate::TransportError;
use crate::crypto::SessionCipher;

const MAX_OUTBOUND_VIDEO_FRAMES: usize = 8;
const MAX_OUTBOUND_OTHER_MEDIA: usize = 8;
const INBOUND_CHANNEL_CAP: usize = 16;
const WRITE_TIMEOUT: Duration = Duration::from_secs(6);

pub fn now_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

pub async fn read_raw_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<WireFrame, TransportError> {
    let mut hdr_buf = [0u8; FRAME_HEADER_SIZE];
    match reader.read_exact(&mut hdr_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(TransportError::Closed);
        }
        Err(e) => return Err(TransportError::Io(e)),
    }
    let header = FrameHeader::decode(&hdr_buf)?;
    let len = header.payload_len as usize;
    let mut payload = BytesMut::with_capacity(len);
    if len > 0 {
        let mut limited = AsyncReadExt::take(reader, len as u64);
        while payload.len() < len {
            let n = limited.read_buf(&mut payload).await?;
            if n == 0 {
                return Err(TransportError::Closed);
            }
        }
    }
    Ok(WireFrame {
        header,
        payload: payload.freeze(),
    })
}

pub async fn write_raw_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    frame: &WireFrame,
) -> Result<(), TransportError> {
    let encoded = frame.encode_to_bytes();
    writer.write_all(&encoded).await?;
    Ok(())
}

struct MediaQueueState {
    frames: VecDeque<WireFrame>,
    closed: bool,
    /// Set when an inter-coded delta frame is dropped under congestion; cleared
    /// on the next keyframe or codec config so the decoder never receives broken GOP tails.
    dropping_until_keyframe: bool,
}

struct MediaQueue {
    state: Mutex<MediaQueueState>,
    notify: Notify,
}

impl MediaQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(MediaQueueState {
                frames: VecDeque::with_capacity(8),
                closed: false,
                dropping_until_keyframe: false,
            }),
            notify: Notify::new(),
        }
    }

    /// Enqueues a video/audio/telemetry frame in STRICT decode order (never reordering
    /// keyframes ahead of older queued P-frames!) while aggressively capping latency.
    fn try_push(&self, frame: WireFrame) -> Result<bool, TransportError> {
        let mut st = self.state.lock();
        if st.closed {
            return Err(TransportError::Closed);
        }

        if frame.header.packet_type == PacketType::VideoFrame {
            let codec = frame.video_codec();
            let inter_coded = matches!(codec, WireVideoCodec::H264 | WireVideoCodec::H265);

            if frame.is_codec_config() {
                // Fresh SPS/PPS: purge any older queued video frames so the new stream starts clean.
                st.dropping_until_keyframe = false;
                st.frames
                    .retain(|f| f.header.packet_type != PacketType::VideoFrame);
                st.frames.push_back(frame);
                drop(st);
                self.notify.notify_one();
                return Ok(true);
            }

            if frame.is_keyframe() {
                // Fresh IDR keyframe: purge stale queued video frames EXCEPT an immediately
                // preceding CODEC_CONFIG so the decoder jumps straight to real-time with 0 lag!
                st.dropping_until_keyframe = false;
                st.frames.retain(|f| {
                    f.header.packet_type != PacketType::VideoFrame || f.is_codec_config()
                });
                st.frames.push_back(frame);
                drop(st);
                self.notify.notify_one();
                return Ok(true);
            }

            if inter_coded {
                if st.dropping_until_keyframe {
                    return Ok(false);
                }
                let queued_video = st
                    .frames
                    .iter()
                    .filter(|f| f.header.packet_type == PacketType::VideoFrame)
                    .count();
                if queued_video >= MAX_OUTBOUND_VIDEO_FRAMES {
                    st.dropping_until_keyframe = true;
                    return Ok(false);
                }
                st.frames.push_back(frame);
                drop(st);
                self.notify.notify_one();
                return Ok(true);
            } else {
                // Intra-only frames (MJPEG / RawRgba): keep only the newest 2 frames.
                let queued_video = st
                    .frames
                    .iter()
                    .filter(|f| f.header.packet_type == PacketType::VideoFrame)
                    .count();
                if queued_video >= 2 {
                    if let Some(pos) = st
                        .frames
                        .iter()
                        .position(|f| f.header.packet_type == PacketType::VideoFrame)
                    {
                        st.frames.remove(pos);
                    }
                }
                st.frames.push_back(frame);
                drop(st);
                self.notify.notify_one();
                return Ok(true);
            }
        }

        // Audio / Telemetry: keep bounded so audio never builds multi-second latency.
        let ptype = frame.header.packet_type;
        let same_count = st
            .frames
            .iter()
            .filter(|f| f.header.packet_type == ptype)
            .count();
        if same_count >= MAX_OUTBOUND_OTHER_MEDIA {
            if let Some(pos) = st.frames.iter().position(|f| f.header.packet_type == ptype) {
                st.frames.remove(pos);
            }
        }
        st.frames.push_back(frame);
        drop(st);
        self.notify.notify_one();
        Ok(true)
    }

    fn pop_front(&self) -> Option<WireFrame> {
        self.state.lock().frames.pop_front()
    }

    fn mark_closed(&self) {
        self.state.lock().closed = true;
        self.notify.notify_waiters();
    }

    fn is_closed(&self) -> bool {
        self.state.lock().closed
    }
}

/// High-performance async frame sender backed by a dedicated writer task.
#[derive(Clone)]
pub struct FrameSender {
    control_tx: mpsc::Sender<WireFrame>,
    media_queue: Arc<MediaQueue>,
}

impl FrameSender {
    pub fn is_closed(&self) -> bool {
        self.media_queue.is_closed() || self.control_tx.is_closed()
    }
    /// Send a control/handshake/command packet reliably (waits if buffer full).
    pub async fn send_reliable(&self, frame: WireFrame) -> Result<(), TransportError> {
        self.control_tx
            .send(frame)
            .await
            .map_err(|_| TransportError::Closed)
    }

    /// Send a video/audio/telemetry media frame with strict-order zero-latency queuing:
    /// - All video frames stay in FIFO decode order (keyframes never overtake older P-frames).
    /// - Stale queued video frames are purged immediately when a fresh keyframe arrives.
    /// - Delta P-frames drop cleanly under congestion instead of building latency.
    pub fn try_send_media(&self, frame: WireFrame) -> Result<bool, TransportError> {
        self.media_queue.try_push(frame)
    }
}

/// Async receiver yielding decrypted `WireFrame`s from the remote peer.
pub struct FrameReceiver {
    rx: mpsc::Receiver<Result<WireFrame, TransportError>>,
}

impl FrameReceiver {
    pub async fn recv(&mut self) -> Option<Result<WireFrame, TransportError>> {
        self.rx.recv().await
    }

    pub fn try_recv(&mut self) -> Result<Result<WireFrame, TransportError>, mpsc::error::TryRecvError> {
        self.rx.try_recv()
    }
}

/// Splits a connected `TcpStream` into prioritized `FrameSender` + `FrameReceiver`
/// with optional transparent ChaCha20-Poly1305 end-to-end encryption.
pub fn spawn_tcp_session(
    stream: TcpStream,
    cipher: Option<Arc<SessionCipher>>,
) -> (FrameSender, FrameReceiver) {
    let _ = stream.set_nodelay(true);
    let (raw_reader, mut writer) = stream.into_split();
    let mut reader = tokio::io::BufReader::with_capacity(256 * 1024, raw_reader);

    let (control_tx, mut control_rx) = mpsc::channel::<WireFrame>(64);
    let media_queue = Arc::new(MediaQueue::new());
    let (in_tx, in_rx) = mpsc::channel::<Result<WireFrame, TransportError>>(INBOUND_CHANNEL_CAP);
    let (dead_tx, mut writer_dead_rx) = watch::channel(false);
    let mut reader_dead_rx = dead_tx.subscribe();
    let dead_tx_reader = dead_tx.clone();
    let reader_media = media_queue.clone();

    let tx_cipher = cipher.clone();
    let writer_media = media_queue.clone();
    tokio::spawn(async move {
        loop {
            if *writer_dead_rx.borrow() {
                break;
            }
            // Prioritize small control packets, then strict-order media queue.
            let next_frame = if let Ok(ctrl) = control_rx.try_recv() {
                ctrl
            } else if let Some(media) = writer_media.pop_front() {
                media
            } else {
                let notified = writer_media.notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if let Some(media) = writer_media.pop_front() {
                    media
                } else {
                    tokio::select! {
                        biased;
                        changed = writer_dead_rx.changed() => {
                            if changed.is_err() || *writer_dead_rx.borrow() {
                                break;
                            }
                            continue;
                        }
                        maybe_ctrl = control_rx.recv() => {
                            match maybe_ctrl {
                                Some(f) => f,
                                None => break,
                            }
                        }
                        _ = &mut notified => {
                            continue;
                        }
                    }
                }
            };

            let wire = match &tx_cipher {
                Some(c) if next_frame.header.packet_type != PacketType::RelayControl => {
                    match c.encrypt_frame(&next_frame) {
                        Ok(enc) => enc,
                        Err(e) => {
                            tracing::error!("encrypt error: {e}");
                            break;
                        }
                    }
                }
                _ => next_frame,
            };

            match tokio::time::timeout(WRITE_TIMEOUT, write_raw_frame(&mut writer, &wire)).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    tracing::debug!("writer task ended: {e}");
                    break;
                }
                Err(_) => {
                    tracing::debug!("writer task timed out after {WRITE_TIMEOUT:?}");
                    break;
                }
            }
        }
        writer_media.mark_closed();
        let _ = dead_tx.send(true);
    });

    let rx_cipher = cipher;
    tokio::spawn(async move {
        loop {
            let read_res = tokio::select! {
                _ = reader_dead_rx.changed() => {
                    if *reader_dead_rx.borrow() {
                        let _ = in_tx.send(Err(TransportError::Io(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "connection writer timed out or closed",
                        )))).await;
                        break;
                    }
                    continue;
                }
                res = read_raw_frame(&mut reader) => res,
            };
            match read_res {
                Ok(raw) => {
                    let decoded = match &rx_cipher {
                        Some(c) if raw.header.packet_type == PacketType::EncryptedEnvelope => {
                            c.decrypt_frame(&raw)
                        }
                        _ => Ok(raw),
                    };
                    if in_tx.send(decoded).await.is_err() {
                        break;
                    }
                }
                Err(TransportError::Closed) => {
                    let _ = in_tx.send(Err(TransportError::Closed)).await;
                    break;
                }
                Err(e) => {
                    let _ = in_tx.send(Err(e)).await;
                    break;
                }
            }
        }
        reader_media.mark_closed();
        let _ = dead_tx_reader.send(true);
    });

    (
        FrameSender {
            control_tx,
            media_queue,
        },
        FrameReceiver { rx: in_rx },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn tcp_session_closes_both_halves_when_peer_drops() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let connect_fut = TcpStream::connect(addr);
        let accept_fut = listener.accept();
        let (client_res, accept_res) = tokio::join!(connect_fut, accept_fut);
        let client_stream = client_res.unwrap();
        let (server_stream, _) = accept_res.unwrap();

        let (c_tx, mut c_rx) = spawn_tcp_session(client_stream, None);
        let (s_tx, s_rx) = spawn_tcp_session(server_stream, None);

        assert!(!c_tx.is_closed());
        drop(s_tx);
        drop(s_rx);

        let closed_ok = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(item) = c_rx.recv().await {
                if item.is_err() {
                    break;
                }
            }
            while !c_tx.is_closed() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(closed_ok.is_ok(), "client session must close promptly on peer drop");
    }
}
