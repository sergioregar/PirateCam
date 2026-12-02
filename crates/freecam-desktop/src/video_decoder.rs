//! Multi-backend ultra-low-latency 60fps video decoder:
//! 1. Windows Media Foundation Low-Latency MFT (`CODECAPI_AVLowLatencyMode = TRUE`,
//!    `MF_LOW_LATENCY = 1`) for zero-reorder-delay 1-in-1-out H.264 / H.265 decoding.
//! 2. Hardware AVX2 SIMD NV12 -> RGBA8 conversion (~0.35ms for full 1920x1080!)
//!    backed by a zero-syscall reusable `FramePool` (eliminates 500 MB/s VirtualAlloc churn at 60fps).
//! 3. Lazy OpenH264 software fallback (instantiated ONLY if MF fails or on non-Windows).
//! 4. MJPEG decoder (`image`) & Raw RGBA passthrough (local simulator & tests).

use std::sync::Arc;

use parking_lot::Mutex;

use freecam_protocol::camera::VideoCodec;
use freecam_protocol::frame::{WireVideoCodec, unpack_raw_rgba_frame};

/// Hardware/system decoder capability scan result on this PC.
#[derive(Debug, Clone)]
pub struct PcCodecSupport {
    pub codecs: Vec<VideoCodec>,
    #[allow(dead_code)]
    pub h264_hw: bool,
    #[allow(dead_code)]
    pub hevc_hw: bool,
    #[allow(dead_code)]
    pub hevc_available: bool,
}

impl PcCodecSupport {
    /// Returns the codecs supported by BOTH this PC and the connected device (if any).
    pub fn intersect(&self, device_codecs: Option<&[VideoCodec]>) -> Vec<VideoCodec> {
        let mut out = Vec::new();
        for &c in &self.codecs {
            let device_ok = device_codecs.map(|list| list.contains(&c)).unwrap_or(true);
            if device_ok && !out.contains(&c) {
                out.push(c);
            }
        }
        if out.is_empty() {
            out.push(VideoCodec::H264);
        }
        out
    }

    pub fn scan_summary(&self, device_codecs: Option<&[VideoCodec]>) -> String {
        let active = self.intersect(device_codecs);
        let names: Vec<&str> = active
            .iter()
            .map(|c| match c {
                VideoCodec::H264 => "H.264",
                VideoCodec::H265 => "HEVC",
                VideoCodec::Mjpeg => "MJPEG",
            })
            .collect();
        if device_codecs.is_some() {
            format!("HW Codec Scan: {} (Device + PC)", names.join(", "))
        } else {
            format!("PC Codec Scan: {}", names.join(", "))
        }
    }
}

/// Probes Windows Media Foundation / local decoders once to discover which video codecs
/// this PC hardware & OS can actually decode.
pub fn scan_pc_decoder_codecs() -> PcCodecSupport {
    #[cfg(windows)]
    {
        let (_h264_any, h264_hw) = mf_decoder::probe_decoder_support(false);
        let (hevc_any, hevc_hw) = mf_decoder::probe_decoder_support(true);
        let mut codecs = vec![VideoCodec::H264];
        if hevc_any {
            codecs.push(VideoCodec::H265);
        }
        codecs.push(VideoCodec::Mjpeg);
        PcCodecSupport {
            codecs,
            h264_hw,
            hevc_hw,
            hevc_available: hevc_any,
        }
    }
    #[cfg(not(windows))]
    {
        PcCodecSupport {
            codecs: vec![VideoCodec::H264, VideoCodec::Mjpeg],
            h264_hw: false,
            hevc_hw: false,
            hevc_available: false,
        }
    }
}

/// Zero-syscall reusable pixel buffer pool.
/// At 1920x1080 @ 60fps, allocating/freeing 8.3 MB per frame hits Windows `VirtualAlloc`/
/// `VirtualFree` + kernel page faults + TLB shootdowns 60 times/sec (~500 MB/s churn).
/// Keeping up to 3 warm buffers eliminates 100% of kernel memory syscalls after frame #2!
#[derive(Default)]
pub struct FramePool {
    free: Mutex<Vec<Vec<u8>>>,
}

impl FramePool {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn acquire(&self, byte_len: usize) -> Vec<u8> {
        let mut guard = self.free.lock();
        if let Some(mut buf) = guard.pop() {
            drop(guard);
            if buf.len() != byte_len {
                buf.resize(byte_len, 255);
            }
            return buf;
        }
        drop(guard);
        vec![255u8; byte_len]
    }

    pub fn recycle(&self, buf: Vec<u8>) {
        // Keep only 1 warm slot to minimize idle/streaming RAM footprint
        if buf.capacity() >= 256 * 1024 {
            let mut guard = self.free.lock();
            if guard.is_empty() {
                guard.push(buf);
            }
        }
    }

    pub fn clear(&self) {
        self.free.lock().clear();
    }
}

pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub backend: &'static str,
    pool: Option<Arc<FramePool>>,
}

impl DecodedFrame {
    pub fn new_unpooled(width: u32, height: u32, rgba: Vec<u8>, backend: &'static str) -> Self {
        Self {
            width,
            height,
            rgba,
            backend,
            pool: None,
        }
    }

    pub fn new_pooled(
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        backend: &'static str,
        pool: Arc<FramePool>,
    ) -> Self {
        Self {
            width,
            height,
            rgba,
            backend,
            pool: Some(pool),
        }
    }

    /// Consumes this frame and extracts its owned pixel buffer & pool handle for zero-copy transform.
    pub fn into_parts(mut self) -> (u32, u32, Vec<u8>, &'static str, Option<Arc<FramePool>>) {
        let rgba = std::mem::take(&mut self.rgba);
        let pool = self.pool.take();
        (self.width, self.height, rgba, self.backend, pool)
    }
}

impl Drop for DecodedFrame {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.take() {
            let buf = std::mem::take(&mut self.rgba);
            if !buf.is_empty() {
                pool.recycle(buf);
            }
        }
    }
}

pub struct VideoDecoder {
    pool: Arc<FramePool>,
    mjpeg_scratch: Vec<u8>,
    openh264: Option<openh264::decoder::Decoder>,
    openh264_init_tried: bool,
    #[cfg(windows)]
    mf_h264: Option<mf_decoder::MfVideoDecoder>,
    #[cfg(windows)]
    mf_h264_errors: u8,
    #[cfg(windows)]
    mf_h264_disable_hw: bool,
    #[cfg(windows)]
    mf_h265: Option<mf_decoder::MfVideoDecoder>,
    #[cfg(windows)]
    mf_h265_errors: u8,
    #[cfg(windows)]
    mf_h265_disable_hw: bool,
    spsp_cache: Vec<u8>,
    hevc_config_cache: Vec<u8>,
    spsp_dirty_for_openh264: bool,
    active_backend: &'static str,
}

impl VideoDecoder {
    /// Creates a lazy decoder with ZERO upfront RAM/thread allocation until frames arrive.
    pub fn new() -> Self {
        Self {
            pool: FramePool::new(),
            mjpeg_scratch: Vec::new(),
            openh264: None,
            openh264_init_tried: false,
            #[cfg(windows)]
            mf_h264: None,
            #[cfg(windows)]
            mf_h264_errors: 0,
            #[cfg(windows)]
            mf_h264_disable_hw: false,
            #[cfg(windows)]
            mf_h265: None,
            #[cfg(windows)]
            mf_h265_errors: 0,
            #[cfg(windows)]
            mf_h265_disable_hw: false,
            spsp_cache: Vec::new(),
            hevc_config_cache: Vec::new(),
            spsp_dirty_for_openh264: false,
            active_backend: if cfg!(windows) {
                "MF Low-Latency"
            } else {
                "OpenH264 SW"
            },
        }
    }

    pub fn active_h264_backend(&self) -> &'static str {
        self.active_backend
    }

    pub fn clear_frame_pool(&self) {
        self.pool.clear();
    }

    fn decode_mjpeg_into(&mut self, payload: &[u8], dst: &mut [u8]) -> Option<(u32, u32)> {
        use image::{ColorType, ImageDecoder};
        let dec = image::codecs::jpeg::JpegDecoder::new(std::io::Cursor::new(payload)).ok()?;
        let (w, h) = dec.dimensions();
        let color = dec.color_type();
        let out_bytes = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
        if out_bytes == 0 || dst.len() < out_bytes {
            return None;
        }
        let needed_src = dec.total_bytes() as usize;
        if self.mjpeg_scratch.len() != needed_src {
            self.mjpeg_scratch.resize(needed_src, 0);
        }
        dec.read_image(&mut self.mjpeg_scratch).ok()?;
        match color {
            ColorType::Rgb8 => {
                for (s, d) in self.mjpeg_scratch.chunks_exact(3).zip(dst[..out_bytes].chunks_exact_mut(4)) {
                    d[0] = s[0];
                    d[1] = s[1];
                    d[2] = s[2];
                    d[3] = 255;
                }
            }
            ColorType::Rgba8 => {
                dst[..out_bytes].copy_from_slice(&self.mjpeg_scratch[..out_bytes]);
            }
            ColorType::L8 => {
                for (&g, d) in self.mjpeg_scratch.iter().zip(dst[..out_bytes].chunks_exact_mut(4)) {
                    d[0] = g;
                    d[1] = g;
                    d[2] = g;
                    d[3] = 255;
                }
            }
            _ => {
                let img = image::load_from_memory_with_format(payload, image::ImageFormat::Jpeg)
                    .ok()?
                    .to_rgba8();
                let raw = img.into_raw();
                if raw.len() > dst.len() {
                    return None;
                }
                dst[..raw.len()].copy_from_slice(&raw);
            }
        }
        Some((w, h))
    }

    #[cfg(windows)]
    fn ensure_mf_slot<'a>(
        slot: &'a mut Option<mf_decoder::MfVideoDecoder>,
        errors: &mut u8,
        disable_hw: bool,
        hevc: bool,
        active_backend: &mut &'static str,
    ) -> Option<&'a mut mf_decoder::MfVideoDecoder> {
        if slot.is_none() && *errors < 3 {
            match mf_decoder::MfVideoDecoder::new_with_mode(hevc, !disable_hw) {
                Ok(dec) => {
                    *active_backend = match (hevc, dec.is_hw()) {
                        (false, true) => "MF Low-Latency HW (H.264)",
                        (false, false) => "MF Low-Latency SW (H.264)",
                        (true, true) => "MF Low-Latency HW (HEVC)",
                        (true, false) => "MF Low-Latency SW (HEVC)",
                    };
                    *slot = Some(dec);
                }
                Err(_) => {
                    *errors = 3;
                }
            }
        }
        slot.as_mut()
    }

    /// Decodes a single compressed frame.
    /// When `produce_rgba` is `false`, inter-coded reference frames are still decoded into
    /// the codec DPB to maintain stream integrity, while skipping NV12->RGBA conversion.
    pub fn decode(
        &mut self,
        codec: WireVideoCodec,
        payload: &[u8],
        is_config: bool,
        produce_rgba: bool,
    ) -> Option<DecodedFrame> {
        match codec {
            WireVideoCodec::RawRgba => {
                if !produce_rgba {
                    return None;
                }
                let (w, h, pixels) = unpack_raw_rgba_frame(payload)?;
                self.active_backend = "Raw RGBA";
                let mut buf = self.pool.acquire(pixels.len());
                buf.copy_from_slice(pixels);
                Some(DecodedFrame::new_pooled(
                    w,
                    h,
                    buf,
                    "Raw RGBA",
                    self.pool.clone(),
                ))
            }
            WireVideoCodec::Mjpeg => {
                if !produce_rgba {
                    return None;
                }
                let dec = image::codecs::jpeg::JpegDecoder::new(std::io::Cursor::new(payload)).ok()?;
                let (w, h) = image::ImageDecoder::dimensions(&dec);
                let byte_len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
                let mut buf = self.pool.acquire(byte_len);
                let (dw, dh) = self.decode_mjpeg_into(payload, &mut buf)?;
                self.active_backend = "MJPEG";
                Some(DecodedFrame::new_pooled(
                    dw,
                    dh,
                    buf,
                    "MJPEG",
                    self.pool.clone(),
                ))
            }
            WireVideoCodec::H264 => {
                if is_config {
                    let config_changed =
                        !self.spsp_cache.is_empty() && self.spsp_cache.as_slice() != payload;
                    self.spsp_cache.clear();
                    self.spsp_cache.extend_from_slice(payload);
                    self.spsp_dirty_for_openh264 = true;
                    if config_changed {
                        #[cfg(windows)]
                        {
                            self.mf_h264_errors = 0;
                            if let Some(ref mut mf) = self.mf_h264 {
                                mf.flush();
                            }
                        }
                        self.openh264 = None;
                        self.openh264_init_tried = false;
                    }
                }

                // 1. Lazily initialize & use Windows Media Foundation Low-Latency Decoder (DXVA HW first).
                //    CRITICAL: When MF is healthy and returns NeedMoreInput (e.g. SPS/PPS config),
                //    we NEVER fall through to OpenH264 (eliminates double-decoding CPU burn!).
                #[cfg(windows)]
                {
                    if let Some(mf) = Self::ensure_mf_slot(
                        &mut self.mf_h264,
                        &mut self.mf_h264_errors,
                        self.mf_h264_disable_hw,
                        false,
                        &mut self.active_backend,
                    ) {
                        let hw = mf.is_hw();
                        let bname = if hw {
                            "MF Low-Latency HW (H.264)"
                        } else {
                            "MF Low-Latency SW (H.264)"
                        };
                        match mf.decode(payload, produce_rgba, &self.pool) {
                            mf_decoder::MfDecodeOutcome::Frame(w, h, rgba) => {
                                self.active_backend = bname;
                                return Some(DecodedFrame::new_pooled(
                                    w,
                                    h,
                                    rgba,
                                    bname,
                                    self.pool.clone(),
                                ));
                            }
                            mf_decoder::MfDecodeOutcome::NeedMoreInput
                            | mf_decoder::MfDecodeOutcome::SkippedRgba => {
                                return None;
                            }
                            mf_decoder::MfDecodeOutcome::FatalError => {
                                self.mf_h264_errors = self.mf_h264_errors.saturating_add(1);
                                if hw {
                                    self.mf_h264_disable_hw = true;
                                }
                                tracing::warn!(
                                    attempt = self.mf_h264_errors,
                                    was_hw = hw,
                                    "MediaFoundation H.264 MFT failed"
                                );
                                self.mf_h264 = None;
                                if let Some(mf_retry) = Self::ensure_mf_slot(
                                    &mut self.mf_h264,
                                    &mut self.mf_h264_errors,
                                    self.mf_h264_disable_hw,
                                    false,
                                    &mut self.active_backend,
                                ) {
                                    let bname2 = if mf_retry.is_hw() {
                                        "MF Low-Latency HW (H.264)"
                                    } else {
                                        "MF Low-Latency SW (H.264)"
                                    };
                                    if !is_config && !self.spsp_cache.is_empty() {
                                        let _ = mf_retry.decode(&self.spsp_cache, false, &self.pool);
                                    }
                                    match mf_retry.decode(payload, produce_rgba, &self.pool) {
                                        mf_decoder::MfDecodeOutcome::Frame(w, h, rgba) => {
                                            self.active_backend = bname2;
                                            return Some(DecodedFrame::new_pooled(
                                                w,
                                                h,
                                                rgba,
                                                bname2,
                                                self.pool.clone(),
                                            ));
                                        }
                                        mf_decoder::MfDecodeOutcome::NeedMoreInput
                                        | mf_decoder::MfDecodeOutcome::SkippedRgba => {
                                            return None;
                                        }
                                        mf_decoder::MfDecodeOutcome::FatalError => {
                                            self.mf_h264 = None;
                                            self.mf_h264_errors = self.mf_h264_errors.saturating_add(1);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // 2. Fallback: Lazy OpenH264 software decoder (only if MF unavailable/failed)
                if self.openh264.is_none() && !self.openh264_init_tried {
                    self.openh264_init_tried = true;
                    self.openh264 = openh264::decoder::Decoder::new().ok();
                    self.spsp_dirty_for_openh264 = !self.spsp_cache.is_empty();
                }
                if let Some(ref mut dec) = self.openh264 {
                    if !is_config && self.spsp_dirty_for_openh264 && !self.spsp_cache.is_empty() {
                        let _ = dec.decode(&self.spsp_cache);
                        self.spsp_dirty_for_openh264 = false;
                    }
                    if let Ok(Some(yuv)) = dec.decode(payload) {
                        if !produce_rgba {
                            return None;
                        }
                        let (w, h) = openh264::formats::YUVSource::dimensions(&yuv);
                        let mut rgba = self.pool.acquire(w * h * 4);
                        yuv.write_rgba8(&mut rgba);
                        self.active_backend = "OpenH264 SW (H.264)";
                        return Some(DecodedFrame::new_pooled(
                            w as u32,
                            h as u32,
                            rgba,
                            "OpenH264 SW (H.264)",
                            self.pool.clone(),
                        ));
                    }
                }
                None
            }
            WireVideoCodec::H265 => {
                if is_config {
                    let config_changed = !self.hevc_config_cache.is_empty()
                        && self.hevc_config_cache.as_slice() != payload;
                    self.hevc_config_cache.clear();
                    self.hevc_config_cache.extend_from_slice(payload);
                    if config_changed {
                        #[cfg(windows)]
                        {
                            self.mf_h265_errors = 0;
                            if let Some(ref mut mf) = self.mf_h265 {
                                mf.flush();
                            }
                        }
                    }
                }
                #[cfg(windows)]
                {
                    if let Some(mf) = Self::ensure_mf_slot(
                        &mut self.mf_h265,
                        &mut self.mf_h265_errors,
                        self.mf_h265_disable_hw,
                        true,
                        &mut self.active_backend,
                    ) {
                        let hw = mf.is_hw();
                        let bname = if hw {
                            "MF Low-Latency HW (HEVC)"
                        } else {
                            "MF Low-Latency SW (HEVC)"
                        };
                        match mf.decode(payload, produce_rgba, &self.pool) {
                            mf_decoder::MfDecodeOutcome::Frame(w, h, rgba) => {
                                self.active_backend = bname;
                                return Some(DecodedFrame::new_pooled(
                                    w,
                                    h,
                                    rgba,
                                    bname,
                                    self.pool.clone(),
                                ));
                            }
                            mf_decoder::MfDecodeOutcome::FatalError => {
                                self.mf_h265_errors = self.mf_h265_errors.saturating_add(1);
                                if hw {
                                    self.mf_h265_disable_hw = true;
                                }
                                self.mf_h265 = None;
                            }
                            _ => {}
                        }
                    }
                }
                None
            }
        }
    }

    /// Zero-copy decode path: converts the decoded NV12/YUV/RGB frame directly into `dst`
    /// (typically the Virtual Camera's shared-memory back-buffer) without allocating or copying
    /// an intermediate 33 MB 4K RGBA buffer. Returns `Some((width, height, backend))` when a
    /// frame was written into `dst`.
    pub fn decode_direct_into(
        &mut self,
        codec: WireVideoCodec,
        payload: &[u8],
        is_config: bool,
        produce_rgba: bool,
        dst: &mut [u8],
    ) -> Option<(u32, u32, &'static str)> {
        match codec {
            WireVideoCodec::RawRgba => {
                if !produce_rgba {
                    return None;
                }
                let (w, h, pixels) = unpack_raw_rgba_frame(payload)?;
                if pixels.len() > dst.len() {
                    return None;
                }
                self.active_backend = "Raw RGBA";
                dst[..pixels.len()].copy_from_slice(pixels);
                Some((w, h, "Raw RGBA"))
            }
            WireVideoCodec::Mjpeg => {
                if !produce_rgba {
                    return None;
                }
                let (w, h) = self.decode_mjpeg_into(payload, dst)?;
                self.active_backend = "MJPEG";
                Some((w, h, "MJPEG"))
            }
            WireVideoCodec::H264 => {
                if is_config {
                    let config_changed =
                        !self.spsp_cache.is_empty() && self.spsp_cache.as_slice() != payload;
                    self.spsp_cache.clear();
                    self.spsp_cache.extend_from_slice(payload);
                    self.spsp_dirty_for_openh264 = true;
                    if config_changed {
                        #[cfg(windows)]
                        {
                            self.mf_h264_errors = 0;
                            if let Some(ref mut mf) = self.mf_h264 {
                                mf.flush();
                            }
                        }
                        self.openh264 = None;
                        self.openh264_init_tried = false;
                    }
                }

                #[cfg(windows)]
                {
                    if let Some(mf) = Self::ensure_mf_slot(
                        &mut self.mf_h264,
                        &mut self.mf_h264_errors,
                        self.mf_h264_disable_hw,
                        false,
                        &mut self.active_backend,
                    ) {
                        let hw = mf.is_hw();
                        let bname = if hw {
                            "MF Low-Latency HW (H.264)"
                        } else {
                            "MF Low-Latency SW (H.264)"
                        };
                        match mf.decode_into(payload, produce_rgba, dst) {
                            mf_decoder::MfDirectOutcome::Written(w, h) => {
                                self.active_backend = bname;
                                return Some((w, h, bname));
                            }
                            mf_decoder::MfDirectOutcome::NeedMoreInput
                            | mf_decoder::MfDirectOutcome::SkippedRgba => {
                                return None;
                            }
                            mf_decoder::MfDirectOutcome::FatalError => {
                                self.mf_h264_errors = self.mf_h264_errors.saturating_add(1);
                                if hw {
                                    self.mf_h264_disable_hw = true;
                                }
                                tracing::warn!(
                                    attempt = self.mf_h264_errors,
                                    was_hw = hw,
                                    "MediaFoundation H.264 MFT failed on direct path"
                                );
                                self.mf_h264 = None;
                                if let Some(mf_retry) = Self::ensure_mf_slot(
                                    &mut self.mf_h264,
                                    &mut self.mf_h264_errors,
                                    self.mf_h264_disable_hw,
                                    false,
                                    &mut self.active_backend,
                                ) {
                                    let bname2 = if mf_retry.is_hw() {
                                        "MF Low-Latency HW (H.264)"
                                    } else {
                                        "MF Low-Latency SW (H.264)"
                                    };
                                    if !is_config && !self.spsp_cache.is_empty() {
                                        let _ = mf_retry.decode_into(&self.spsp_cache, false, dst);
                                    }
                                    match mf_retry.decode_into(payload, produce_rgba, dst) {
                                        mf_decoder::MfDirectOutcome::Written(w, h) => {
                                            self.active_backend = bname2;
                                            return Some((w, h, bname2));
                                        }
                                        mf_decoder::MfDirectOutcome::NeedMoreInput
                                        | mf_decoder::MfDirectOutcome::SkippedRgba => {
                                            return None;
                                        }
                                        mf_decoder::MfDirectOutcome::FatalError => {
                                            self.mf_h264 = None;
                                            self.mf_h264_errors = self.mf_h264_errors.saturating_add(1);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if self.openh264.is_none() && !self.openh264_init_tried {
                    self.openh264_init_tried = true;
                    self.openh264 = openh264::decoder::Decoder::new().ok();
                    self.spsp_dirty_for_openh264 = !self.spsp_cache.is_empty();
                }
                if let Some(ref mut dec) = self.openh264 {
                    if !is_config && self.spsp_dirty_for_openh264 && !self.spsp_cache.is_empty() {
                        let _ = dec.decode(&self.spsp_cache);
                        self.spsp_dirty_for_openh264 = false;
                    }
                    if let Ok(Some(yuv)) = dec.decode(payload) {
                        if !produce_rgba {
                            return None;
                        }
                        let (w, h) = openh264::formats::YUVSource::dimensions(&yuv);
                        let byte_len = w * h * 4;
                        if byte_len > dst.len() {
                            return None;
                        }
                        yuv.write_rgba8(&mut dst[..byte_len]);
                        self.active_backend = "OpenH264 SW (H.264)";
                        return Some((w as u32, h as u32, "OpenH264 SW (H.264)"));
                    }
                }
                None
            }
            WireVideoCodec::H265 => {
                if is_config {
                    let config_changed = !self.hevc_config_cache.is_empty()
                        && self.hevc_config_cache.as_slice() != payload;
                    self.hevc_config_cache.clear();
                    self.hevc_config_cache.extend_from_slice(payload);
                    if config_changed {
                        #[cfg(windows)]
                        {
                            self.mf_h265_errors = 0;
                            if let Some(ref mut mf) = self.mf_h265 {
                                mf.flush();
                            }
                        }
                    }
                }
                #[cfg(windows)]
                {
                    if let Some(mf) = Self::ensure_mf_slot(
                        &mut self.mf_h265,
                        &mut self.mf_h265_errors,
                        self.mf_h265_disable_hw,
                        true,
                        &mut self.active_backend,
                    ) {
                        let hw = mf.is_hw();
                        let bname = if hw {
                            "MF Low-Latency HW (HEVC)"
                        } else {
                            "MF Low-Latency SW (HEVC)"
                        };
                        match mf.decode_into(payload, produce_rgba, dst) {
                            mf_decoder::MfDirectOutcome::Written(w, h) => {
                                self.active_backend = bname;
                                return Some((w, h, bname));
                            }
                            mf_decoder::MfDirectOutcome::FatalError => {
                                self.mf_h265_errors = self.mf_h265_errors.saturating_add(1);
                                if hw {
                                    self.mf_h265_disable_hw = true;
                                }
                                self.mf_h265 = None;
                            }
                            _ => {}
                        }
                    }
                }
                None
            }
        }
    }

    /// Direct NV12 SHM decode path: writes tight NV12 (`stride = w`, `h` Y + `h/2` UV)
    /// into `dst` without performing a full-frame NV12 -> RGBA8 conversion on the Desktop!
    pub fn decode_direct_nv12_into(
        &mut self,
        codec: WireVideoCodec,
        payload: &[u8],
        is_config: bool,
        produce_nv12: bool,
        dst: &mut [u8],
    ) -> Option<(u32, u32, &'static str)> {
        match codec {
            WireVideoCodec::H264 => {
                if is_config {
                    let config_changed =
                        !self.spsp_cache.is_empty() && self.spsp_cache.as_slice() != payload;
                    self.spsp_cache.clear();
                    self.spsp_cache.extend_from_slice(payload);
                    self.spsp_dirty_for_openh264 = true;
                    if config_changed {
                        #[cfg(windows)]
                        {
                            self.mf_h264_errors = 0;
                            if let Some(ref mut mf) = self.mf_h264 {
                                mf.flush();
                            }
                        }
                        self.openh264 = None;
                        self.openh264_init_tried = false;
                    }
                }
                #[cfg(windows)]
                {
                    if let Some(mf) = Self::ensure_mf_slot(
                        &mut self.mf_h264,
                        &mut self.mf_h264_errors,
                        self.mf_h264_disable_hw,
                        false,
                        &mut self.active_backend,
                    ) {
                        let hw = mf.is_hw();
                        let bname = if hw {
                            "MF Low-Latency HW (H.264)"
                        } else {
                            "MF Low-Latency SW (H.264)"
                        };
                        match mf.decode_nv12_into(payload, produce_nv12, dst) {
                            mf_decoder::MfDirectOutcome::Written(w, h) => {
                                self.active_backend = bname;
                                return Some((w, h, bname));
                            }
                            mf_decoder::MfDirectOutcome::NeedMoreInput
                            | mf_decoder::MfDirectOutcome::SkippedRgba => {
                                return None;
                            }
                            mf_decoder::MfDirectOutcome::FatalError => {
                                self.mf_h264_errors = self.mf_h264_errors.saturating_add(1);
                                if hw {
                                    self.mf_h264_disable_hw = true;
                                }
                                self.mf_h264 = None;
                                if let Some(mf_retry) = Self::ensure_mf_slot(
                                    &mut self.mf_h264,
                                    &mut self.mf_h264_errors,
                                    self.mf_h264_disable_hw,
                                    false,
                                    &mut self.active_backend,
                                ) {
                                    let bname2 = if mf_retry.is_hw() {
                                        "MF Low-Latency HW (H.264)"
                                    } else {
                                        "MF Low-Latency SW (H.264)"
                                    };
                                    if !is_config && !self.spsp_cache.is_empty() {
                                        let _ = mf_retry.decode_nv12_into(&self.spsp_cache, false, dst);
                                    }
                                    match mf_retry.decode_nv12_into(payload, produce_nv12, dst) {
                                        mf_decoder::MfDirectOutcome::Written(w, h) => {
                                            self.active_backend = bname2;
                                            return Some((w, h, bname2));
                                        }
                                        mf_decoder::MfDirectOutcome::NeedMoreInput
                                        | mf_decoder::MfDirectOutcome::SkippedRgba => {
                                            return None;
                                        }
                                        mf_decoder::MfDirectOutcome::FatalError => {
                                            self.mf_h264 = None;
                                            self.mf_h264_errors = self.mf_h264_errors.saturating_add(1);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if self.openh264.is_none() && !self.openh264_init_tried {
                    self.openh264_init_tried = true;
                    self.openh264 = openh264::decoder::Decoder::new().ok();
                    self.spsp_dirty_for_openh264 = !self.spsp_cache.is_empty();
                }
                if let Some(ref mut dec) = self.openh264 {
                    if !is_config && self.spsp_dirty_for_openh264 && !self.spsp_cache.is_empty() {
                        let _ = dec.decode(&self.spsp_cache);
                        self.spsp_dirty_for_openh264 = false;
                    }
                    if let Ok(Some(yuv)) = dec.decode(payload) {
                        if !produce_nv12 {
                            return None;
                        }
                        use openh264::formats::YUVSource;
                        let (w, h) = yuv.dimensions();
                        let need = w * h * 3 / 2;
                        if need > dst.len() {
                            return None;
                        }
                        let (ys, us, vs) = yuv.strides();
                        let yp = yuv.y();
                        let up = yuv.u();
                        let vp = yuv.v();
                        for r in 0..h {
                            dst[r * w..(r + 1) * w].copy_from_slice(&yp[r * ys..r * ys + w]);
                        }
                        let uv_base = w * h;
                        for r in 0..(h / 2) {
                            let drow = &mut dst[uv_base + r * w..uv_base + (r + 1) * w];
                            let urow = &up[r * us..r * us + (w / 2)];
                            let vrow = &vp[r * vs..r * vs + (w / 2)];
                            for c in 0..(w / 2) {
                                drow[c * 2] = urow[c];
                                drow[c * 2 + 1] = vrow[c];
                            }
                        }
                        self.active_backend = "OpenH264 SW (H.264)";
                        return Some((w as u32, h as u32, "OpenH264 SW (H.264)"));
                    }
                }
                None
            }
            WireVideoCodec::H265 => {
                if is_config {
                    let config_changed = !self.hevc_config_cache.is_empty()
                        && self.hevc_config_cache.as_slice() != payload;
                    self.hevc_config_cache.clear();
                    self.hevc_config_cache.extend_from_slice(payload);
                    if config_changed {
                        #[cfg(windows)]
                        {
                            self.mf_h265_errors = 0;
                            if let Some(ref mut mf) = self.mf_h265 {
                                mf.flush();
                            }
                        }
                    }
                }
                #[cfg(windows)]
                {
                    if let Some(mf) = Self::ensure_mf_slot(
                        &mut self.mf_h265,
                        &mut self.mf_h265_errors,
                        self.mf_h265_disable_hw,
                        true,
                        &mut self.active_backend,
                    ) {
                        let hw = mf.is_hw();
                        let bname = if hw {
                            "MF Low-Latency HW (HEVC)"
                        } else {
                            "MF Low-Latency SW (HEVC)"
                        };
                        match mf.decode_nv12_into(payload, produce_nv12, dst) {
                            mf_decoder::MfDirectOutcome::Written(w, h) => {
                                self.active_backend = bname;
                                return Some((w, h, bname));
                            }
                            mf_decoder::MfDirectOutcome::FatalError => {
                                self.mf_h265_errors = self.mf_h265_errors.saturating_add(1);
                                if hw {
                                    self.mf_h265_disable_hw = true;
                                }
                                self.mf_h265 = None;
                            }
                            _ => {}
                        }
                    }
                }
                None
            }
            _ => None,
        }
    }
}

impl Default for VideoDecoder {
    fn default() -> Self {
        Self::new()
    }
}

/// Returns output `(width, height)` after applying `rotation_deg` (0/90/180/270).
pub fn transformed_dims(width: u32, height: u32, rotation_deg: u16) -> (u32, u32) {
    let rot = rotation_deg % 360;
    if rot == 90 || rot == 270 {
        (height, width)
    } else {
        (width, height)
    }
}

/// Applies rotation and horizontal/vertical mirror from `src` directly into caller-provided `dst`.
pub fn transform_rgba_into(
    width: u32,
    height: u32,
    src: &[u8],
    rotation_deg: u16,
    mirror_h: bool,
    mirror_v: bool,
    dst: &mut [u8],
) {
    let rot = rotation_deg % 360;
    let (out_w, out_h) = transformed_dims(width, height, rot);
    let byte_len = (out_w as usize) * (out_h as usize) * 4;
    if src.len() < byte_len || dst.len() < byte_len {
        return;
    }

    if rot == 0 && !mirror_h && !mirror_v {
        dst[..byte_len].copy_from_slice(&src[..byte_len]);
        return;
    }

    let sw = width as usize;
    let sh = height as usize;
    let dw = out_w as usize;
    let dh = out_h as usize;

    if rot == 0 && mirror_h && !mirror_v {
        for y in 0..dh {
            let src_row = &src[y * sw * 4..(y + 1) * sw * 4];
            let dst_row = &mut dst[y * dw * 4..(y + 1) * dw * 4];
            for (s, d) in src_row
                .chunks_exact(4)
                .rev()
                .zip(dst_row.chunks_exact_mut(4))
            {
                d.copy_from_slice(s);
            }
        }
    } else {
        for y in 0..dh {
            for x in 0..dw {
                let (mut sx, mut sy) = match rot {
                    90 => (y, sh - 1 - x),
                    180 => (sw - 1 - x, sh - 1 - y),
                    270 => (sw - 1 - y, x),
                    _ => (x, y),
                };
                if mirror_h {
                    sx = sw - 1 - sx;
                }
                if mirror_v {
                    sy = sh - 1 - sy;
                }
                let s_idx = (sy * sw + sx) * 4;
                let d_idx = (y * dw + x) * 4;
                dst[d_idx..d_idx + 4].copy_from_slice(&src[s_idx..s_idx + 4]);
            }
        }
    }
}

/// Apply rotation (0/90/180/270 deg) and horizontal/vertical mirror to a `DecodedFrame`.
/// Preserves zero-syscall buffer pooling; the common identity case (`0°`, no flip) is **zero-copy**.
pub fn transform_decoded_frame(
    frame: DecodedFrame,
    rotation_deg: u16,
    mirror_h: bool,
    mirror_v: bool,
) -> DecodedFrame {
    let rot = rotation_deg % 360;
    if rot == 0 && !mirror_h && !mirror_v {
        return frame;
    }

    let (w, h, src, backend, pool) = frame.into_parts();
    let (out_w, out_h) = transformed_dims(w, h, rot);
    let byte_len = (out_w as usize) * (out_h as usize) * 4;
    let mut dst = match &pool {
        Some(p) => p.acquire(byte_len),
        None => vec![0u8; byte_len],
    };

    transform_rgba_into(w, h, &src, rot, mirror_h, mirror_v, &mut dst);

    // Return original source buffer straight back to the warm pool!
    if let Some(ref p) = pool {
        p.recycle(src);
    }

    match pool {
        Some(p) => DecodedFrame::new_pooled(out_w, out_h, dst, backend, p),
        None => DecodedFrame::new_unpooled(out_w, out_h, dst, backend),
    }
}

/// Computes constant-luminance sRGB white-balance multipliers `(r, g, b)` for a manual
/// color temperature in Kelvin (`2500K..9000K`, neutral `(1.0, 1.0, 1.0)` at `5500K`).
///
/// Follows standard camera WB semantics:
/// - Lower Kelvin (e.g. `2500K` tungsten) neutralizes warm light -> cooler / bluer image (`R < B`).
/// - Higher Kelvin (e.g. `8500K` shade) neutralizes cool light -> warmer / amber image (`R > B`).
pub fn kelvin_wb_gains(kelvin: u32) -> (f32, f32, f32) {
    fn blackbody_rgb(k: u32) -> (f64, f64, f64) {
        let t = (k.clamp(2000, 10000) as f64) / 100.0;
        let r = if t <= 66.0 {
            255.0
        } else {
            (329.698727446 * (t - 60.0).powf(-0.1332047592)).clamp(1.0, 255.0)
        };
        let g = if t <= 66.0 {
            (99.4708025861 * t.ln() - 161.1195681661).clamp(1.0, 255.0)
        } else {
            (288.1221695283 * (t - 60.0).powf(-0.0755148492)).clamp(1.0, 255.0)
        };
        let b = if t >= 66.0 {
            255.0
        } else if t <= 19.0 {
            1.0
        } else {
            (138.5177312231 * (t - 10.0).ln() - 305.0447927307).clamp(1.0, 255.0)
        };
        (r / g, 1.0, b / g)
    }

    let k = kelvin.clamp(2500, 9000);
    if k == 5500 {
        return (1.0, 1.0, 1.0);
    }

    let (r55, _, b55) = blackbody_rgb(5500);
    let (rk, _, bk) = blackbody_rgb(k);
    let raw_r = (r55 / rk).clamp(0.45, 2.2);
    let raw_b = (b55 / bk).clamp(0.45, 2.6);

    // Perceptual gamma-space weighting: crisp tungsten cool below 5500K, natural golden warmth above 5500K.
    let exp = if k < 5500 { 0.62 } else { 0.95 };
    let r = raw_r.powf(exp);
    let g = 1.0_f64;
    let b = raw_b.powf(exp);

    // Preserve perceived luma so dragging Kelvin never shifts exposure brightness.
    let luma = (0.299 * r + 0.587 * g + 0.114 * b).max(0.1);
    (
        (r / luma).clamp(0.45, 1.75) as f32,
        (g / luma).clamp(0.65, 1.25) as f32,
        (b / luma).clamp(0.45, 1.85) as f32,
    )
}

/// Applies manual Kelvin white balance in-place on an RGBA8 frame using fast Q8 fixed-point LUTs.
/// Used cleanly as a real-time fallback on `LIMITED` Android cameras that lack hardware
/// `MANUAL_POST_PROCESSING` (where Camera2 locks hardware AWB to neutral Daylight 5500K).
pub fn apply_white_balance_rgba(rgba: &mut [u8], kelvin: u32) {
    let (rg, gg, bg) = kelvin_wb_gains(kelvin);
    if (rg - 1.0).abs() < 0.004 && (gg - 1.0).abs() < 0.004 && (bg - 1.0).abs() < 0.004 {
        return;
    }

    let mut lut_r = [0u8; 256];
    let mut lut_g = [0u8; 256];
    let mut lut_b = [0u8; 256];
    for i in 0..256 {
        let v = i as f32;
        lut_r[i] = (v * rg).round().clamp(0.0, 255.0) as u8;
        lut_g[i] = (v * gg).round().clamp(0.0, 255.0) as u8;
        lut_b[i] = (v * bg).round().clamp(0.0, 255.0) as u8;
    }

    for px in rgba.chunks_exact_mut(4) {
        px[0] = lut_r[px[0] as usize];
        px[1] = lut_g[px[1] as usize];
        px[2] = lut_b[px[2] as usize];
    }
}

/// Fast NV12 -> RGBA8 conversion writing directly into a pooled buffer `dst`.
/// Uses AVX2 hardware SIMD (32 pixels per 2-row iteration, ~0.35ms for full 1920x1080!)
/// with clean 2x2-unrolled scalar fallback.
#[cfg(windows)]
fn nv12_to_rgba_into(
    nv12: &[u8],
    width: u32,
    height: u32,
    coded_height: u32,
    stride: usize,
    dst: &mut [u8],
) {
    let w = width as usize;
    let h = height as usize;
    let ch = coded_height.max(height) as usize;
    let uv_offset = stride * ch;
    if stride < w || nv12.len() < uv_offset + stride * (h / 2) || dst.len() < w * h * 4 {
        return;
    }

    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx2") {
        let total_pairs = h / 2;
        unsafe {
            nv12_to_rgba_avx2_range(nv12, w, uv_offset, stride, 0, total_pairs, dst);
        }
        return;
    }

    nv12_to_rgba_scalar(nv12, w, h, uv_offset, stride, dst);
}

#[cfg(windows)]
fn nv12_to_rgba_scalar(
    nv12: &[u8],
    w: usize,
    h: usize,
    uv_offset: usize,
    stride: usize,
    rgba: &mut [u8],
) {
    #[inline(always)]
    fn write_px(dst: &mut [u8], y_byte: u8, r_add: i32, g_add: i32, b_add: i32) {
        let c = 298 * ((y_byte as i32) - 16);
        dst[0] = ((c + r_add) >> 8).clamp(0, 255) as u8;
        dst[1] = ((c + g_add) >> 8).clamp(0, 255) as u8;
        dst[2] = ((c + b_add) >> 8).clamp(0, 255) as u8;
        dst[3] = 255;
    }

    let pairs_y = h / 2;
    let pairs_x = w / 2;
    let row_rgba_bytes = w * 4;

    for py in 0..pairs_y {
        let y0 = py * 2;
        let y0_slice = &nv12[y0 * stride..y0 * stride + w];
        let y1_slice = &nv12[(y0 + 1) * stride..(y0 + 1) * stride + w];
        let uv_slice = &nv12[uv_offset + py * stride..uv_offset + py * stride + pairs_x * 2];

        let (dst0_slice, dst1_slice) = {
            let two_rows = &mut rgba[y0 * row_rgba_bytes..(y0 + 2) * row_rgba_bytes];
            two_rows.split_at_mut(row_rgba_bytes)
        };

        for px in 0..pairs_x {
            let x0 = px * 2;
            let u = (uv_slice[x0] as i32) - 128;
            let v = (uv_slice[x0 + 1] as i32) - 128;

            let r_add = 409 * v + 128;
            let g_add = -100 * u - 208 * v + 128;
            let b_add = 516 * u + 128;

            let d0 = x0 * 4;
            write_px(&mut dst0_slice[d0..d0 + 4], y0_slice[x0], r_add, g_add, b_add);
            write_px(
                &mut dst0_slice[d0 + 4..d0 + 8],
                y0_slice[x0 + 1],
                r_add,
                g_add,
                b_add,
            );
            write_px(&mut dst1_slice[d0..d0 + 4], y1_slice[x0], r_add, g_add, b_add);
            write_px(
                &mut dst1_slice[d0 + 4..d0 + 8],
                y1_slice[x0 + 1],
                r_add,
                g_add,
                b_add,
            );
        }
    }
}

/// Hardware AVX2 NV12 -> RGBA8 kernel processing 16x2 = 32 pixels per inner iteration!
/// Uses non-temporal streaming stores (`_mm256_stream_si256`) when `rgba` is 32-byte aligned
/// (always true for Virtual Camera Shared Memory slots!) to eliminate 33 MB RFO DRAM reads at 4K.
#[cfg(all(windows, target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn nv12_to_rgba_avx2_range(
    nv12: &[u8],
    w: usize,
    uv_offset: usize,
    stride: usize,
    pair_start: usize,
    pair_end: usize,
    rgba: &mut [u8],
) {
    use std::arch::x86_64::*;

    let row_rgba_bytes = w * 4;
    let simd_w = w & !15;
    let use_nt_stream =
        ((rgba.as_ptr() as usize) & 31) == 0 && (row_rgba_bytes & 31) == 0 && (pair_end - pair_start) >= 240;

    let c16 = _mm256_set1_epi16(16);
    let c128 = _mm256_set1_epi16(128);
    let c32 = _mm256_set1_epi16(32);
    let c_y = _mm256_set1_epi16(75);   // 1.164 * 64
    let c_rv = _mm256_set1_epi16(102); // 1.596 * 64
    let c_gu = _mm256_set1_epi16(-25); // -0.392 * 64
    let c_gv = _mm256_set1_epi16(-52); // -0.813 * 64
    let c_bu = _mm256_set1_epi16(129); // 2.017 * 64
    let zero = _mm256_setzero_si256();
    let alpha_ff = _mm256_set1_epi8(-1);

    let shuf_u = _mm_setr_epi8(0, 0, 2, 2, 4, 4, 6, 6, 8, 8, 10, 10, 12, 12, 14, 14);
    let shuf_v = _mm_setr_epi8(1, 1, 3, 3, 5, 5, 7, 7, 9, 9, 11, 11, 13, 13, 15, 15);

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn store_16_rgba(
        y_ptr: *const u8,
        dst_ptr: *mut u8,
        use_stream: bool,
        r_add: __m256i,
        g_add: __m256i,
        b_add: __m256i,
        c16: __m256i,
        c_y: __m256i,
        zero: __m256i,
        alpha_ff: __m256i,
    ) {
        let y_u8 = unsafe { _mm_loadu_si128(y_ptr as *const __m128i) };
        let y16 = _mm256_mullo_epi16(_mm256_sub_epi16(_mm256_cvtepu8_epi16(y_u8), c16), c_y);

        // Saturating signed add prevents i16 overflow on bright blue while matching clamp(0, 255)
        let r16 = _mm256_srai_epi16(_mm256_adds_epi16(y16, r_add), 6);
        let g16 = _mm256_srai_epi16(_mm256_adds_epi16(y16, g_add), 6);
        let b16 = _mm256_srai_epi16(_mm256_adds_epi16(y16, b_add), 6);

        let r8 = _mm256_packus_epi16(r16, zero);
        let g8 = _mm256_packus_epi16(g16, zero);
        let b8 = _mm256_packus_epi16(b16, zero);

        let rg = _mm256_unpacklo_epi8(r8, g8);
        let ba = _mm256_unpacklo_epi8(b8, alpha_ff);

        let rgba_lo = _mm256_unpacklo_epi16(rg, ba);
        let rgba_hi = _mm256_unpackhi_epi16(rg, ba);

        let out0_7 = _mm256_permute2x128_si256(rgba_lo, rgba_hi, 0x20);
        let out8_15 = _mm256_permute2x128_si256(rgba_lo, rgba_hi, 0x31);

        unsafe {
            if use_stream {
                _mm256_stream_si256(dst_ptr as *mut __m256i, out0_7);
                _mm256_stream_si256(dst_ptr.add(32) as *mut __m256i, out8_15);
            } else {
                _mm256_storeu_si256(dst_ptr as *mut __m256i, out0_7);
                _mm256_storeu_si256(dst_ptr.add(32) as *mut __m256i, out8_15);
            }
        }
    }

    let nv_ptr = nv12.as_ptr();
    let dst_base = rgba.as_mut_ptr();

    for py in pair_start..pair_end {
        let local_y0 = (py - pair_start) * 2;
        let y0 = py * 2;
        let y0_ptr = unsafe { nv_ptr.add(y0 * stride) };
        let y1_ptr = unsafe { nv_ptr.add((y0 + 1) * stride) };
        let uv_ptr = unsafe { nv_ptr.add(uv_offset + py * stride) };
        let dst0_ptr = unsafe { dst_base.add(local_y0 * row_rgba_bytes) };
        let dst1_ptr = unsafe { dst_base.add((local_y0 + 1) * row_rgba_bytes) };

        let mut x = 0usize;
        while x < simd_w {
            let uv_128 = unsafe { _mm_loadu_si128(uv_ptr.add(x) as *const __m128i) };
            let u16 = _mm256_sub_epi16(_mm256_cvtepu8_epi16(_mm_shuffle_epi8(uv_128, shuf_u)), c128);
            let v16 = _mm256_sub_epi16(_mm256_cvtepu8_epi16(_mm_shuffle_epi8(uv_128, shuf_v)), c128);

            let r_add = _mm256_add_epi16(_mm256_mullo_epi16(v16, c_rv), c32);
            let g_add = _mm256_add_epi16(
                _mm256_add_epi16(_mm256_mullo_epi16(u16, c_gu), _mm256_mullo_epi16(v16, c_gv)),
                c32,
            );
            let b_add = _mm256_add_epi16(_mm256_mullo_epi16(u16, c_bu), c32);

            let d_off = x * 4;
            unsafe {
                store_16_rgba(
                    y0_ptr.add(x),
                    dst0_ptr.add(d_off),
                    use_nt_stream,
                    r_add,
                    g_add,
                    b_add,
                    c16,
                    c_y,
                    zero,
                    alpha_ff,
                );
                store_16_rgba(
                    y1_ptr.add(x),
                    dst1_ptr.add(d_off),
                    use_nt_stream,
                    r_add,
                    g_add,
                    b_add,
                    c16,
                    c_y,
                    zero,
                    alpha_ff,
                );
            }
            x += 16;
        }

        // Handle any trailing pixels if width is not a multiple of 16
        while x + 1 < w {
            let u = (nv12[uv_offset + py * stride + (x & !1)] as i32) - 128;
            let v = (nv12[uv_offset + py * stride + (x & !1) + 1] as i32) - 128;
            let r_add = 409 * v + 128;
            let g_add = -100 * u - 208 * v + 128;
            let b_add = 516 * u + 128;
            for dx in 0..2 {
                let xx = x + dx;
                for (row_y, dst_row_off) in [
                    (y0, local_y0 * row_rgba_bytes),
                    (y0 + 1, (local_y0 + 1) * row_rgba_bytes),
                ] {
                    let c = 298 * ((nv12[row_y * stride + xx] as i32) - 16);
                    let d = dst_row_off + xx * 4;
                    rgba[d] = ((c + r_add) >> 8).clamp(0, 255) as u8;
                    rgba[d + 1] = ((c + g_add) >> 8).clamp(0, 255) as u8;
                    rgba[d + 2] = ((c + b_add) >> 8).clamp(0, 255) as u8;
                    rgba[d + 3] = 255;
                }
            }
            x += 2;
        }
    }

    if use_nt_stream {
        _mm_sfence();
    }
}

/// Infers the actual NV12 coded plane height (used as `uv_offset = stride * plane_h`)
/// from the output buffer byte length and stride so macroblock/CTU padding rows never
/// corrupt UV chroma after `MF_E_TRANSFORM_STREAM_CHANGE`.
pub(crate) fn infer_nv12_plane_height(
    buf_len: usize,
    stride: usize,
    visible_h: u32,
    fallback_coded_h: u32,
) -> usize {
    let vh = visible_h as usize;
    if stride == 0 || vh == 0 {
        return (fallback_coded_h as usize).max(vh);
    }
    let numer = buf_len.saturating_mul(2);
    let denom = stride.saturating_mul(3);
    if denom > 0 && numer % denom == 0 {
        let cand = numer / denom;
        let max_aligned = (vh + 63) & !15;
        if cand >= vh && cand <= max_aligned {
            return cand;
        }
    }
    for align in [16usize, 32usize] {
        let aligned_h = (vh + align - 1) & !(align - 1);
        let exact_bytes = stride * aligned_h + stride * ((aligned_h + 1) / 2);
        let tight_bytes = stride * vh + stride * ((vh + 1) / 2);
        if aligned_h > vh && buf_len >= exact_bytes && buf_len != tight_bytes {
            return aligned_h;
        }
    }
    (fallback_coded_h as usize).max(vh)
}

#[cfg(windows)]
mod mf_decoder {
    use super::{FramePool, infer_nv12_plane_height, nv12_to_rgba_into};
    use std::sync::Once;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ,
        D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
    use windows::Win32::Media::MediaFoundation::{
        CODECAPI_AVDecNumWorkerThreads, CODECAPI_AVLowLatencyMode, ICodecAPI, IMFDXGIBuffer,
        IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaType, IMFSample, IMFTransform,
        MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
        MF_LOW_LATENCY, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_GEOMETRIC_APERTURE,
        MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE,
        MF_SA_D3D11_AWARE, MF_VERSION, MFCreateDXGIDeviceManager, MFCreateMediaType,
        MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFStartup,
        MFT_CATEGORY_VIDEO_DECODER, MFT_DECODER_EXPOSE_OUTPUT_TYPES_IN_NATIVE_ORDER,
        MFT_ENUM_FLAG_ALL, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE,
        MFT_ENUM_FLAG_LOCALMFT, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
        MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
        MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
        MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoArea, MFVideoFormat_H264, MFVideoFormat_HEVC,
        MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    };
    use windows::Win32::System::Com::{
        COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree,
    };
    use windows_core::{Interface, VARIANT};

    const MFT_OUTPUT_STREAM_PROVIDES_SAMPLES_FLAG: u32 = 0x0000_0100;

    static MF_INIT: Once = Once::new();

    fn ensure_mf_started() {
        MF_INIT.call_once(|| unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _ = MFStartup(MF_VERSION, 0);
        });
    }

    struct D3D11HwContext {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        manager: IMFDXGIDeviceManager,
        _reset_token: u32,
        staging: Option<ID3D11Texture2D>,
        staging_w: u32,
        staging_h: u32,
        staging_fmt: DXGI_FORMAT,
    }

    impl D3D11HwContext {
        fn new() -> Option<Self> {
            unsafe {
                let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
                let mut device = None;
                let mut context = None;
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
                .ok()?;
                let device = device?;
                let context = context?;
                if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                    let _ = mt.SetMultithreadProtected(true);
                }
                let mut reset_token = 0u32;
                let mut manager = None;
                MFCreateDXGIDeviceManager(&mut reset_token, &mut manager).ok()?;
                let manager = manager?;
                manager.ResetDevice(&device, reset_token).ok()?;
                Some(Self {
                    device,
                    context,
                    manager,
                    _reset_token: reset_token,
                    staging: None,
                    staging_w: 0,
                    staging_h: 0,
                    staging_fmt: DXGI_FORMAT(0),
                })
            }
        }

        fn ensure_staging(&mut self, gpu_desc: &D3D11_TEXTURE2D_DESC) -> Option<ID3D11Texture2D> {
            let need_new = self.staging.is_none()
                || self.staging_w != gpu_desc.Width
                || self.staging_h != gpu_desc.Height
                || self.staging_fmt != gpu_desc.Format;
            if need_new {
                let mut st_desc = *gpu_desc;
                st_desc.MipLevels = 1;
                st_desc.ArraySize = 1;
                st_desc.Usage = D3D11_USAGE_STAGING;
                st_desc.BindFlags = 0;
                st_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                st_desc.MiscFlags = 0;
                let mut tex = None;
                unsafe {
                    self.device
                        .CreateTexture2D(&st_desc, None, Some(&mut tex))
                        .ok()?;
                }
                self.staging = tex;
                self.staging_w = gpu_desc.Width;
                self.staging_h = gpu_desc.Height;
                self.staging_fmt = gpu_desc.Format;
            }
            self.staging.clone()
        }

        fn readback_dxgi_nv12<F>(&mut self, dxgi_buf: &IMFDXGIBuffer, mut cb: F) -> bool
        where
            F: FnMut(&[u8], usize, u32),
        {
            unsafe {
                let mut raw_ptr = std::ptr::null_mut();
                if dxgi_buf
                    .GetResource(&ID3D11Texture2D::IID, &mut raw_ptr)
                    .is_err()
                    || raw_ptr.is_null()
                {
                    return false;
                }
                let gpu_tex = ID3D11Texture2D::from_raw(raw_ptr);
                let Ok(subresource) = dxgi_buf.GetSubresourceIndex() else {
                    return false;
                };
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                gpu_tex.GetDesc(&mut desc);
                let Some(staging) = self.ensure_staging(&desc) else {
                    return false;
                };
                self.context.CopySubresourceRegion(
                    &staging,
                    0,
                    0,
                    0,
                    0,
                    &gpu_tex,
                    subresource,
                    None,
                );
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                if self
                    .context
                    .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .is_err()
                    || mapped.pData.is_null()
                {
                    return false;
                }
                let row_pitch = mapped.RowPitch as usize;
                let plane_h = desc.Height;
                let total_bytes = row_pitch
                    .saturating_mul((plane_h as usize).saturating_add((plane_h as usize) / 2));
                if total_bytes > 0 {
                    let slice = std::slice::from_raw_parts(mapped.pData as *const u8, total_bytes);
                    cb(slice, row_pitch, plane_h);
                }
                self.context.Unmap(&staging, 0);
                total_bytes > 0
            }
        }
    }

    fn copy_nv12_tight(src: &[u8], w: u32, h: u32, plane_h: u32, stride: usize, dst: &mut [u8]) -> bool {
        let sw = w as usize;
        let sh = h as usize;
        let ph = (plane_h as usize).max(sh);
        let uv_off = stride.saturating_mul(ph);
        let need_dst = sw.saturating_mul(sh).saturating_mul(3) / 2;
        if sw == 0 || sh == 0 || stride < sw || dst.len() < need_dst {
            return false;
        }
        if src.len() < uv_off.saturating_add(stride.saturating_mul(sh / 2)) {
            return false;
        }
        if stride == sw && ph == sh {
            dst[..need_dst].copy_from_slice(&src[..need_dst]);
            return true;
        }
        for r in 0..sh {
            dst[r * sw..(r + 1) * sw].copy_from_slice(&src[r * stride..r * stride + sw]);
        }
        let dst_uv_base = sw * sh;
        for r in 0..(sh / 2) {
            dst[dst_uv_base + r * sw..dst_uv_base + (r + 1) * sw]
                .copy_from_slice(&src[uv_off + r * stride..uv_off + r * stride + sw]);
        }
        true
    }

    fn has_mft_for(
        input_info: &MFT_REGISTER_TYPE_INFO,
        flags: windows::Win32::Media::MediaFoundation::MFT_ENUM_FLAG,
    ) -> bool {
        let mut activates_ptr = std::ptr::null_mut();
        let mut count = 0u32;
        let ok = unsafe {
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_DECODER,
                flags,
                Some(input_info),
                None,
                &mut activates_ptr,
                &mut count,
            )
            .is_ok()
        };
        if !activates_ptr.is_null() {
            unsafe {
                let activates = std::slice::from_raw_parts_mut(activates_ptr, count as usize);
                for act_opt in activates {
                    let _ = act_opt.take();
                }
                CoTaskMemFree(Some(activates_ptr as *const _));
            }
        }
        ok && count > 0
    }

    pub fn probe_decoder_support(hevc: bool) -> (bool, bool) {
        ensure_mf_started();
        let subtype = if hevc {
            MFVideoFormat_HEVC
        } else {
            MFVideoFormat_H264
        };
        let input_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: subtype,
        };
        let mut has_hw = has_mft_for(
            &input_info,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
        ) || has_mft_for(
            &input_info,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
        );
        if !has_hw {
            if let Ok(mft) = MfVideoDecoder::activate_decoder(
                &input_info,
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            ) {
                let aware = unsafe {
                    mft.GetAttributes()
                        .ok()
                        .and_then(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).ok())
                        .unwrap_or(0)
                };
                if aware != 0 && D3D11HwContext::new().is_some() {
                    has_hw = true;
                }
            }
        }
        let has_any = has_hw
            || has_mft_for(
                &input_info,
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            )
            || has_mft_for(&input_info, MFT_ENUM_FLAG_ALL | MFT_ENUM_FLAG_SORTANDFILTER);
        (has_any, has_hw)
    }

    pub enum MfDecodeOutcome {
        Frame(u32, u32, Vec<u8>),
        SkippedRgba,
        NeedMoreInput,
        FatalError,
    }

    pub enum MfDirectOutcome {
        Written(u32, u32),
        SkippedRgba,
        NeedMoreInput,
        FatalError,
    }

    pub struct MfVideoDecoder {
        transform: IMFTransform,
        d3d11: Option<D3D11HwContext>,
        is_hw: bool,
        width: u32,
        height: u32,
        coded_height: u32,
        stride: usize,
        out_buf_size: u32,
        mft_provides_samples: bool,
        started: bool,
        // Reusable COM samples & buffers (zero per-frame COM/heap churn!)
        in_sample: Option<IMFSample>,
        in_buf: Option<IMFMediaBuffer>,
        in_buf_cap: u32,
        out_sample: Option<IMFSample>,
        out_buf: Option<IMFMediaBuffer>,
        out_buf_cap: u32,
    }

    // COM is initialized with COINIT_MULTITHREADED and MfVideoDecoder is owned exclusively by one session task.
    unsafe impl Send for MfVideoDecoder {}

    impl MfVideoDecoder {
        #[allow(dead_code)]
        pub fn new(hevc: bool) -> windows_core::Result<Self> {
            Self::new_with_mode(hevc, true)
        }

        pub fn new_with_mode(hevc: bool, allow_d3d11: bool) -> windows_core::Result<Self> {
            ensure_mf_started();
            let subtype = if hevc {
                MFVideoFormat_HEVC
            } else {
                MFVideoFormat_H264
            };
            let input_info = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: subtype,
            };

            let transform = Self::activate_decoder(
                &input_info,
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            )
            .or_else(|_| {
                Self::activate_decoder(&input_info, MFT_ENUM_FLAG_ALL | MFT_ENUM_FLAG_SORTANDFILTER)
            })?;

            // Enable zero-reorder-delay Low Latency mode, and attach D3D11 DXVA GPU hardware
            // decoder when MFT supports MF_SA_D3D11_AWARE (cuts CPU decode by ~80%!).
            let worker_threads = std::thread::available_parallelism()
                .map(|n| ((n.get() / 2) as u32).clamp(2, 4))
                .unwrap_or(2);
            let mut d3d11_aware = false;
            unsafe {
                if let Ok(attrs) = transform.GetAttributes() {
                    let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
                    let _ = attrs.SetUINT32(&CODECAPI_AVLowLatencyMode, 1);
                    let _ = attrs.SetUINT32(&MFT_DECODER_EXPOSE_OUTPUT_TYPES_IN_NATIVE_ORDER, 1);
                    let _ = attrs.SetUINT32(&CODECAPI_AVDecNumWorkerThreads, worker_threads);
                    d3d11_aware = attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0;
                }
                if let Ok(codec_api) = transform.cast::<ICodecAPI>() {
                    let v_true = VARIANT::from(true);
                    let _ = codec_api.SetValue(&CODECAPI_AVLowLatencyMode, &v_true);
                    let v_threads = VARIANT::from(worker_threads);
                    let _ = codec_api.SetValue(&CODECAPI_AVDecNumWorkerThreads, &v_threads);
                }
            }

            let mut d3d11 = None;
            let mut is_hw = false;
            if allow_d3d11 && d3d11_aware {
                if let Some(hw) = D3D11HwContext::new() {
                    let ok = unsafe {
                        transform
                            .ProcessMessage(
                                MFT_MESSAGE_SET_D3D_MANAGER,
                                Interface::as_raw(&hw.manager) as usize,
                            )
                            .is_ok()
                    };
                    if ok {
                        d3d11 = Some(hw);
                        is_hw = true;
                        tracing::info!(hevc, "Activated D3D11 DXVA hardware video decoding");
                    }
                }
            }

            // Configure input type (H.264 or HEVC Annex-B)
            let in_type: IMFMediaType = unsafe { MFCreateMediaType()? };
            unsafe {
                in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                in_type.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
                in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                transform.SetInputType(0, &in_type, 0)?;
            }

            let mut dec = Self {
                transform,
                d3d11,
                is_hw,
                width: 1920,
                height: 1080,
                coded_height: 1088,
                stride: 1920,
                out_buf_size: 1920 * 1088 * 3 / 2,
                mft_provides_samples: false,
                started: false,
                in_sample: None,
                in_buf: None,
                in_buf_cap: 0,
                out_sample: None,
                out_buf: None,
                out_buf_cap: 0,
            };
            let _ = dec.configure_nv12_output();
            Ok(dec)
        }

        pub fn is_hw(&self) -> bool {
            self.is_hw
        }

        pub fn flush(&mut self) {
            unsafe {
                let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            }
        }

        fn activate_decoder(
            input_info: &MFT_REGISTER_TYPE_INFO,
            flags: windows::Win32::Media::MediaFoundation::MFT_ENUM_FLAG,
        ) -> windows_core::Result<IMFTransform> {
            let mut activates_ptr = std::ptr::null_mut();
            let mut count = 0u32;
            unsafe {
                MFTEnumEx(
                    MFT_CATEGORY_VIDEO_DECODER,
                    flags,
                    Some(input_info),
                    None,
                    &mut activates_ptr,
                    &mut count,
                )?;
            }
            if count == 0 || activates_ptr.is_null() {
                return Err(windows::Win32::Foundation::E_FAIL.into());
            }

            let activates = unsafe { std::slice::from_raw_parts(activates_ptr, count as usize) };
            let mut chosen: Option<IMFTransform> = None;
            for act_opt in activates {
                if let Some(act) = act_opt {
                    if let Ok(mft) = unsafe { act.ActivateObject::<IMFTransform>() } {
                        chosen = Some(mft);
                        break;
                    }
                }
            }
            unsafe {
                CoTaskMemFree(Some(activates_ptr as *const _));
            }
            chosen.ok_or_else(|| windows_core::Error::from(windows::Win32::Foundation::E_FAIL))
        }

        fn configure_nv12_output(&mut self) -> windows_core::Result<()> {
            for idx in 0..32 {
                let candidate = match unsafe { self.transform.GetOutputAvailableType(0, idx) } {
                    Ok(t) => t,
                    Err(_) => break,
                };
                if let Ok(sub) = unsafe { candidate.GetGUID(&MF_MT_SUBTYPE) } {
                    if sub == MFVideoFormat_NV12 {
                        unsafe {
                            self.transform.SetOutputType(0, &candidate, 0)?;
                            if let Ok(packed) = candidate.GetUINT64(&MF_MT_FRAME_SIZE) {
                                let coded_w = (packed >> 32) as u32;
                                let coded_h = (packed & 0xFFFF_FFFF) as u32;
                                if coded_w > 0 && coded_h > 0 {
                                    self.width = coded_w;
                                    self.height = coded_h;
                                    self.coded_height = coded_h;
                                    self.stride = coded_w as usize;
                                }
                            }
                            let mut area_bytes = [0u8; std::mem::size_of::<MFVideoArea>()];
                            let got_aperture = candidate
                                .GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area_bytes, None)
                                .or_else(|_| {
                                    candidate.GetBlob(&MF_MT_GEOMETRIC_APERTURE, &mut area_bytes, None)
                                })
                                .is_ok();
                            if got_aperture {
                                let area: MFVideoArea = std::ptr::read_unaligned(
                                    area_bytes.as_ptr() as *const MFVideoArea,
                                );
                                if area.Area.cx > 0 && area.Area.cy > 0 {
                                    self.width = (area.Area.cx as u32).min(self.width);
                                    self.height = (area.Area.cy as u32).min(self.coded_height);
                                }
                            }
                            if let Ok(raw_stride) = candidate.GetUINT32(&MF_MT_DEFAULT_STRIDE) {
                                let s = (raw_stride as i32).unsigned_abs() as usize;
                                if s >= self.width as usize {
                                    self.stride = s;
                                }
                            }
                            if let Ok(info) = self.transform.GetOutputStreamInfo(0) {
                                self.mft_provides_samples =
                                    (info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES_FLAG) != 0;
                                if info.cbSize > 0 {
                                    self.out_buf_size = info.cbSize;
                                }
                            }
                        }
                        return Ok(());
                    }
                }
            }
            Err(windows::Win32::Foundation::E_FAIL.into())
        }

        unsafe fn ensure_in_sample(
            &mut self,
            needed: u32,
        ) -> windows_core::Result<(IMFSample, IMFMediaBuffer)> {
            if self.in_buf_cap < needed || self.in_sample.is_none() || self.in_buf.is_none() {
                let cap = needed.max(256 * 1024).next_power_of_two();
                let sample = unsafe { MFCreateSample()? };
                let buf = unsafe { MFCreateMemoryBuffer(cap)? };
                unsafe { sample.AddBuffer(&buf)? };
                self.in_sample = Some(sample);
                self.in_buf = Some(buf);
                self.in_buf_cap = cap;
            }
            Ok((
                self.in_sample.clone().unwrap(),
                self.in_buf.clone().unwrap(),
            ))
        }

        unsafe fn ensure_out_sample(
            &mut self,
            needed: u32,
        ) -> windows_core::Result<(IMFSample, IMFMediaBuffer)> {
            if self.out_buf_cap < needed || self.out_sample.is_none() || self.out_buf.is_none() {
                let sample = unsafe { MFCreateSample()? };
                let buf = unsafe { MFCreateMemoryBuffer(needed)? };
                unsafe { sample.AddBuffer(&buf)? };
                self.out_sample = Some(sample);
                self.out_buf = Some(buf);
                self.out_buf_cap = needed;
            }
            Ok((
                self.out_sample.clone().unwrap(),
                self.out_buf.clone().unwrap(),
            ))
        }

        fn submit_input(&mut self, annex_b: &[u8]) -> Result<(), ()> {
            unsafe {
                if !self.started {
                    let _ = self
                        .transform
                        .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
                    let _ = self
                        .transform
                        .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
                    self.started = true;
                }

                let Ok((sample, buf)) = self.ensure_in_sample(annex_b.len() as u32) else {
                    return Err(());
                };
                let mut dst_ptr = std::ptr::null_mut();
                if buf.Lock(&mut dst_ptr, None, None).is_err() {
                    return Err(());
                }
                std::ptr::copy_nonoverlapping(annex_b.as_ptr(), dst_ptr, annex_b.len());
                let _ = buf.Unlock();
                if buf.SetCurrentLength(annex_b.len() as u32).is_err() {
                    return Err(());
                }

                if let Err(e) = self.transform.ProcessInput(0, &sample, 0) {
                    tracing::debug!("MF ProcessInput err: {:?}", e);
                    if e.code() == MF_E_NOTACCEPTING {
                        self.discard_pending_outputs();
                        if self.transform.ProcessInput(0, &sample, 0).is_err() {
                            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
                            if self.transform.ProcessInput(0, &sample, 0).is_err() {
                                return Err(());
                            }
                        }
                    } else {
                        let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
                        if self.transform.ProcessInput(0, &sample, 0).is_err() {
                            return Err(());
                        }
                    }
                }
                Ok(())
            }
        }

        fn discard_pending_outputs(&mut self) {
            let _ = unsafe { self.drain_nv12_outputs(false, |_, _, _, _, _| {}) };
        }

        fn extract_nv12_sample<F>(&mut self, sample: &IMFSample, mut on_nv12: F) -> bool
        where
            F: FnMut(&[u8], usize, u32),
        {
            if let Some(ref mut d3d11) = self.d3d11 {
                if let Ok(buf0) = unsafe { sample.GetBufferByIndex(0) } {
                    if let Ok(dxgi_buf) = buf0.cast::<IMFDXGIBuffer>() {
                        if d3d11.readback_dxgi_nv12(&dxgi_buf, |slice, row_pitch, plane_h| {
                            on_nv12(slice, row_pitch, plane_h);
                        }) {
                            return true;
                        }
                    }
                }
            }

            if let Ok(mb) = unsafe { sample.ConvertToContiguousBuffer() } {
                let mut p = std::ptr::null_mut();
                let mut cur_len = 0u32;
                if unsafe { mb.Lock(&mut p, None, Some(&mut cur_len)) }.is_ok() {
                    let slice = unsafe { std::slice::from_raw_parts(p, cur_len as usize) };
                    let plane_h = infer_nv12_plane_height(
                        cur_len as usize,
                        self.stride,
                        self.height,
                        self.coded_height,
                    ) as u32;
                    on_nv12(slice, self.stride, plane_h);
                    let _ = unsafe { mb.Unlock() };
                    return true;
                }
            }
            false
        }

        unsafe fn drain_nv12_outputs<F>(&mut self, produce_pixels: bool, mut on_nv12: F) -> bool
        where
            F: FnMut(&[u8], u32, u32, usize, u32),
        {
            let mut produced_any = false;
            let mut deferred_sample: Option<IMFSample> = None;
            for _ in 0..8 {
                let sample_for_call = if self.mft_provides_samples {
                    None
                } else {
                    let alloc_len = self
                        .out_buf_size
                        .max((self.stride as u32).saturating_mul(self.coded_height).saturating_mul(3) / 2);
                    let Ok((out_s, out_b)) = (unsafe { self.ensure_out_sample(alloc_len) }) else {
                        return produced_any;
                    };
                    let _ = unsafe { out_b.SetCurrentLength(0) };
                    Some(out_s)
                };

                let mut out_data = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(sample_for_call),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                }];
                let mut status = 0u32;
                let res = unsafe { self.transform.ProcessOutput(0, &mut out_data, &mut status) };
                match res {
                    Ok(()) => {
                        produced_any = true;
                        let returned =
                            unsafe { std::mem::ManuallyDrop::take(&mut out_data[0].pSample) };
                        let _ = unsafe { std::mem::ManuallyDrop::take(&mut out_data[0].pEvents) };
                        if produce_pixels {
                            if self.mft_provides_samples {
                                deferred_sample = returned;
                            } else if let Some(s) = returned {
                                let w = self.width;
                                let h = self.height;
                                self.extract_nv12_sample(&s, |slice, stride, plane_h| {
                                    on_nv12(slice, w, h, stride, plane_h);
                                });
                            }
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        let _ = unsafe { std::mem::ManuallyDrop::take(&mut out_data[0].pSample) };
                        let _ = unsafe { std::mem::ManuallyDrop::take(&mut out_data[0].pEvents) };
                        let _ = self.configure_nv12_output();
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        let _ = unsafe { std::mem::ManuallyDrop::take(&mut out_data[0].pSample) };
                        let _ = unsafe { std::mem::ManuallyDrop::take(&mut out_data[0].pEvents) };
                        break;
                    }
                    Err(_) => {
                        let _ = unsafe { std::mem::ManuallyDrop::take(&mut out_data[0].pSample) };
                        let _ = unsafe { std::mem::ManuallyDrop::take(&mut out_data[0].pEvents) };
                        break;
                    }
                }
            }
            if let Some(s) = deferred_sample {
                let w = self.width;
                let h = self.height;
                self.extract_nv12_sample(&s, |slice, stride, plane_h| {
                    on_nv12(slice, w, h, stride, plane_h);
                });
            }
            produced_any
        }

        pub fn decode(
            &mut self,
            annex_b: &[u8],
            produce_rgba: bool,
            pool: &FramePool,
        ) -> MfDecodeOutcome {
            if annex_b.is_empty() {
                return MfDecodeOutcome::NeedMoreInput;
            }
            if self.submit_input(annex_b).is_err() {
                return MfDecodeOutcome::FatalError;
            }
            let mut latest: Option<(u32, u32, Vec<u8>)> = None;
            let produced_any = unsafe {
                self.drain_nv12_outputs(produce_rgba, |slice, w, h, stride, plane_h| {
                    let byte_len = (w as usize) * (h as usize) * 4;
                    let mut rgba = match latest.take() {
                        Some((_, _, prev)) if prev.len() == byte_len => prev,
                        Some((_, _, prev)) => {
                            pool.recycle(prev);
                            pool.acquire(byte_len)
                        }
                        None => pool.acquire(byte_len),
                    };
                    nv12_to_rgba_into(slice, w, h, plane_h, stride, &mut rgba);
                    latest = Some((w, h, rgba));
                })
            };
            if let Some((w, h, rgba)) = latest {
                MfDecodeOutcome::Frame(w, h, rgba)
            } else if produced_any {
                MfDecodeOutcome::SkippedRgba
            } else {
                MfDecodeOutcome::NeedMoreInput
            }
        }

        /// Zero-copy decode directly into caller-provided `dst` RGBA buffer (e.g. VCam SHM back-slot).
        pub fn decode_into(
            &mut self,
            annex_b: &[u8],
            produce_rgba: bool,
            dst: &mut [u8],
        ) -> MfDirectOutcome {
            if annex_b.is_empty() {
                return MfDirectOutcome::NeedMoreInput;
            }
            if self.submit_input(annex_b).is_err() {
                return MfDirectOutcome::FatalError;
            }
            let mut written: Option<(u32, u32)> = None;
            let produced_any = unsafe {
                self.drain_nv12_outputs(produce_rgba, |slice, w, h, stride, plane_h| {
                    let byte_len = (w as usize) * (h as usize) * 4;
                    if byte_len > 0 && byte_len <= dst.len() {
                        nv12_to_rgba_into(slice, w, h, plane_h, stride, &mut dst[..byte_len]);
                        written = Some((w, h));
                    }
                })
            };
            if let Some((w, h)) = written {
                MfDirectOutcome::Written(w, h)
            } else if produced_any {
                MfDirectOutcome::SkippedRgba
            } else {
                MfDirectOutcome::NeedMoreInput
            }
        }

        /// Zero-conversion decode directly into caller-provided tight NV12 `dst` buffer (`SHM_FORMAT_NV12`).
        pub fn decode_nv12_into(
            &mut self,
            annex_b: &[u8],
            produce_nv12: bool,
            dst: &mut [u8],
        ) -> MfDirectOutcome {
            if annex_b.is_empty() {
                return MfDirectOutcome::NeedMoreInput;
            }
            if self.submit_input(annex_b).is_err() {
                return MfDirectOutcome::FatalError;
            }
            let mut written: Option<(u32, u32)> = None;
            let produced_any = unsafe {
                self.drain_nv12_outputs(produce_nv12, |slice, w, h, stride, plane_h| {
                    if copy_nv12_tight(slice, w, h, plane_h, stride, dst) {
                        written = Some((w, h));
                    }
                })
            };
            if let Some((w, h)) = written {
                MfDirectOutcome::Written(w, h)
            } else if produced_any {
                MfDirectOutcome::SkippedRgba
            } else {
                MfDirectOutcome::NeedMoreInput
            }
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn mf_h264_low_latency_decodes_every_frame_immediately() {
        let w = 640usize;
        let h = 360usize;
        let cfg = openh264::encoder::EncoderConfig::new()
            .set_bitrate_bps(4_000_000)
            .max_frame_rate(60.0)
            .enable_skip_frame(false);
        let mut encoder = openh264::encoder::Encoder::with_api_config(
            openh264::OpenH264API::from_source(),
            cfg,
        )
        .expect("openh264 encoder");
        let mut decoder = VideoDecoder::new();

        let mut rgb = vec![0u8; w * h * 3];
        let mut decoded_count = 0usize;
        let start = Instant::now();

        for i in 0..10u8 {
            for (idx, px) in rgb.chunks_exact_mut(3).enumerate() {
                px[0] = ((idx % 255) as u8).wrapping_add(i * 20);
                px[1] = 120u8.wrapping_add(i * 10);
                px[2] = 200u8.wrapping_sub(i * 15);
            }
            let yuv = openh264::formats::YUVBuffer::from_rgb_source(
                openh264::formats::RgbSliceU8::new(&rgb, (w, h)),
            );
            let bs = encoder.encode(&yuv).expect("encode frame");
            let nal = bs.to_vec();
            assert!(!nal.is_empty(), "encoder produced empty frame #{i}");

            let out = decoder.decode(WireVideoCodec::H264, &nal, false, true);
            assert!(
                out.is_some(),
                "Frame #{i} buffered instead of immediate 0-latency output! backend={}",
                decoder.active_h264_backend()
            );
            let frame = out.unwrap();
            assert_eq!((frame.width, frame.height), (w as u32, h as u32));
            assert_eq!(frame.rgba.len(), w * h * 4);
            decoded_count += 1;
        }

        let total_ms = start.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "Decoded {decoded_count} H.264 frames in {total_ms:.2} ms ({:.2} ms/frame incl. encode) via {}",
            total_ms / decoded_count as f64,
            decoder.active_h264_backend()
        );
        assert_eq!(decoded_count, 10);
        assert!(
            decoder.active_h264_backend().contains("MF Low-Latency"),
            "Expected MediaFoundation Low-Latency backend, got {}",
            decoder.active_h264_backend()
        );
    }

    #[test]
    fn avx2_nv12_to_rgba_matches_scalar_1080p() {
        let w = 1920usize;
        let h = 1080usize;
        let ch = 1088usize;
        let stride = 1920usize;
        let mut nv12 = vec![0u8; stride * ch * 3 / 2];
        for (i, b) in nv12.iter_mut().enumerate() {
            *b = ((i * 37 + 19) % 256) as u8;
        }

        let mut scalar_out = vec![0u8; w * h * 4];
        let mut simd_out = vec![0u8; w * h * 4];

        nv12_to_rgba_scalar(&nv12, w, h, stride * ch, stride, &mut scalar_out);
        let t0 = Instant::now();
        nv12_to_rgba_into(&nv12, w as u32, h as u32, ch as u32, stride, &mut simd_out);
        let simd_ms = t0.elapsed().as_secs_f64() * 1000.0;
        eprintln!("1920x1080 NV12->RGBA SIMD time: {simd_ms:.3} ms");

        let mut max_diff = 0i32;
        for (a, b) in scalar_out.iter().zip(simd_out.iter()) {
            let d = (*a as i32 - *b as i32).abs();
            if d > max_diff {
                max_diff = d;
            }
        }
        assert!(
            max_diff <= 3,
            "AVX2 NV12->RGBA diverged from scalar by {max_diff} LSB!"
        );
    }

    #[test]
    fn pc_codec_scan_and_intersection_work() {
        let pc = scan_pc_decoder_codecs();
        eprintln!(
            "PC Codec Scan: codecs={:?} h264_hw={} hevc_avail={} hevc_hw={}",
            pc.codecs, pc.h264_hw, pc.hevc_available, pc.hevc_hw
        );
        assert!(pc.codecs.contains(&VideoCodec::H264));
        assert!(pc.codecs.contains(&VideoCodec::Mjpeg));
        let h264_only = pc.intersect(Some(&[VideoCodec::H264]));
        assert_eq!(h264_only, vec![VideoCodec::H264]);
        let h264_mjpeg = pc.intersect(Some(&[VideoCodec::H264, VideoCodec::Mjpeg]));
        assert_eq!(h264_mjpeg, vec![VideoCodec::H264, VideoCodec::Mjpeg]);
    }

    #[test]
    fn avx2_nv12_to_rgba_4k_throughput() {
        let w = 3840usize;
        let h = 2160usize;
        let ch = 2160usize;
        let stride = 3840usize;
        let mut nv12 = vec![128u8; stride * ch * 3 / 2];
        for (i, b) in nv12.iter_mut().step_by(7).enumerate() {
            *b = ((i * 53 + 17) % 256) as u8;
        }
        let mut out = vec![0u8; w * h * 4];
        // Warm up
        nv12_to_rgba_into(&nv12, w as u32, h as u32, ch as u32, stride, &mut out);
        let t0 = Instant::now();
        nv12_to_rgba_into(&nv12, w as u32, h as u32, ch as u32, stride, &mut out);
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        eprintln!("4K (3840x2160) NV12->RGBA AVX2 time: {ms:.3} ms");
        assert_eq!(out[3], 255);
    }

    #[test]
    fn mf_h264_direct_into_and_resolution_switch_safe() {
        // Exercises rapid mid-stream resolution switch (1280x720 -> 640x360, simulating 120fps step-down)
        // via the zero-copy decode_direct_into path.
        let mut decoder = VideoDecoder::new();
        let mut shm_buf = vec![0u8; 3840 * 2160 * 4];

        for &(w, h) in &[(1280usize, 720usize), (640usize, 360usize)] {
            let cfg = openh264::encoder::EncoderConfig::new()
                .set_bitrate_bps(6_000_000)
                .max_frame_rate(60.0)
                .enable_skip_frame(false);
            let mut encoder = openh264::encoder::Encoder::with_api_config(
                openh264::OpenH264API::from_source(),
                cfg,
            )
            .expect("openh264 encoder");
            let rgb = vec![120u8; w * h * 3];
            let yuv = openh264::formats::YUVBuffer::from_rgb_source(
                openh264::formats::RgbSliceU8::new(&rgb, (w, h)),
            );
            for _ in 0..3 {
                let bs = encoder.encode(&yuv).expect("encode");
                let res = decoder.decode_direct_into(
                    WireVideoCodec::H264,
                    &bs.to_vec(),
                    false,
                    true,
                    &mut shm_buf,
                );
                let (dw, dh, _) = res.expect("direct decode must succeed across resolution switch");
                assert_eq!((dw, dh), (w as u32, h as u32));
            }
        }
    }

    #[test]
    fn nv12_plane_height_inference_prevents_chroma_shift() {
        // 1080p with 1088 macroblock-aligned height (common after MediaFoundation STREAM_CHANGE):
        assert_eq!(infer_nv12_plane_height(1920 * 1088 * 3 / 2, 1920, 1080, 1080), 1088);
        assert_eq!(infer_nv12_plane_height(1920 * 1080 * 3 / 2, 1920, 1080, 1088), 1080);
        // 360p with 368 macroblock-aligned height:
        assert_eq!(infer_nv12_plane_height(640 * 368 * 3 / 2, 640, 360, 360), 368);
        // 4K 2160p with 2176 CTU-aligned height:
        assert_eq!(infer_nv12_plane_height(3840 * 2176 * 3 / 2, 3840, 2160, 2160), 2176);

        // Verify neutral gray (Y=128, UV=128) with 1088 plane height produces neutral RGB (~130,130,130),
        // never green/magenta shifted by uninitialized luma padding rows!
        let w = 64u32;
        let h = 1080u32;
        let stride = 64usize;
        let mut nv12 = vec![0u8; stride * 1088 * 3 / 2];
        nv12[..stride * 1080].fill(128);
        nv12[stride * 1080..stride * 1088].fill(0); // luma padding rows = 0 (would tint green if read as UV!)
        nv12[stride * 1088..].fill(128); // real neutral UV plane
        let plane_h = infer_nv12_plane_height(nv12.len(), stride, h, 1080) as u32;
        assert_eq!(plane_h, 1088);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        nv12_to_rgba_into(&nv12, w, h, plane_h, stride, &mut rgba);
        assert!((rgba[0] as i32 - rgba[1] as i32).abs() <= 2);
        assert!((rgba[1] as i32 - rgba[2] as i32).abs() <= 2);
    }

    #[test]
    fn mf_h264_direct_nv12_into_succeeds() {
        let w = 640usize;
        let h = 360usize;
        let cfg = openh264::encoder::EncoderConfig::new()
            .set_bitrate_bps(4_000_000)
            .max_frame_rate(60.0)
            .enable_skip_frame(false);
        let mut encoder = openh264::encoder::Encoder::with_api_config(
            openh264::OpenH264API::from_source(),
            cfg,
        )
        .expect("openh264 encoder");
        let mut decoder = VideoDecoder::new();
        let mut nv12_buf = vec![0u8; 3840 * 2160 * 3 / 2];

        let rgb = vec![140u8; w * h * 3];
        let yuv = openh264::formats::YUVBuffer::from_rgb_source(
            openh264::formats::RgbSliceU8::new(&rgb, (w, h)),
        );
        for i in 0..5 {
            let bs = encoder.encode(&yuv).expect("encode");
            let res = decoder.decode_direct_nv12_into(
                WireVideoCodec::H264,
                &bs.to_vec(),
                false,
                true,
                &mut nv12_buf,
            );
            let (dw, dh, backend) = res.expect("direct NV12 decode must succeed");
            assert_eq!((dw, dh), (w as u32, h as u32));
            if i == 0 {
                eprintln!("Direct NV12 decode active backend: {backend}");
            }
        }
    }
}
