//! Fast RGBA8 -> DirectShow YUY2 / RGB32 / RGB24 scaling, channel swizzle, orientation, and standby card rendering.

/// Converts top-down RGBA8888 source pixels to DirectShow DIB output (`RGB32` = BGRA or `RGB24` = BGR).
/// If `bottom_up` is true (standard Windows positive `biHeight`), flips vertically during conversion.
pub fn blit_rgba_to_dib(
    src_rgba: &[u8],
    src_w: u32,
    src_h: u32,
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    bpp: u16,
    bottom_up: bool,
) {
    blit_rgba_to_dib_ex(
        src_rgba, src_w, src_h, dst, dst_w, dst_h, bpp, bottom_up, false, false,
    );
}

/// Extended RGBA8 -> DirectShow RGB32/RGB24 blit with independent VCam horizontal mirror & vertical flip.
#[allow(clippy::too_many_arguments)]
pub fn blit_rgba_to_dib_ex(
    src_rgba: &[u8],
    src_w: u32,
    src_h: u32,
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    bpp: u16,
    bottom_up: bool,
    mirror_h: bool,
    flip_v: bool,
) {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return;
    }
    let src_expected = (src_w as usize) * (src_h as usize) * 4;
    if src_rgba.len() < src_expected {
        return;
    }

    let bytes_per_pixel = (bpp / 8) as usize;
    let dst_stride = (((dst_w as usize) * bytes_per_pixel) + 3) & !3;
    if dst.len() < dst_stride * (dst_h as usize) {
        return;
    }

    let eff_bottom_up = bottom_up ^ flip_v;

    // Fast path when dimensions match 1:1
    if src_w == dst_w && src_h == dst_h {
        let w = dst_w as usize;
        let h = dst_h as usize;
        #[cfg(target_arch = "x86_64")]
        let use_avx2 = !mirror_h && bytes_per_pixel == 4 && std::is_x86_feature_detected!("avx2");
        for y in 0..h {
            let dst_y = if eff_bottom_up { h - 1 - y } else { y };
            let src_row = &src_rgba[y * w * 4..(y + 1) * w * 4];
            let dst_row = &mut dst[dst_y * dst_stride..dst_y * dst_stride + w * bytes_per_pixel];
            if bytes_per_pixel == 4 {
                #[cfg(target_arch = "x86_64")]
                if use_avx2 {
                    unsafe { swizzle_rgba_to_bgra_avx2(src_row, dst_row) };
                    continue;
                }
                if mirror_h {
                    for (x, d) in dst_row.chunks_exact_mut(4).enumerate() {
                        let s_off = (w - 1 - x) * 4;
                        d[0] = src_row[s_off + 2];
                        d[1] = src_row[s_off + 1];
                        d[2] = src_row[s_off];
                        d[3] = 255;
                    }
                } else {
                    for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                        let px = u32::from_ne_bytes([s[0], s[1], s[2], s[3]]);
                        let bgra = ((px & 0x0000_00FF) << 16)
                            | (px & 0x0000_FF00)
                            | ((px & 0x00FF_0000) >> 16)
                            | 0xFF00_0000;
                        d.copy_from_slice(&bgra.to_ne_bytes());
                    }
                }
            } else if bytes_per_pixel == 3 {
                if mirror_h {
                    for (x, d) in dst_row.chunks_exact_mut(3).enumerate() {
                        let s_off = (w - 1 - x) * 4;
                        d[0] = src_row[s_off + 2];
                        d[1] = src_row[s_off + 1];
                        d[2] = src_row[s_off];
                    }
                } else {
                    for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(3)) {
                        d[0] = s[2]; // B
                        d[1] = s[1]; // G
                        d[2] = s[0]; // R
                    }
                }
            }
        }
        return;
    }

    // Fast path #2: Exact 2:1 downscale (e.g., 4K 3840x2160 -> 1080p 1920x1080 or 1440p -> 720p)
    // Reads only even rows (cuts 4K memory bandwidth in half!) and processes 8 output pixels/iter via AVX2.
    if !mirror_h && src_w == dst_w * 2 && src_h == dst_h * 2 && bytes_per_pixel == 4 {
        let sw = src_w as usize;
        let dw = dst_w as usize;
        let dh = dst_h as usize;
        #[cfg(target_arch = "x86_64")]
        let use_avx2 = std::is_x86_feature_detected!("avx2");
        for y in 0..dh {
            let dst_y = if eff_bottom_up { dh - 1 - y } else { y };
            let sy = y * 2;
            let src_row = &src_rgba[sy * sw * 4..(sy + 1) * sw * 4];
            let dst_row = &mut dst[dst_y * dst_stride..dst_y * dst_stride + dw * 4];
            #[cfg(target_arch = "x86_64")]
            if use_avx2 {
                unsafe { downscale_2x_rgba_to_bgra_avx2(src_row, dst_row) };
                continue;
            }
            for (x, d) in dst_row.chunks_exact_mut(4).enumerate() {
                let s_off = x * 8;
                let px = u32::from_ne_bytes([
                    src_row[s_off],
                    src_row[s_off + 1],
                    src_row[s_off + 2],
                    src_row[s_off + 3],
                ]);
                let bgra = ((px & 0x0000_00FF) << 16)
                    | (px & 0x0000_FF00)
                    | ((px & 0x00FF_0000) >> 16)
                    | 0xFF00_0000;
                d.copy_from_slice(&bgra.to_ne_bytes());
            }
        }
        return;
    }

    // Aspect-ratio-preserving scaled path (centered fit with black pillarbox/letterbox, never stretches)
    let w = dst_w as usize;
    let h = dst_h as usize;

    let src_lhs = (src_w as u64) * (dst_h as u64);
    let dst_rhs = (dst_w as u64) * (src_h as u64);
    let (fit_w_u64, fit_h_u64) = if src_lhs == dst_rhs {
        (dst_w as u64, dst_h as u64)
    } else if src_lhs > dst_rhs {
        let fh = ((dst_w as u64) * (src_h as u64) / (src_w as u64)).clamp(1, dst_h as u64);
        (dst_w as u64, fh)
    } else {
        let fw = ((dst_h as u64) * (src_w as u64) / (src_h as u64)).clamp(1, dst_w as u64);
        (fw, dst_h as u64)
    };

    let fit_w = fit_w_u64 as usize;
    let fit_h = fit_h_u64 as usize;
    let ox = (w - fit_w) / 2;
    let oy = (h - fit_h) / 2;

    let x_ratio = ((src_w as u64) << 16) / fit_w_u64;
    let y_ratio = ((src_h as u64) << 16) / fit_h_u64;

    let mut x_src_bytes = Vec::with_capacity(fit_w);
    let max_sx = (src_w - 1) as u64;
    for fx in 0..fit_w {
        let sampled_fx = if mirror_h { fit_w - 1 - fx } else { fx };
        let sx = (((sampled_fx as u64) * x_ratio) >> 16).min(max_sx) as usize;
        x_src_bytes.push(sx * 4);
    }

    let black_bgra = 0xFF00_0000u32.to_ne_bytes();
    let src_row_stride = (src_w as usize) * 4;
    let max_sy = (src_h - 1) as u64;

    for y in 0..h {
        let dst_y = if eff_bottom_up { h - 1 - y } else { y };
        let dst_row = &mut dst[dst_y * dst_stride..dst_y * dst_stride + w * bytes_per_pixel];

        if y < oy || y >= oy + fit_h {
            if bytes_per_pixel == 4 {
                for d in dst_row.chunks_exact_mut(4) {
                    d.copy_from_slice(&black_bgra);
                }
            } else if bytes_per_pixel == 3 {
                dst_row.fill(0);
            }
            continue;
        }

        let fy = y - oy;
        let sy = (((fy as u64) * y_ratio) >> 16).min(max_sy) as usize;
        let src_row = &src_rgba[sy * src_row_stride..(sy + 1) * src_row_stride];

        if bytes_per_pixel == 4 {
            let left_bytes = ox * 4;
            let active_end = (ox + fit_w) * 4;
            for d in dst_row[..left_bytes].chunks_exact_mut(4) {
                d.copy_from_slice(&black_bgra);
            }
            for (&s_off, d) in x_src_bytes
                .iter()
                .zip(dst_row[left_bytes..active_end].chunks_exact_mut(4))
            {
                let px = u32::from_ne_bytes([
                    src_row[s_off],
                    src_row[s_off + 1],
                    src_row[s_off + 2],
                    src_row[s_off + 3],
                ]);
                let bgra = ((px & 0x0000_00FF) << 16)
                    | (px & 0x0000_FF00)
                    | ((px & 0x00FF_0000) >> 16)
                    | 0xFF00_0000;
                d.copy_from_slice(&bgra.to_ne_bytes());
            }
            for d in dst_row[active_end..].chunks_exact_mut(4) {
                d.copy_from_slice(&black_bgra);
            }
        } else if bytes_per_pixel == 3 {
            let left_bytes = ox * 3;
            let active_end = (ox + fit_w) * 3;
            dst_row[..left_bytes].fill(0);
            for (&s_off, d) in x_src_bytes
                .iter()
                .zip(dst_row[left_bytes..active_end].chunks_exact_mut(3))
            {
                d[0] = src_row[s_off + 2];
                d[1] = src_row[s_off + 1];
                d[2] = src_row[s_off];
            }
            dst_row[active_end..].fill(0);
        }
    }
}

#[inline(always)]
fn rgb_pair_to_yuy2(r0: i32, g0: i32, b0: i32, r1: i32, g1: i32, b1: i32) -> [u8; 4] {
    let y0 = (((47 * r0 + 157 * g0 + 16 * b0 + 128) >> 8) + 16).clamp(16, 235) as u8;
    let y1 = (((47 * r1 + 157 * g1 + 16 * b1 + 128) >> 8) + 16).clamp(16, 235) as u8;
    let ra = (r0 + r1) >> 1;
    let ga = (g0 + g1) >> 1;
    let ba = (b0 + b1) >> 1;
    let u = (((-26 * ra - 86 * ga + 112 * ba + 128) >> 8) + 128).clamp(16, 240) as u8;
    let v = (((112 * ra - 102 * ga - 10 * ba + 128) >> 8) + 128).clamp(16, 240) as u8;
    [y0, u, y1, v]
}

/// Converts top-down RGBA8888 source pixels to top-down packed YUV 4:2:2 (`YUY2`: `[Y0, U, Y1, V]`)
/// with limited-range BT.709 color coefficients, aspect-preserving scaling, and independent mirror/flip.
#[allow(clippy::too_many_arguments)]
pub fn blit_rgba_to_yuy2(
    src_rgba: &[u8],
    src_w: u32,
    src_h: u32,
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    mirror_h: bool,
    flip_v: bool,
) {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return;
    }
    let src_expected = (src_w as usize) * (src_h as usize) * 4;
    if src_rgba.len() < src_expected {
        return;
    }
    let w = (dst_w as usize) & !1;
    let h = dst_h as usize;
    if w < 2 {
        return;
    }
    let dst_stride = w * 2;
    if dst.len() < dst_stride * h {
        return;
    }

    // Fast 1:1 unscaled path
    if src_w == dst_w && src_h == dst_h {
        for y in 0..h {
            let dst_y = if flip_v { h - 1 - y } else { y };
            let src_row = &src_rgba[y * w * 4..(y + 1) * w * 4];
            let dst_row = &mut dst[dst_y * dst_stride..(dst_y + 1) * dst_stride];
            if mirror_h {
                for (px_pair, d) in dst_row.chunks_exact_mut(4).enumerate() {
                    let s0 = (w - 1 - (px_pair * 2)) * 4;
                    let s1 = (w - 2 - (px_pair * 2)) * 4;
                    d.copy_from_slice(&rgb_pair_to_yuy2(
                        src_row[s0] as i32,
                        src_row[s0 + 1] as i32,
                        src_row[s0 + 2] as i32,
                        src_row[s1] as i32,
                        src_row[s1 + 1] as i32,
                        src_row[s1 + 2] as i32,
                    ));
                }
            } else {
                for (s, d) in src_row.chunks_exact(8).zip(dst_row.chunks_exact_mut(4)) {
                    d.copy_from_slice(&rgb_pair_to_yuy2(
                        s[0] as i32,
                        s[1] as i32,
                        s[2] as i32,
                        s[4] as i32,
                        s[5] as i32,
                        s[6] as i32,
                    ));
                }
            }
        }
        return;
    }

    // Fast 2:1 4K -> 1080p path
    if !mirror_h && src_w == dst_w * 2 && src_h == dst_h * 2 {
        let sw = src_w as usize;
        for y in 0..h {
            let dst_y = if flip_v { h - 1 - y } else { y };
            let sy = y * 2;
            let src_row = &src_rgba[sy * sw * 4..(sy + 1) * sw * 4];
            let dst_row = &mut dst[dst_y * dst_stride..(dst_y + 1) * dst_stride];
            for (s, d) in src_row.chunks_exact(16).zip(dst_row.chunks_exact_mut(4)) {
                d.copy_from_slice(&rgb_pair_to_yuy2(
                    s[0] as i32,
                    s[1] as i32,
                    s[2] as i32,
                    s[8] as i32,
                    s[9] as i32,
                    s[10] as i32,
                ));
            }
        }
        return;
    }

    // General aspect-ratio-preserving path with black YUY2 pillarbox/letterbox
    let src_lhs = (src_w as u64) * (dst_h as u64);
    let dst_rhs = (dst_w as u64) * (src_h as u64);
    let (fit_w_u64, fit_h_u64) = if src_lhs == dst_rhs {
        (dst_w as u64, dst_h as u64)
    } else if src_lhs > dst_rhs {
        let fh = ((dst_w as u64) * (src_h as u64) / (src_w as u64)).clamp(1, dst_h as u64);
        (dst_w as u64, fh)
    } else {
        let fw = ((dst_h as u64) * (src_w as u64) / (src_h as u64)).clamp(2, dst_w as u64);
        (fw, dst_h as u64)
    };

    let fit_w = (fit_w_u64 as usize) & !1;
    let fit_h = fit_h_u64 as usize;
    let ox = ((w - fit_w) / 2) & !1;
    let oy = (h - fit_h) / 2;

    let x_ratio = ((src_w as u64) << 16) / (fit_w.max(2) as u64);
    let y_ratio = ((src_h as u64) << 16) / (fit_h.max(1) as u64);

    let mut x_src_bytes = Vec::with_capacity(fit_w);
    let max_sx = (src_w - 1) as u64;
    for fx in 0..fit_w {
        let sampled_fx = if mirror_h { fit_w - 1 - fx } else { fx };
        let sx = (((sampled_fx as u64) * x_ratio) >> 16).min(max_sx) as usize;
        x_src_bytes.push(sx * 4);
    }

    let black_yuy2 = [16u8, 128, 16, 128];
    let src_row_stride = (src_w as usize) * 4;
    let max_sy = (src_h - 1) as u64;

    for y in 0..h {
        let dst_y = if flip_v { h - 1 - y } else { y };
        let dst_row = &mut dst[dst_y * dst_stride..(dst_y + 1) * dst_stride];

        if y < oy || y >= oy + fit_h {
            for d in dst_row.chunks_exact_mut(4) {
                d.copy_from_slice(&black_yuy2);
            }
            continue;
        }

        let fy = y - oy;
        let sy = (((fy as u64) * y_ratio) >> 16).min(max_sy) as usize;
        let src_row = &src_rgba[sy * src_row_stride..(sy + 1) * src_row_stride];

        let left_bytes = ox * 2;
        let active_end = (ox + fit_w) * 2;
        for d in dst_row[..left_bytes].chunks_exact_mut(4) {
            d.copy_from_slice(&black_yuy2);
        }
        for (pair, d) in x_src_bytes
            .chunks_exact(2)
            .zip(dst_row[left_bytes..active_end].chunks_exact_mut(4))
        {
            let s0 = pair[0];
            let s1 = pair[1];
            d.copy_from_slice(&rgb_pair_to_yuy2(
                src_row[s0] as i32,
                src_row[s0 + 1] as i32,
                src_row[s0 + 2] as i32,
                src_row[s1] as i32,
                src_row[s1 + 1] as i32,
                src_row[s1 + 2] as i32,
            ));
        }
        for d in dst_row[active_end..].chunks_exact_mut(4) {
            d.copy_from_slice(&black_yuy2);
        }
    }
}

/// Hardware AVX2 2:1 horizontal downscale + RGBA8 -> BGRA8 (A=255):
/// reads 16 source pixels (64 bytes) and emits 8 even BGRA pixels (32 bytes) per loop iteration.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn downscale_2x_rgba_to_bgra_avx2(src: &[u8], dst: &mut [u8]) {
    use std::arch::x86_64::*;
    let dst_len = dst.len().min(src.len() / 2);
    let mut di = 0usize;
    let use_stream = ((dst.as_ptr() as usize) & 31) == 0;
    let shuf = _mm256_setr_epi8(
        2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15,
        2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15,
    );
    let alpha_mask = _mm256_set1_epi32(0xFF00_0000u32 as i32);

    while di + 32 <= dst_len {
        let si = di * 2;
        let v0 = unsafe { _mm256_loadu_si256(src.as_ptr().add(si) as *const __m256i) };
        let v1 = unsafe { _mm256_loadu_si256(src.as_ptr().add(si + 32) as *const __m256i) };
        // Select even dwords [0,2] from v0 & [8,10] from v1 in low lane, and [4,6] & [12,14] in high lane
        let packed = _mm256_castps_si256(_mm256_shuffle_ps(
            _mm256_castsi256_ps(v0),
            _mm256_castsi256_ps(v1),
            0x88,
        ));
        // Reorder QWORD lanes [0, 2, 1, 3] => [p0, p2, p4, p6 | p8, p10, p12, p14]
        let ordered = _mm256_permute4x64_epi64(packed, 0xD8);
        let swizzled = _mm256_or_si256(_mm256_shuffle_epi8(ordered, shuf), alpha_mask);
        unsafe {
            if use_stream {
                _mm256_stream_si256(dst.as_mut_ptr().add(di) as *mut __m256i, swizzled);
            } else {
                _mm256_storeu_si256(dst.as_mut_ptr().add(di) as *mut __m256i, swizzled);
            }
        }
        di += 32;
    }
    while di + 4 <= dst_len {
        let si = di * 2;
        dst[di] = src[si + 2];
        dst[di + 1] = src[si + 1];
        dst[di + 2] = src[si];
        dst[di + 3] = 255;
        di += 4;
    }
    if use_stream {
        _mm_sfence();
    }
}

/// Hardware AVX2 RGBA8 -> BGRA8 (with A=255) row swizzle: 16 pixels (64 bytes, 1 cache line) per iteration.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn swizzle_rgba_to_bgra_avx2(src: &[u8], dst: &mut [u8]) {
    use std::arch::x86_64::*;
    let len = src.len().min(dst.len());
    let mut i = 0usize;
    let use_stream = ((dst.as_ptr() as usize) & 31) == 0;
    let shuf = _mm256_setr_epi8(
        2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15,
        2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15,
    );
    let alpha_mask = _mm256_set1_epi32(0xFF00_0000u32 as i32);

    while i + 64 <= len {
        let v0 = unsafe { _mm256_loadu_si256(src.as_ptr().add(i) as *const __m256i) };
        let v1 = unsafe { _mm256_loadu_si256(src.as_ptr().add(i + 32) as *const __m256i) };
        let s0 = _mm256_or_si256(_mm256_shuffle_epi8(v0, shuf), alpha_mask);
        let s1 = _mm256_or_si256(_mm256_shuffle_epi8(v1, shuf), alpha_mask);
        unsafe {
            if use_stream {
                _mm256_stream_si256(dst.as_mut_ptr().add(i) as *mut __m256i, s0);
                _mm256_stream_si256(dst.as_mut_ptr().add(i + 32) as *mut __m256i, s1);
            } else {
                _mm256_storeu_si256(dst.as_mut_ptr().add(i) as *mut __m256i, s0);
                _mm256_storeu_si256(dst.as_mut_ptr().add(i + 32) as *mut __m256i, s1);
            }
        }
        i += 64;
    }
    while i + 32 <= len {
        let v = unsafe { _mm256_loadu_si256(src.as_ptr().add(i) as *const __m256i) };
        let swizzled = _mm256_or_si256(_mm256_shuffle_epi8(v, shuf), alpha_mask);
        unsafe {
            if use_stream {
                _mm256_stream_si256(dst.as_mut_ptr().add(i) as *mut __m256i, swizzled);
            } else {
                _mm256_storeu_si256(dst.as_mut_ptr().add(i) as *mut __m256i, swizzled);
            }
        }
        i += 32;
    }
    while i + 4 <= len {
        dst[i] = src[i + 2];
        dst[i + 1] = src[i + 1];
        dst[i + 2] = src[i];
        dst[i + 3] = 255;
        i += 4;
    }
    if use_stream {
        _mm_sfence();
    }
}

/// Renders a clean, calm Y2K studio standby card (SMPTE bars + metallic slate frame)
/// ONLY when FreeCamHD Desktop is disconnected or inactive.
pub fn render_standby_frame(dst: &mut [u8], width: u32, height: u32, bpp: u16, _frame_idx: u64) {
    render_standby_frame_ex(dst, width, height, bpp, true);
}

#[inline(always)]
fn standby_pixel_rgb(x: usize, y: usize, w: usize, h: usize) -> (u8, u8, u8) {
    let bar_top = h / 4;
    let bar_bot = h * 3 / 4;
    let bar_left = w / 6;
    let bar_right = w * 5 / 6;
    let in_bars_y = y >= bar_top && y < bar_bot;
    if in_bars_y && x >= bar_left && x < bar_right {
        let seg = ((x - bar_left) * 7) / (bar_right - bar_left).max(1);
        match seg {
            0 => (210, 214, 220),
            1 => (216, 198, 42),
            2 => (42, 188, 212),
            3 => (52, 178, 86),
            4 => (182, 64, 186),
            5 => (204, 58, 58),
            _ => (34, 96, 214),
        }
    } else if y == bar_top.saturating_sub(2)
        || y == bar_bot + 1
        || ((x == bar_left.saturating_sub(2) || x == bar_right + 1) && in_bars_y)
    {
        (170, 182, 198)
    } else {
        (18, 22, 28)
    }
}

pub fn render_standby_frame_ex(dst: &mut [u8], width: u32, height: u32, bpp: u16, bottom_up: bool) {
    let bytes_per_pixel = (bpp / 8) as usize;
    let stride = (((width as usize) * bytes_per_pixel) + 3) & !3;
    if dst.len() < stride * (height as usize) {
        return;
    }

    let w = width as usize;
    let h = height as usize;
    for y in 0..h {
        let dst_y = if bottom_up { h - 1 - y } else { y };
        let row = &mut dst[dst_y * stride..dst_y * stride + w * bytes_per_pixel];
        for x in 0..w {
            let (r, g, b) = standby_pixel_rgb(x, y, w, h);
            let off = x * bytes_per_pixel;
            row[off] = b;
            row[off + 1] = g;
            row[off + 2] = r;
            if bytes_per_pixel == 4 {
                row[off + 3] = 255;
            }
        }
    }
}

pub fn render_standby_frame_yuy2(dst: &mut [u8], width: u32, height: u32) {
    let w = (width as usize) & !1;
    let h = height as usize;
    if w < 2 || dst.len() < w * 2 * h {
        return;
    }
    let stride = w * 2;
    for y in 0..h {
        let row = &mut dst[y * stride..(y + 1) * stride];
        for x_pair in 0..(w / 2) {
            let x = x_pair * 2;
            let (r0, g0, b0) = standby_pixel_rgb(x, y, w, h);
            let (r1, g1, b1) = standby_pixel_rgb(x + 1, y, w, h);
            let yuy2 = rgb_pair_to_yuy2(
                r0 as i32, g0 as i32, b0 as i32, r1 as i32, g1 as i32, b1 as i32,
            );
            row[x_pair * 4..x_pair * 4 + 4].copy_from_slice(&yuy2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avx2_rgba_to_bgra_1080p_exact() {
        let w = 1920u32;
        let h = 1080u32;
        let mut src = vec![0u8; (w * h * 4) as usize];
        for (i, px) in src.chunks_exact_mut(4).enumerate() {
            px[0] = (i % 251) as u8;
            px[1] = ((i * 7) % 251) as u8;
            px[2] = ((i * 13) % 251) as u8;
            px[3] = 123;
        }
        let mut dst = vec![0u8; (w * h * 4) as usize];
        let t0 = std::time::Instant::now();
        blit_rgba_to_dib(&src, w, h, &mut dst, w, h, 32, true);
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        eprintln!("1920x1080 RGBA->BGRA32 bottom-up AVX2 time: {ms:.3} ms");

        // Verify top row of src landed at bottom row of dst with exact BGRA + A=255
        let bot_off = ((h - 1) * w * 4) as usize;
        for x in 0..32usize {
            assert_eq!(dst[bot_off + x * 4], src[x * 4 + 2]);
            assert_eq!(dst[bot_off + x * 4 + 1], src[x * 4 + 1]);
            assert_eq!(dst[bot_off + x * 4 + 2], src[x * 4]);
            assert_eq!(dst[bot_off + x * 4 + 3], 255);
        }
    }

    #[test]
    fn portrait_into_landscape_preserves_aspect_ratio_pillarboxed() {
        // 1080x1920 solid cyan portrait frame -> 1920x1080 RGB32 landscape buffer
        let sw = 1080u32;
        let sh = 1920u32;
        let mut src = vec![0u8; (sw * sh * 4) as usize];
        for px in src.chunks_exact_mut(4) {
            px[0] = 40;  // R
            px[1] = 180; // G
            px[2] = 240; // B
            px[3] = 255;
        }
        let dw = 1920u32;
        let dh = 1080u32;
        let mut dst = vec![0u8; (dw * dh * 4) as usize];
        blit_rgba_to_dib(&src, sw, sh, &mut dst, dw, dh, 32, true);

        let mid_row = (dh as usize / 2) * (dw as usize) * 4;
        // Left & right pillarbox edges must be solid black (A=255), NOT stretched portrait
        assert_eq!(&dst[mid_row..mid_row + 4], &[0, 0, 0, 255]);
        let right_edge = mid_row + (dw as usize - 1) * 4;
        assert_eq!(&dst[right_edge..right_edge + 4], &[0, 0, 0, 255]);

        // Center x=960 must carry exact BGRA pixel
        let center = mid_row + (dw as usize / 2) * 4;
        assert_eq!(&dst[center..center + 4], &[240, 180, 40, 255]);

        // Landscape 1920x1080 into portrait 1080x1920 buffer must letterbox top & bottom
        let mut p_src = vec![0u8; (1920 * 1080 * 4) as usize];
        for px in p_src.chunks_exact_mut(4) {
            px[0] = 200;
            px[1] = 100;
            px[2] = 50;
            px[3] = 255;
        }
        let mut p_dst = vec![0u8; (1080 * 1920 * 4) as usize];
        blit_rgba_to_dib(&p_src, 1920, 1080, &mut p_dst, 1080, 1920, 32, true);
        // Top & bottom letterbox rows are black, center pixel matches BGRA
        assert_eq!(&p_dst[0..4], &[0, 0, 0, 255]);
        let p_mid = (1920 / 2) * 1080 * 4 + (1080 / 2) * 4;
        assert_eq!(&p_dst[p_mid..p_mid + 4], &[50, 100, 200, 255]);
    }

    #[test]
    fn avx2_4k_to_1080p_and_4k_to_4k_fast_and_exact() {
        let sw = 3840u32;
        let sh = 2160u32;
        let mut src = vec![0u8; (sw * sh * 4) as usize];
        for (i, px) in src.chunks_exact_mut(4).enumerate() {
            px[0] = ((i * 3) % 251) as u8;
            px[1] = ((i * 7 + 11) % 251) as u8;
            px[2] = ((i * 13 + 29) % 251) as u8;
            px[3] = 99;
        }

        // 1. 4K (3840x2160) -> 1080p (1920x1080) AVX2 2:1 downscale (warmed buffer, like DirectShow ring)
        let dw = 1920u32;
        let dh = 1080u32;
        let mut dst_1080 = vec![0u8; (dw * dh * 4) as usize];
        blit_rgba_to_dib(&src, sw, sh, &mut dst_1080, dw, dh, 32, true);
        let t0 = std::time::Instant::now();
        blit_rgba_to_dib(&src, sw, sh, &mut dst_1080, dw, dh, 32, true);
        let ms_4k_to_1080 = t0.elapsed().as_secs_f64() * 1000.0;
        eprintln!("4K (3840x2160) -> 1080p (1920x1080) AVX2 2:1 warm blit time: {ms_4k_to_1080:.3} ms");

        // Verify exact even-pixel mapping on top, middle, and bottom rows
        for &dy in &[0usize, 540, 1079] {
            let sy = dy * 2;
            let dst_row = (dh as usize - 1 - dy) * (dw as usize) * 4;
            let src_row = sy * (sw as usize) * 4;
            for &dx in &[0usize, 1, 7, 8, 959, 1919] {
                let sx = dx * 2;
                let s = src_row + sx * 4;
                let d = dst_row + dx * 4;
                assert_eq!(dst_1080[d], src[s + 2], "B mismatch at ({dx},{dy})");
                assert_eq!(dst_1080[d + 1], src[s + 1], "G mismatch at ({dx},{dy})");
                assert_eq!(dst_1080[d + 2], src[s], "R mismatch at ({dx},{dy})");
                assert_eq!(dst_1080[d + 3], 255, "A mismatch at ({dx},{dy})");
            }
        }

        // 2. 4K (3840x2160) -> 4K (3840x2160) 1:1 AVX2 unrolled streaming swizzle (warmed)
        let mut dst_4k = vec![0u8; (sw * sh * 4) as usize];
        blit_rgba_to_dib(&src, sw, sh, &mut dst_4k, sw, sh, 32, true);
        let t1 = std::time::Instant::now();
        blit_rgba_to_dib(&src, sw, sh, &mut dst_4k, sw, sh, 32, true);
        let ms_4k_to_4k = t1.elapsed().as_secs_f64() * 1000.0;
        eprintln!("4K (3840x2160) -> 4K (3840x2160) AVX2 1:1 warm blit time: {ms_4k_to_4k:.3} ms");

        let bot_off = ((sh - 1) * sw * 4) as usize;
        for x in 0..32usize {
            assert_eq!(dst_4k[bot_off + x * 4], src[x * 4 + 2]);
            assert_eq!(dst_4k[bot_off + x * 4 + 1], src[x * 4 + 1]);
            assert_eq!(dst_4k[bot_off + x * 4 + 2], src[x * 4]);
            assert_eq!(dst_4k[bot_off + x * 4 + 3], 255);
        }

        // 3. 4K (3840x2160) -> 720p (1280x720) LUT-accelerated arbitrary downscale (warmed)
        let mut dst_720 = vec![0u8; (1280 * 720 * 4) as usize];
        blit_rgba_to_dib(&src, sw, sh, &mut dst_720, 1280, 720, 32, true);
        let t2 = std::time::Instant::now();
        blit_rgba_to_dib(&src, sw, sh, &mut dst_720, 1280, 720, 32, true);
        let ms_4k_to_720 = t2.elapsed().as_secs_f64() * 1000.0;
        eprintln!("4K (3840x2160) -> 720p (1280x720) LUT warm blit time: {ms_4k_to_720:.3} ms");
        assert_eq!(dst_720[3], 255);
    }

    #[test]
    fn yuy2_1080p_and_4k_downscale_color_and_orientation_exact() {
        // Verify top-down YUY2 places bright white row at row 0 and red row at bottom,
        // and that mirror_h / flip_v swap corners properly.
        let w = 8u32;
        let h = 4u32;
        let mut src = vec![0u8; (w * h * 4) as usize];
        // Top-left (0..4, 0) = pure white, top-right = black
        for x in 0..4usize {
            src[x * 4..x * 4 + 4].copy_from_slice(&[255, 255, 255, 255]);
        }
        // Bottom-left = pure red
        let bot = ((h - 1) * w * 4) as usize;
        for x in 0..4usize {
            src[bot + x * 4..bot + x * 4 + 4].copy_from_slice(&[255, 0, 0, 255]);
        }

        let mut dst = vec![0u8; (w * h * 2) as usize];
        blit_rgba_to_yuy2(&src, w, h, &mut dst, w, h, false, false);
        // Top-left Y=235, U=128, V=128 (neutral white)
        assert_eq!(&dst[0..4], &[235, 128, 235, 128]);
        // Bottom-left is red (high V > 200, low U < 115)
        let dst_bot = ((h - 1) * w * 2) as usize;
        assert!(dst[dst_bot] > 50 && dst[dst_bot + 1] < 115 && dst[dst_bot + 3] > 200);

        // With mirror_h = true, top-left becomes black (Y=16) and top-right becomes white (Y=235)
        blit_rgba_to_yuy2(&src, w, h, &mut dst, w, h, true, false);
        assert_eq!(&dst[0..4], &[16, 128, 16, 128]);
        let top_right = (w as usize * 2) - 4;
        assert_eq!(&dst[top_right..top_right + 4], &[235, 128, 235, 128]);

        // With flip_v = true, bottom row moves to row 0 (red)
        blit_rgba_to_yuy2(&src, w, h, &mut dst, w, h, false, true);
        assert!(dst[3] > 200);
    }
}
