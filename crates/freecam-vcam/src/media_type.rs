use std::ffi::c_void;
use std::mem::size_of;

use parking_lot::Mutex;
use windows::Win32::Foundation::{BOOL, E_INVALIDARG, E_OUTOFMEMORY, E_POINTER, RECT, S_FALSE, S_OK};
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
use windows::Win32::Media::DirectShow::{
    IEnumMediaTypes, IEnumMediaTypes_Impl, IEnumPins, IEnumPins_Impl, IPin,
    VIDEO_STREAM_CONFIG_CAPS,
};
use windows::Win32::Media::MediaFoundation::{
    AM_MEDIA_TYPE, FORMAT_VideoInfo, MEDIASUBTYPE_RGB24, MEDIASUBTYPE_RGB32, MEDIASUBTYPE_YUY2,
    MEDIATYPE_Video, VIDEOINFOHEADER,
};
use windows::Win32::System::Com::{CoTaskMemAlloc, CoTaskMemFree};
use windows_core::{GUID, HRESULT, implement};

use crate::{dec_objects, inc_objects};

pub const FOURCC_YUY2: u32 = u32::from_le_bytes(*b"YUY2"); // 0x32595559

#[derive(Debug, Clone, Copy)]
pub struct VideoFormatSpec {
    pub width: i32,
    pub height: i32,
    pub fps: u32,
    pub bpp: u16,
    pub subtype: GUID,
}

impl VideoFormatSpec {
    pub fn avg_time_per_frame(&self) -> i64 {
        10_000_000i64 / (self.fps.max(1) as i64)
    }

    pub fn is_yuy2(&self) -> bool {
        self.subtype == MEDIASUBTYPE_YUY2
    }

    pub fn sample_size(&self) -> u32 {
        if self.is_yuy2() {
            let stride = ((self.width.unsigned_abs() + 1) & !1) * 2;
            stride * self.height.unsigned_abs()
        } else {
            let bytes_per_pixel = (self.bpp / 8) as u32;
            let stride = (((self.width.unsigned_abs()) * bytes_per_pixel) + 3) & !3;
            stride * self.height.unsigned_abs()
        }
    }
}

/// Supported DirectShow capture formats advertised to OBS, Discord, Zoom, Meet, Teams.
/// Places `MEDIASUBTYPE_YUY2` first (native top-down 4:2:2 YUV preferred by OBS & WebRTC/Discord),
/// followed by `RGB32` and `RGB24` compatibility modes.
pub const SUPPORTED_FORMATS: &[VideoFormatSpec] = &[
    // --- Native YUY2 formats (top-down, universal OBS / Discord / WebRTC compatibility) ---
    VideoFormatSpec {
        width: 1920,
        height: 1080,
        fps: 60,
        bpp: 16,
        subtype: MEDIASUBTYPE_YUY2,
    },
    VideoFormatSpec {
        width: 1920,
        height: 1080,
        fps: 120,
        bpp: 16,
        subtype: MEDIASUBTYPE_YUY2,
    },
    VideoFormatSpec {
        width: 1920,
        height: 1080,
        fps: 30,
        bpp: 16,
        subtype: MEDIASUBTYPE_YUY2,
    },
    VideoFormatSpec {
        width: 1280,
        height: 720,
        fps: 120,
        bpp: 16,
        subtype: MEDIASUBTYPE_YUY2,
    },
    VideoFormatSpec {
        width: 1280,
        height: 720,
        fps: 60,
        bpp: 16,
        subtype: MEDIASUBTYPE_YUY2,
    },
    VideoFormatSpec {
        width: 1280,
        height: 720,
        fps: 30,
        bpp: 16,
        subtype: MEDIASUBTYPE_YUY2,
    },
    VideoFormatSpec {
        width: 3840,
        height: 2160,
        fps: 60,
        bpp: 16,
        subtype: MEDIASUBTYPE_YUY2,
    },
    VideoFormatSpec {
        width: 3840,
        height: 2160,
        fps: 30,
        bpp: 16,
        subtype: MEDIASUBTYPE_YUY2,
    },
    VideoFormatSpec {
        width: 640,
        height: 480,
        fps: 30,
        bpp: 16,
        subtype: MEDIASUBTYPE_YUY2,
    },
    VideoFormatSpec {
        width: 1080,
        height: 1920,
        fps: 60,
        bpp: 16,
        subtype: MEDIASUBTYPE_YUY2,
    },
    VideoFormatSpec {
        width: 1080,
        height: 1920,
        fps: 30,
        bpp: 16,
        subtype: MEDIASUBTYPE_YUY2,
    },
    VideoFormatSpec {
        width: 720,
        height: 1280,
        fps: 60,
        bpp: 16,
        subtype: MEDIASUBTYPE_YUY2,
    },
    VideoFormatSpec {
        width: 720,
        height: 1280,
        fps: 30,
        bpp: 16,
        subtype: MEDIASUBTYPE_YUY2,
    },
    // --- RGB32 / RGB24 fallback formats ---
    VideoFormatSpec {
        width: 1920,
        height: 1080,
        fps: 60,
        bpp: 32,
        subtype: MEDIASUBTYPE_RGB32,
    },
    VideoFormatSpec {
        width: 1920,
        height: 1080,
        fps: 120,
        bpp: 32,
        subtype: MEDIASUBTYPE_RGB32,
    },
    VideoFormatSpec {
        width: 1920,
        height: 1080,
        fps: 30,
        bpp: 32,
        subtype: MEDIASUBTYPE_RGB32,
    },
    VideoFormatSpec {
        width: 1920,
        height: 1080,
        fps: 30,
        bpp: 24,
        subtype: MEDIASUBTYPE_RGB24,
    },
    VideoFormatSpec {
        width: 1280,
        height: 720,
        fps: 120,
        bpp: 32,
        subtype: MEDIASUBTYPE_RGB32,
    },
    VideoFormatSpec {
        width: 1280,
        height: 720,
        fps: 60,
        bpp: 32,
        subtype: MEDIASUBTYPE_RGB32,
    },
    VideoFormatSpec {
        width: 1280,
        height: 720,
        fps: 30,
        bpp: 32,
        subtype: MEDIASUBTYPE_RGB32,
    },
    VideoFormatSpec {
        width: 1280,
        height: 720,
        fps: 30,
        bpp: 24,
        subtype: MEDIASUBTYPE_RGB24,
    },
    VideoFormatSpec {
        width: 3840,
        height: 2160,
        fps: 60,
        bpp: 32,
        subtype: MEDIASUBTYPE_RGB32,
    },
    VideoFormatSpec {
        width: 3840,
        height: 2160,
        fps: 30,
        bpp: 32,
        subtype: MEDIASUBTYPE_RGB32,
    },
    VideoFormatSpec {
        width: 640,
        height: 480,
        fps: 30,
        bpp: 32,
        subtype: MEDIASUBTYPE_RGB32,
    },
    VideoFormatSpec {
        width: 640,
        height: 480,
        fps: 30,
        bpp: 24,
        subtype: MEDIASUBTYPE_RGB24,
    },
    // Native portrait capture formats (RGB32)
    VideoFormatSpec {
        width: 1080,
        height: 1920,
        fps: 60,
        bpp: 32,
        subtype: MEDIASUBTYPE_RGB32,
    },
    VideoFormatSpec {
        width: 1080,
        height: 1920,
        fps: 30,
        bpp: 32,
        subtype: MEDIASUBTYPE_RGB32,
    },
    VideoFormatSpec {
        width: 720,
        height: 1280,
        fps: 60,
        bpp: 32,
        subtype: MEDIASUBTYPE_RGB32,
    },
    VideoFormatSpec {
        width: 720,
        height: 1280,
        fps: 30,
        bpp: 32,
        subtype: MEDIASUBTYPE_RGB32,
    },
];

pub fn build_am_media_type(spec: VideoFormatSpec) -> windows_core::Result<AM_MEDIA_TYPE> {
    let pb_format = unsafe { CoTaskMemAlloc(size_of::<VIDEOINFOHEADER>()) } as *mut VIDEOINFOHEADER;
    if pb_format.is_null() {
        return Err(E_OUTOFMEMORY.into());
    }
    let sample_size = spec.sample_size();
    let avg_time = spec.avg_time_per_frame();
    let bit_rate = (sample_size as u64) * 8 * (spec.fps as u64);
    let abs_w = spec.width.abs();
    let abs_h = spec.height.abs();
    let is_yuy2 = spec.is_yuy2();
    let bi_height = if is_yuy2 { abs_h } else { spec.height };
    let bi_compression = if is_yuy2 { FOURCC_YUY2 } else { BI_RGB.0 };

    unsafe {
        std::ptr::write(
            pb_format,
            VIDEOINFOHEADER {
                rcSource: RECT {
                    left: 0,
                    top: 0,
                    right: abs_w,
                    bottom: abs_h,
                },
                rcTarget: RECT {
                    left: 0,
                    top: 0,
                    right: abs_w,
                    bottom: abs_h,
                },
                dwBitRate: bit_rate.min(u32::MAX as u64) as u32,
                dwBitErrorRate: 0,
                AvgTimePerFrame: avg_time,
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: abs_w,
                    biHeight: bi_height,
                    biPlanes: 1,
                    biBitCount: spec.bpp,
                    biCompression: bi_compression,
                    biSizeImage: sample_size,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
            },
        );
    }

    Ok(AM_MEDIA_TYPE {
        majortype: MEDIATYPE_Video,
        subtype: spec.subtype,
        bFixedSizeSamples: BOOL(1),
        bTemporalCompression: BOOL(0),
        lSampleSize: sample_size,
        formattype: FORMAT_VideoInfo,
        pUnk: std::mem::ManuallyDrop::new(None),
        cbFormat: size_of::<VIDEOINFOHEADER>() as u32,
        pbFormat: pb_format as *mut u8,
    })
}

pub fn alloc_am_media_type(spec: VideoFormatSpec) -> windows_core::Result<*mut AM_MEDIA_TYPE> {
    let mt = build_am_media_type(spec)?;
    let ptr = unsafe { CoTaskMemAlloc(size_of::<AM_MEDIA_TYPE>()) } as *mut AM_MEDIA_TYPE;
    if ptr.is_null() {
        unsafe { CoTaskMemFree(Some(mt.pbFormat as *const c_void)) };
        return Err(E_OUTOFMEMORY.into());
    }
    unsafe { std::ptr::write(ptr, mt) };
    Ok(ptr)
}

pub fn build_stream_config_caps(spec: VideoFormatSpec) -> VIDEO_STREAM_CONFIG_CAPS {
    use windows::Win32::Foundation::SIZE;
    let abs_w = spec.width.abs();
    let abs_h = spec.height.abs();
    VIDEO_STREAM_CONFIG_CAPS {
        guid: FORMAT_VideoInfo,
        VideoStandard: 0,
        InputSize: SIZE {
            cx: abs_w,
            cy: abs_h,
        },
        MinCroppingSize: SIZE {
            cx: abs_w,
            cy: abs_h,
        },
        MaxCroppingSize: SIZE {
            cx: abs_w,
            cy: abs_h,
        },
        CropGranularityX: 1,
        CropGranularityY: 1,
        CropAlignX: 0,
        CropAlignY: 0,
        MinOutputSize: SIZE {
            cx: abs_w,
            cy: abs_h,
        },
        MaxOutputSize: SIZE {
            cx: abs_w,
            cy: abs_h,
        },
        OutputGranularityX: 2,
        OutputGranularityY: 2,
        StretchTapsX: 0,
        StretchTapsY: 0,
        ShrinkTapsX: 0,
        ShrinkTapsY: 0,
        MinFrameInterval: 83_333,    // 120 fps
        MaxFrameInterval: 1_000_000, // 10 fps
        MinBitsPerSecond: (spec.sample_size() as i32).saturating_mul(10),
        MaxBitsPerSecond: (spec.sample_size() as i32).saturating_mul(120),
    }
}

pub fn parse_format_spec(pmt: *const AM_MEDIA_TYPE) -> Option<VideoFormatSpec> {
    if pmt.is_null() {
        return None;
    }
    let mt = unsafe { &*pmt };
    let zero_guid = GUID::zeroed();
    if mt.majortype != zero_guid && mt.majortype != MEDIATYPE_Video {
        return None;
    }
    if mt.subtype != zero_guid
        && mt.subtype != MEDIASUBTYPE_YUY2
        && mt.subtype != MEDIASUBTYPE_RGB32
        && mt.subtype != MEDIASUBTYPE_RGB24
    {
        return None;
    }
    // Partial media type (e.g., DirectShow IGraphBuilder::Connect wildcard negotiation)
    if mt.formattype == zero_guid || mt.pbFormat.is_null() {
        let mut spec = SUPPORTED_FORMATS[0];
        if mt.subtype == MEDIASUBTYPE_RGB32 {
            spec.subtype = MEDIASUBTYPE_RGB32;
            spec.bpp = 32;
        } else if mt.subtype == MEDIASUBTYPE_RGB24 {
            spec.subtype = MEDIASUBTYPE_RGB24;
            spec.bpp = 24;
        }
        return Some(spec);
    }
    if mt.formattype != FORMAT_VideoInfo || (mt.cbFormat as usize) < size_of::<VIDEOINFOHEADER>() {
        return None;
    }
    let vih = unsafe { &*(mt.pbFormat as *const VIDEOINFOHEADER) };
    let w = vih.bmiHeader.biWidth;
    let h = vih.bmiHeader.biHeight;
    if w <= 0 || h == 0 || w > 3840 || h.abs() > 3840 {
        return None;
    }
    let subtype = if mt.subtype == zero_guid {
        if vih.bmiHeader.biCompression == FOURCC_YUY2 || vih.bmiHeader.biBitCount == 16 {
            MEDIASUBTYPE_YUY2
        } else if vih.bmiHeader.biBitCount == 24 {
            MEDIASUBTYPE_RGB24
        } else {
            MEDIASUBTYPE_RGB32
        }
    } else {
        mt.subtype
    };
    let expected_bpp = if subtype == MEDIASUBTYPE_YUY2 {
        if vih.bmiHeader.biCompression != 0 && vih.bmiHeader.biCompression != FOURCC_YUY2 {
            return None;
        }
        16
    } else if subtype == MEDIASUBTYPE_RGB32 {
        32
    } else {
        24
    };
    if vih.bmiHeader.biBitCount != 0 && vih.bmiHeader.biBitCount != expected_bpp {
        return None;
    }
    let fps = if vih.AvgTimePerFrame > 0 {
        (10_000_000i64 / vih.AvgTimePerFrame).clamp(5, 120) as u32
    } else {
        30
    };
    Some(VideoFormatSpec {
        width: w,
        height: h,
        fps,
        bpp: expected_bpp,
        subtype,
    })
}

#[implement(IEnumMediaTypes)]
pub struct FreeCamEnumMediaTypes {
    formats: Vec<VideoFormatSpec>,
    index: Mutex<usize>,
}

impl FreeCamEnumMediaTypes {
    pub fn new(preferred: VideoFormatSpec) -> Self {
        inc_objects();
        let mut formats = Vec::with_capacity(SUPPORTED_FORMATS.len() + 1);
        formats.push(preferred);
        for &f in SUPPORTED_FORMATS {
            if f.width != preferred.width
                || f.height != preferred.height
                || f.fps != preferred.fps
                || f.subtype != preferred.subtype
            {
                formats.push(f);
            }
        }
        Self {
            formats,
            index: Mutex::new(0),
        }
    }
}

impl Drop for FreeCamEnumMediaTypes {
    fn drop(&mut self) {
        dec_objects();
    }
}

impl IEnumMediaTypes_Impl for FreeCamEnumMediaTypes_Impl {
    fn Next(
        &self,
        cmediatypes: u32,
        ppmediatypes: *mut *mut AM_MEDIA_TYPE,
        pcfetched: *mut u32,
    ) -> HRESULT {
        if ppmediatypes.is_null() {
            return E_POINTER;
        }
        if cmediatypes > 1 && pcfetched.is_null() {
            return E_INVALIDARG;
        }
        let mut idx = self.index.lock();
        let mut fetched = 0u32;
        while fetched < cmediatypes && *idx < self.formats.len() {
            match alloc_am_media_type(self.formats[*idx]) {
                Ok(ptr) => unsafe {
                    *ppmediatypes.add(fetched as usize) = ptr;
                },
                Err(e) => return e.code(),
            }
            *idx += 1;
            fetched += 1;
        }
        if !pcfetched.is_null() {
            unsafe { *pcfetched = fetched };
        }
        if fetched == cmediatypes { S_OK } else { S_FALSE }
    }

    fn Skip(&self, cmediatypes: u32) -> windows_core::Result<()> {
        let mut idx = self.index.lock();
        let remaining = self.formats.len().saturating_sub(*idx);
        if (cmediatypes as usize) <= remaining {
            *idx += cmediatypes as usize;
            Ok(())
        } else {
            *idx = self.formats.len();
            Err(S_FALSE.into())
        }
    }

    fn Reset(&self) -> windows_core::Result<()> {
        *self.index.lock() = 0;
        Ok(())
    }

    fn Clone(&self) -> windows_core::Result<IEnumMediaTypes> {
        let cloned = FreeCamEnumMediaTypes {
            formats: self.formats.clone(),
            index: Mutex::new(*self.index.lock()),
        };
        inc_objects();
        Ok(cloned.into())
    }
}

#[implement(IEnumPins)]
pub struct FreeCamEnumPins {
    pins: Vec<IPin>,
    index: Mutex<usize>,
}

impl FreeCamEnumPins {
    pub fn new(pins: Vec<IPin>) -> Self {
        inc_objects();
        Self {
            pins,
            index: Mutex::new(0),
        }
    }
}

impl Drop for FreeCamEnumPins {
    fn drop(&mut self) {
        dec_objects();
    }
}

impl IEnumPins_Impl for FreeCamEnumPins_Impl {
    fn Next(
        &self,
        cpins: u32,
        pppins: *mut Option<IPin>,
        pcfetched: *mut u32,
    ) -> HRESULT {
        if pppins.is_null() {
            return E_POINTER;
        }
        if cpins > 1 && pcfetched.is_null() {
            return E_INVALIDARG;
        }
        let mut idx = self.index.lock();
        let mut fetched = 0u32;
        while fetched < cpins && *idx < self.pins.len() {
            unsafe {
                std::ptr::write(pppins.add(fetched as usize), Some(self.pins[*idx].clone()));
            }
            *idx += 1;
            fetched += 1;
        }
        if !pcfetched.is_null() {
            unsafe { *pcfetched = fetched };
        }
        if fetched == cpins { S_OK } else { S_FALSE }
    }

    fn Skip(&self, cpins: u32) -> windows_core::Result<()> {
        let mut idx = self.index.lock();
        let remaining = self.pins.len().saturating_sub(*idx);
        if (cpins as usize) <= remaining {
            *idx += cpins as usize;
            Ok(())
        } else {
            *idx = self.pins.len();
            Err(S_FALSE.into())
        }
    }

    fn Reset(&self) -> windows_core::Result<()> {
        *self.index.lock() = 0;
        Ok(())
    }

    fn Clone(&self) -> windows_core::Result<IEnumPins> {
        let cloned = FreeCamEnumPins {
            pins: self.pins.clone(),
            index: Mutex::new(*self.index.lock()),
        };
        inc_objects();
        Ok(cloned.into())
    }
}
