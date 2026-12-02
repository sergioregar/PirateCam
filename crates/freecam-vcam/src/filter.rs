use std::ffi::c_void;
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use freecam_protocol::shm::{SHM_FORMAT_NV12, VCAM_FLAG_FLIP_V, VCAM_FLAG_MIRROR_H};
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_NOTIMPL, E_POINTER, S_OK};
use windows::Win32::Media::IReferenceClock;
use windows::Win32::Media::DirectShow::{
    ALLOCATOR_PROPERTIES, AM_FILTER_MISC_FLAGS_IS_SOURCE, AMPROPERTY_PIN_CATEGORY, FILTER_INFO,
    FILTER_STATE, IAMFilterMiscFlags, IAMFilterMiscFlags_Impl, IAMStreamConfig,
    IAMStreamConfig_Impl, IBaseFilter, IBaseFilter_Impl, IEnumMediaTypes, IEnumPins, IFilterGraph,
    IMediaFilter_Impl, IMediaSample, IMemAllocator, IMemInputPin, IPin, IPin_Impl,
    IQualityControl, IQualityControl_Impl, PIN_DIRECTION, PIN_INFO, PINDIR_OUTPUT, Quality,
    State_Paused, State_Running, State_Stopped, VFW_E_ALREADY_CONNECTED, VFW_E_NOT_CONNECTED,
    VFW_E_TYPE_NOT_ACCEPTED, VIDEO_STREAM_CONFIG_CAPS,
};
use windows::Win32::Media::KernelStreaming::{IKsPropertySet, IKsPropertySet_Impl};
use windows::Win32::Media::MediaFoundation::{
    AM_MEDIA_TYPE, AMPROPSETID_Pin, CLSID_MemoryAllocator, MEDIASUBTYPE_YUY2, PIN_CATEGORY_CAPTURE,
};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemAlloc, CoTaskMemFree, CoUninitialize,
    IPersist_Impl,
};
use windows_core::{GUID, HRESULT, Interface, PCWSTR, PWSTR, implement};

const E_PROP_ID_UNSUPPORTED: HRESULT = HRESULT(0x8007_0490u32 as i32);
const E_PROP_SET_UNSUPPORTED: HRESULT = HRESULT(0x8007_0492u32 as i32);
const KSPROPERTY_SUPPORT_GET: u32 = 1;

use crate::media_type::{
    FreeCamEnumMediaTypes, FreeCamEnumPins, SUPPORTED_FORMATS, VideoFormatSpec,
    alloc_am_media_type, build_am_media_type, build_stream_config_caps, parse_format_spec,
};
use crate::pixel_convert::{
    blit_nv12_to_dib_ex, blit_nv12_to_yuy2, blit_rgba_to_dib_ex, blit_rgba_to_yuy2,
    render_standby_frame_ex, render_standby_frame_yuy2,
};
use crate::safe_com::{SafeIBaseFilter, SafeIPin};
use crate::shm_io::SharedFrameReader;
use crate::{CLSID_FREECAMHD_VCAM, FILTER_FRIENDLY_NAME, dec_objects, inc_objects};

struct FilterSharedState {
    filter_state: FILTER_STATE,
    graph: Option<IFilterGraph>,
    clock: Option<IReferenceClock>,
    name: String,
    pin_connected_to: Option<IPin>,
    mem_input_pin: Option<IMemInputPin>,
    allocator: Option<IMemAllocator>,
    active_format: VideoFormatSpec,
    running_flag: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Default for FilterSharedState {
    fn default() -> Self {
        Self {
            filter_state: State_Stopped,
            graph: None,
            clock: None,
            name: FILTER_FRIENDLY_NAME.to_string(),
            pin_connected_to: None,
            mem_input_pin: None,
            allocator: None,
            active_format: SUPPORTED_FORMATS[0],
            running_flag: Arc::new(AtomicBool::new(false)),
            worker: None,
        }
    }
}

/// Send wrapper for COM pointers transferred to the streaming push thread.
/// DirectShow filters run in MTA or handle COM marshaling via allocator + IMemInputPin.
struct ThreadStreamHandles {
    mem_input: IMemInputPin,
    allocator: IMemAllocator,
    format: VideoFormatSpec,
}

unsafe impl Send for ThreadStreamHandles {}

#[implement(SafeIBaseFilter, IAMFilterMiscFlags)]
pub struct FreeCamFilter {
    state: Arc<Mutex<FilterSharedState>>,
    output_pin: Mutex<Option<IPin>>,
}

impl FreeCamFilter {
    pub fn new() -> Self {
        inc_objects();
        Self {
            state: Arc::new(Mutex::new(FilterSharedState::default())),
            output_pin: Mutex::new(None),
        }
    }

    fn ensure_pin(&self, filter_iface: IBaseFilter) -> IPin {
        let mut guard = self.output_pin.lock();
        if let Some(pin) = guard.as_ref() {
            return pin.clone();
        }
        let safe_pin: SafeIPin = FreeCamOutputPin::new(self.state.clone(), filter_iface).into();
        let pin: IPin = safe_pin.0;
        *guard = Some(pin.clone());
        pin
    }

    fn stop_streaming_thread(state: &Arc<Mutex<FilterSharedState>>) {
        let (handle, allocator) = {
            let mut st = state.lock();
            st.running_flag.store(false, Ordering::SeqCst);
            let h = st.worker.take();
            let alloc = st.allocator.clone();
            (h, alloc)
        };
        if let Some(alloc) = allocator {
            let _ = unsafe { alloc.Decommit() };
        }
        if let Some(h) = handle {
            let _ = h.join();
        }
    }

    fn start_streaming_thread(state: &Arc<Mutex<FilterSharedState>>) -> windows_core::Result<()> {
        let mut st = state.lock();
        if st.worker.is_some() {
            return Ok(());
        }
        let (Some(mem_input), Some(allocator)) =
            (st.mem_input_pin.clone(), st.allocator.clone())
        else {
            return Ok(());
        };
        unsafe { allocator.Commit()? };

        let running = Arc::new(AtomicBool::new(true));
        st.running_flag = running.clone();
        let handles = ThreadStreamHandles {
            mem_input,
            allocator,
            format: st.active_format,
        };

        let worker = std::thread::Builder::new()
            .name("freecam-vcam-push".into())
            .spawn(move || {
                run_push_loop(handles, running);
            })
            .map_err(|_| windows_core::Error::from(E_FAIL))?;

        st.worker = Some(worker);
        Ok(())
    }
}

impl Drop for FreeCamFilter {
    fn drop(&mut self) {
        Self::stop_streaming_thread(&self.state);
        dec_objects();
    }
}

fn run_push_loop(handles: ThreadStreamHandles, running: Arc<AtomicBool>) {
    struct TimerPeriodGuard(u32);
    impl Drop for TimerPeriodGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = windows::Win32::Media::timeEndPeriod(self.0);
            }
        }
    }

    let _timer_guard = unsafe {
        if windows::Win32::Media::timeBeginPeriod(1) == 0 {
            Some(TimerPeriodGuard(1))
        } else {
            None
        }
    };
    let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };

    let spec = handles.format;
    let frame_duration_100ns = spec.avg_time_per_frame();
    let bottom_up = spec.height > 0;
    let out_w = spec.width.unsigned_abs();
    let out_h = spec.height.unsigned_abs();
    let expected_size = spec.sample_size() as usize;

    let mut shm_reader: Option<SharedFrameReader> = SharedFrameReader::try_open();
    // Standby DIB is rendered ONCE and reused while inactive; freed immediately when live!
    let mut cached_standby: Vec<u8> = Vec::new();
    let mut frame_index: u64 = 0;
    let mut last_live_seq: u64 = 0;
    let stream_start = Instant::now();
    let mut last_ts_100ns: i64 = -1;

    while running.load(Ordering::Relaxed) {
        // Periodically retry opening shared memory if Desktop started after OBS/Zoom
        if shm_reader.is_none() && (frame_index % 10 == 0) {
            shm_reader = SharedFrameReader::try_open();
        }

        // Event-driven wakeup:
        // - When Desktop is live, wakes in <0.05ms the instant a new frame lands in SHM
        //   (exact 60fps at 60fps, exact 120fps at 120fps, ZERO polling phase delay, ZERO spin CPU!).
        // - Timeout 40ms/33ms keeps standby & keepalive smooth without starving DirectShow.
        if let Some(ref reader) = shm_reader {
            if frame_index > 0 {
                let active = reader.is_active();
                let timeout_ms = if active { 40 } else { 33 };
                let woke = reader.wait_for_frame(timeout_ms);
                // If an auto-reset event was left signaled from a frame we already pushed,
                // skip re-blitting the same 33 MB 4K buffer and re-wait for the real next frame.
                if woke && active && last_live_seq != 0 && reader.latest_sequence() == last_live_seq {
                    continue;
                }
            }
        } else if frame_index > 0 {
            std::thread::sleep(Duration::from_millis(33));
        }

        if !running.load(Ordering::Relaxed) {
            break;
        }

        let mut sample_opt: Option<IMediaSample> = None;
        let sample = match unsafe { handles.allocator.GetBuffer(&mut sample_opt, None, None, 0) } {
            Ok(()) => match sample_opt {
                Some(s) => s,
                None => continue,
            },
            Err(_) => {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
        };

        let buf_ptr = match unsafe { sample.GetPointer() } {
            Ok(p) if !p.is_null() => p,
            _ => continue,
        };
        let buf_cap = unsafe { sample.GetSize() }.max(0) as usize;
        if buf_cap < expected_size {
            continue;
        }
        let dst_slice = unsafe { std::slice::from_raw_parts_mut(buf_ptr, expected_size) };

        // Zero-copy direct convert straight from Triple-Buffered Shared Memory front slot -> DirectShow buffer!
        let is_yuy2 = spec.subtype == MEDIASUBTYPE_YUY2;
        let vcam_flags = shm_reader.as_ref().map(|r| r.vcam_flags()).unwrap_or(0);
        let mirror_h = (vcam_flags & VCAM_FLAG_MIRROR_H) != 0;
        let flip_v = (vcam_flags & VCAM_FLAG_FLIP_V) != 0;
        let mut drew_live = false;
        if let Some(ref reader) = shm_reader {
            if let Some(true) = reader.visit_front_frame_ex(
                |shm_data, src_w, src_h, src_stride, shm_fmt, seq| {
                    last_live_seq = seq;
                    if shm_fmt == SHM_FORMAT_NV12 {
                        if is_yuy2 {
                            blit_nv12_to_yuy2(
                                shm_data, src_w, src_h, src_stride, dst_slice, out_w, out_h,
                                mirror_h, flip_v,
                            );
                        } else {
                            blit_nv12_to_dib_ex(
                                shm_data, src_w, src_h, src_stride, dst_slice, out_w, out_h,
                                spec.bpp, bottom_up, mirror_h, flip_v,
                            );
                        }
                    } else if is_yuy2 {
                        blit_rgba_to_yuy2(
                            shm_data, src_w, src_h, dst_slice, out_w, out_h, mirror_h, flip_v,
                        );
                    } else {
                        blit_rgba_to_dib_ex(
                            shm_data, src_w, src_h, dst_slice, out_w, out_h, spec.bpp,
                            bottom_up, mirror_h, flip_v,
                        );
                    }
                },
            ) {
                drew_live = true;
                if !cached_standby.is_empty() {
                    cached_standby.clear();
                    cached_standby.shrink_to_fit();
                }
            }
        }

        if !drew_live {
            last_live_seq = 0;
            if cached_standby.len() != expected_size {
                cached_standby.resize(expected_size, 0);
                if is_yuy2 {
                    render_standby_frame_yuy2(&mut cached_standby, out_w, out_h);
                } else {
                    render_standby_frame_ex(&mut cached_standby, out_w, out_h, spec.bpp, bottom_up);
                }
            }
            dst_slice.copy_from_slice(&cached_standby);
        }

        let mut t_start = (stream_start.elapsed().as_nanos() / 100) as i64;
        if t_start <= last_ts_100ns {
            t_start = last_ts_100ns + 1;
        }
        last_ts_100ns = t_start;
        let t_end = t_start + frame_duration_100ns;
        unsafe {
            let _ = sample.SetActualDataLength(expected_size as i32);
            let _ = sample.SetTime(Some(&t_start), Some(&t_end));
            let _ = sample.SetSyncPoint(true);
            let _ = sample.SetPreroll(false);
            let _ = sample.SetDiscontinuity(frame_index == 0);
        }

        if unsafe { handles.mem_input.Receive(&sample) }.is_err() {
            std::thread::sleep(Duration::from_millis(10));
        }
        frame_index = frame_index.wrapping_add(1);
    }

    if com_ok {
        unsafe { CoUninitialize() };
    }
}

impl IPersist_Impl for FreeCamFilter_Impl {
    fn GetClassID(&self) -> windows_core::Result<GUID> {
        Ok(CLSID_FREECAMHD_VCAM)
    }
}

impl IMediaFilter_Impl for FreeCamFilter_Impl {
    fn Stop(&self) -> windows_core::Result<()> {
        FreeCamFilter::stop_streaming_thread(&self.state);
        self.state.lock().filter_state = State_Stopped;
        Ok(())
    }

    fn Pause(&self) -> windows_core::Result<()> {
        self.state.lock().filter_state = State_Paused;
        FreeCamFilter::start_streaming_thread(&self.state)?;
        Ok(())
    }

    fn Run(&self, _tstart: i64) -> windows_core::Result<()> {
        self.state.lock().filter_state = State_Running;
        FreeCamFilter::start_streaming_thread(&self.state)?;
        Ok(())
    }

    fn GetState(&self, _dwmilli_secs_timeout: u32) -> windows_core::Result<FILTER_STATE> {
        Ok(self.state.lock().filter_state)
    }

    fn SetSyncSource(&self, pclock: Option<&IReferenceClock>) -> windows_core::Result<()> {
        self.state.lock().clock = pclock.cloned();
        Ok(())
    }

    fn GetSyncSource(&self) -> windows_core::Result<IReferenceClock> {
        self.state
            .lock()
            .clock
            .clone()
            .ok_or_else(|| windows_core::Error::from(E_FAIL))
    }
}

impl IBaseFilter_Impl for FreeCamFilter_Impl {
    fn EnumPins(&self) -> windows_core::Result<IEnumPins> {
        let filter_iface: IBaseFilter = unsafe { self.cast::<SafeIBaseFilter>()?.0 };
        let pin = self.ensure_pin(filter_iface);
        Ok(FreeCamEnumPins::new(vec![pin]).into())
    }

    fn FindPin(&self, id: &PCWSTR) -> windows_core::Result<IPin> {
        let name = unsafe { id.to_string() }.unwrap_or_default();
        if name == "Capture" || name == "Out" || name == "0" {
            let filter_iface: IBaseFilter = unsafe { self.cast::<SafeIBaseFilter>()?.0 };
            Ok(self.ensure_pin(filter_iface))
        } else {
            Err(E_INVALIDARG.into())
        }
    }

    fn QueryFilterInfo(&self, pinfo: *mut FILTER_INFO) -> windows_core::Result<()> {
        if pinfo.is_null() {
            return Err(E_POINTER.into());
        }
        let st = self.state.lock();
        let mut ach_name = [0u16; 128];
        for (i, ch) in st.name.encode_utf16().take(127).enumerate() {
            ach_name[i] = ch;
        }
        unsafe {
            std::ptr::write(
                pinfo,
                FILTER_INFO {
                    achName: ach_name,
                    pGraph: std::mem::ManuallyDrop::new(st.graph.clone()),
                },
            );
        }
        Ok(())
    }

    fn JoinFilterGraph(
        &self,
        pgraph: Option<&IFilterGraph>,
        pname: &PCWSTR,
    ) -> windows_core::Result<()> {
        if pgraph.is_none() {
            // Filter is being removed from the graph: stop worker and break pin->filter COM cycle!
            FreeCamFilter::stop_streaming_thread(&self.state);
            {
                let mut st = self.state.lock();
                st.graph = None;
                st.pin_connected_to = None;
                st.mem_input_pin = None;
                st.allocator = None;
            }
            *self.output_pin.lock() = None;
            return Ok(());
        }
        let mut st = self.state.lock();
        st.graph = pgraph.cloned();
        if !pname.is_null() {
            if let Ok(s) = unsafe { pname.to_string() } {
                if !s.is_empty() {
                    st.name = s;
                }
            }
        }
        Ok(())
    }

    fn QueryVendorInfo(&self) -> windows_core::Result<PWSTR> {
        let wide: Vec<u16> = "FreeCamHD Project\0".encode_utf16().collect();
        let mem = unsafe { CoTaskMemAlloc(wide.len() * 2) } as *mut u16;
        if mem.is_null() {
            return Err(E_FAIL.into());
        }
        unsafe {
            std::ptr::copy_nonoverlapping(wide.as_ptr(), mem, wide.len());
        }
        Ok(PWSTR(mem))
    }
}

impl IAMFilterMiscFlags_Impl for FreeCamFilter_Impl {
    fn GetMiscFlags(&self) -> u32 {
        AM_FILTER_MISC_FLAGS_IS_SOURCE.0 as u32
    }
}

#[implement(SafeIPin, IAMStreamConfig, IKsPropertySet, IQualityControl)]
struct FreeCamOutputPin {
    state: Arc<Mutex<FilterSharedState>>,
    filter: IBaseFilter,
}

impl FreeCamOutputPin {
    fn new(state: Arc<Mutex<FilterSharedState>>, filter: IBaseFilter) -> Self {
        inc_objects();
        Self { state, filter }
    }
}

impl Drop for FreeCamOutputPin {
    fn drop(&mut self) {
        dec_objects();
    }
}

impl IPin_Impl for FreeCamOutputPin_Impl {
    fn Connect(
        &self,
        preceivepin: Option<&IPin>,
        pmt: *const AM_MEDIA_TYPE,
    ) -> windows_core::Result<()> {
        let Some(recv_pin) = preceivepin else {
            return Err(E_POINTER.into());
        };
        {
            let st = self.state.lock();
            if st.pin_connected_to.is_some() {
                return Err(VFW_E_ALREADY_CONNECTED.into());
            }
        }

        let candidates: Vec<VideoFormatSpec> = if !pmt.is_null() {
            let parsed = parse_format_spec(pmt)
                .ok_or_else(|| windows_core::Error::from(VFW_E_TYPE_NOT_ACCEPTED))?;
            vec![parsed]
        } else {
            let active = self.state.lock().active_format;
            let mut list = vec![active];
            for &f in SUPPORTED_FORMATS {
                if f.width != active.width
                    || f.height != active.height
                    || f.fps != active.fps
                    || f.subtype != active.subtype
                {
                    list.push(f);
                }
            }
            list
        };

        let my_pin: IPin = unsafe { self.cast::<SafeIPin>()?.0 };
        let mut negotiated: Option<VideoFormatSpec> = None;
        for cand in candidates {
            let mt = build_am_media_type(cand)?;
            let res = unsafe { recv_pin.ReceiveConnection(&my_pin, &mt) };
            if !mt.pbFormat.is_null() {
                unsafe { CoTaskMemFree(Some(mt.pbFormat as *const c_void)) };
            }
            if res.is_ok() {
                negotiated = Some(cand);
                break;
            }
        }
        let spec = negotiated.ok_or_else(|| windows_core::Error::from(VFW_E_TYPE_NOT_ACCEPTED))?;

        let mem_input: IMemInputPin = recv_pin.cast()?;
        let allocator = unsafe { mem_input.GetAllocator() }.or_else(|_| {
            // Fallback: create standard DirectShow memory allocator
            use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
            unsafe { CoCreateInstance(&CLSID_MemoryAllocator, None, CLSCTX_INPROC_SERVER) }
        })?;

        let mut req = unsafe { mem_input.GetAllocatorRequirements() }.unwrap_or(ALLOCATOR_PROPERTIES {
            cBuffers: 3,
            cbBuffer: spec.sample_size() as i32,
            cbAlign: 32,
            cbPrefix: 0,
        });
        req.cBuffers = req.cBuffers.max(3);
        req.cbBuffer = req.cbBuffer.max(spec.sample_size() as i32);
        req.cbAlign = req.cbAlign.max(32);
        unsafe {
            let _actual = allocator.SetProperties(&req)?;
            mem_input.NotifyAllocator(&allocator, false)?;
        }

        let mut st = self.state.lock();
        st.active_format = spec;
        st.pin_connected_to = Some(recv_pin.clone());
        st.mem_input_pin = Some(mem_input);
        st.allocator = Some(allocator);
        Ok(())
    }

    fn ReceiveConnection(
        &self,
        _pconnector: Option<&IPin>,
        _pmt: *const AM_MEDIA_TYPE,
    ) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Disconnect(&self) -> windows_core::Result<()> {
        FreeCamFilter::stop_streaming_thread(&self.state);
        let mut st = self.state.lock();
        st.pin_connected_to = None;
        st.mem_input_pin = None;
        st.allocator = None;
        Ok(())
    }

    fn ConnectedTo(&self) -> windows_core::Result<IPin> {
        self.state
            .lock()
            .pin_connected_to
            .clone()
            .ok_or_else(|| windows_core::Error::from(VFW_E_NOT_CONNECTED))
    }

    fn ConnectionMediaType(&self, pmt: *mut AM_MEDIA_TYPE) -> windows_core::Result<()> {
        if pmt.is_null() {
            return Err(E_POINTER.into());
        }
        let st = self.state.lock();
        if st.pin_connected_to.is_none() {
            return Err(VFW_E_NOT_CONNECTED.into());
        }
        let built = build_am_media_type(st.active_format)?;
        unsafe { std::ptr::write(pmt, built) };
        Ok(())
    }

    fn QueryPinInfo(&self, pinfo: *mut PIN_INFO) -> windows_core::Result<()> {
        if pinfo.is_null() {
            return Err(E_POINTER.into());
        }
        let mut ach_name = [0u16; 128];
        for (i, ch) in "Capture".encode_utf16().enumerate() {
            ach_name[i] = ch;
        }
        unsafe {
            std::ptr::write(
                pinfo,
                PIN_INFO {
                    pFilter: std::mem::ManuallyDrop::new(Some(self.filter.clone())),
                    dir: PINDIR_OUTPUT,
                    achName: ach_name,
                },
            );
        }
        Ok(())
    }

    fn QueryDirection(&self) -> windows_core::Result<PIN_DIRECTION> {
        Ok(PINDIR_OUTPUT)
    }

    fn QueryId(&self) -> windows_core::Result<PWSTR> {
        let wide: Vec<u16> = "Capture\0".encode_utf16().collect();
        let mem = unsafe { CoTaskMemAlloc(wide.len() * 2) } as *mut u16;
        if mem.is_null() {
            return Err(E_FAIL.into());
        }
        unsafe { std::ptr::copy_nonoverlapping(wide.as_ptr(), mem, wide.len()) };
        Ok(PWSTR(mem))
    }

    fn QueryAccept(&self, pmt: *const AM_MEDIA_TYPE) -> HRESULT {
        if parse_format_spec(pmt).is_some() {
            S_OK
        } else {
            VFW_E_TYPE_NOT_ACCEPTED
        }
    }

    fn EnumMediaTypes(&self) -> windows_core::Result<IEnumMediaTypes> {
        let pref = self.state.lock().active_format;
        Ok(FreeCamEnumMediaTypes::new(pref).into())
    }

    fn QueryInternalConnections(
        &self,
        _appin: *mut Option<IPin>,
        _npin: *mut u32,
    ) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EndOfStream(&self) -> windows_core::Result<()> {
        Ok(())
    }

    fn BeginFlush(&self) -> windows_core::Result<()> {
        Ok(())
    }

    fn EndFlush(&self) -> windows_core::Result<()> {
        Ok(())
    }

    fn NewSegment(&self, _tstart: i64, _tstop: i64, _drate: f64) -> windows_core::Result<()> {
        Ok(())
    }
}

impl IAMStreamConfig_Impl for FreeCamOutputPin_Impl {
    fn SetFormat(&self, pmt: *const AM_MEDIA_TYPE) -> windows_core::Result<()> {
        let spec = parse_format_spec(pmt).ok_or_else(|| windows_core::Error::from(E_INVALIDARG))?;
        self.state.lock().active_format = spec;
        Ok(())
    }

    fn GetFormat(&self) -> windows_core::Result<*mut AM_MEDIA_TYPE> {
        let spec = self.state.lock().active_format;
        alloc_am_media_type(spec)
    }

    fn GetNumberOfCapabilities(&self, picount: *mut i32, pisize: *mut i32) -> windows_core::Result<()> {
        if picount.is_null() || pisize.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *picount = SUPPORTED_FORMATS.len() as i32;
            *pisize = size_of::<VIDEO_STREAM_CONFIG_CAPS>() as i32;
        }
        Ok(())
    }

    fn GetStreamCaps(
        &self,
        iindex: i32,
        ppmt: *mut *mut AM_MEDIA_TYPE,
        pscc: *mut u8,
    ) -> windows_core::Result<()> {
        if ppmt.is_null() || pscc.is_null() {
            return Err(E_POINTER.into());
        }
        if iindex < 0 || (iindex as usize) >= SUPPORTED_FORMATS.len() {
            return Err(E_INVALIDARG.into());
        }
        let spec = SUPPORTED_FORMATS[iindex as usize];
        let mt_ptr = alloc_am_media_type(spec)?;
        let caps = build_stream_config_caps(spec);
        unsafe {
            *ppmt = mt_ptr;
            std::ptr::write(pscc as *mut VIDEO_STREAM_CONFIG_CAPS, caps);
        }
        Ok(())
    }
}

impl IKsPropertySet_Impl for FreeCamOutputPin_Impl {
    fn Set(
        &self,
        _guidpropset: *const GUID,
        _dwpropid: u32,
        _pinstancedata: *const c_void,
        _cbinstancedata: u32,
        _ppropdata: *const c_void,
        _cbpropdata: u32,
    ) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Get(
        &self,
        guidpropset: *const GUID,
        dwpropid: u32,
        _pinstancedata: *const c_void,
        _cbinstancedata: u32,
        ppropdata: *mut c_void,
        cbpropdata: u32,
        pcbreturned: *mut u32,
    ) -> windows_core::Result<()> {
        if guidpropset.is_null() {
            return Err(E_POINTER.into());
        }
        let set_guid = unsafe { *guidpropset };
        if set_guid != AMPROPSETID_Pin {
            return Err(E_PROP_SET_UNSUPPORTED.into());
        }
        if dwpropid != AMPROPERTY_PIN_CATEGORY.0 as u32 {
            return Err(E_PROP_ID_UNSUPPORTED.into());
        }
        if !pcbreturned.is_null() {
            unsafe { *pcbreturned = size_of::<GUID>() as u32 };
        }
        if ppropdata.is_null() {
            return Ok(());
        }
        if (cbpropdata as usize) < size_of::<GUID>() {
            return Err(E_INVALIDARG.into());
        }
        unsafe {
            std::ptr::write(ppropdata as *mut GUID, PIN_CATEGORY_CAPTURE);
        }
        Ok(())
    }

    fn QuerySupported(
        &self,
        guidpropset: *const GUID,
        dwpropid: u32,
    ) -> windows_core::Result<u32> {
        if guidpropset.is_null() {
            return Err(E_POINTER.into());
        }
        let set_guid = unsafe { *guidpropset };
        if set_guid != AMPROPSETID_Pin {
            return Err(E_PROP_SET_UNSUPPORTED.into());
        }
        if dwpropid != AMPROPERTY_PIN_CATEGORY.0 as u32 {
            return Err(E_PROP_ID_UNSUPPORTED.into());
        }
        Ok(KSPROPERTY_SUPPORT_GET)
    }
}

impl IQualityControl_Impl for FreeCamOutputPin_Impl {
    fn Notify(&self, _pself: Option<&IBaseFilter>, _q: &Quality) -> windows_core::Result<()> {
        Ok(())
    }

    fn SetSink(&self, _piqc: Option<&IQualityControl>) -> windows_core::Result<()> {
        Ok(())
    }
}
