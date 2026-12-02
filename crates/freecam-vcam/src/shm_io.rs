//! Lock-free Triple-Buffered Windows Shared Memory writer (`freecam-desktop`)
//! and multi-consumer reader (`freecam-vcam` DirectShow Virtual Camera DLL).
//! Zero flicker, zero contention, multi-reader fanout event wakeup at 60+ fps.

use freecam_protocol::shm::{
    FrameSlotMeta, MAX_SHM_FRAME_BYTES, MAX_SHM_HEIGHT, MAX_SHM_WIDTH, READER_EVENT_PREFIX,
    READER_EVENT_SLOTS, READER_MUTEX_PREFIX, SHARED_EVENT_NAME, SHARED_HEADER_SIZE, SHM_CAP_NV12,
    SHARED_MEM_MAGIC, SHARED_MEM_NAME, SHARED_MEM_TOTAL_SIZE, SHARED_MEM_VERSION, SHM_FORMAT_NV12,
    SHM_FORMAT_RGBA8, SLOT_COUNT, SLOT_META_SIZE, SLOT_TOTAL_SIZE, SharedMemHeader,
};

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::{Mutex, OnceLock};
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use windows::Win32::Foundation::{
        CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_ALL_ACCESS, FILE_MAP_READ, FILE_MAP_WRITE,
        MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingW, PAGE_READWRITE,
        UnmapViewOfFile,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, CreateMutexW, ReleaseMutex, ResetEvent, SetEvent, WaitForSingleObject,
    };
    use windows_core::PCWSTR;

    static LOCAL_READER_SLOTS: OnceLock<Mutex<[bool; READER_EVENT_SLOTS]>> = OnceLock::new();

    const READER_HEARTBEAT_TTL_US: u64 = 2_500_000;

    fn local_slots_lock() -> &'static Mutex<[bool; READER_EVENT_SLOTS]> {
        LOCAL_READER_SLOTS.get_or_init(|| Mutex::new([false; READER_EVENT_SLOTS]))
    }

    fn now_micros_shm() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(0)
    }

    fn wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    fn create_or_open_named_event(name: &str) -> Option<HANDLE> {
        let name_w = wide_null(name);
        unsafe { CreateEventW(None, false, false, PCWSTR(name_w.as_ptr())) }.ok()
    }

    fn create_or_open_frame_event() -> Option<HANDLE> {
        create_or_open_named_event(SHARED_EVENT_NAME)
    }

    fn create_all_reader_events() -> [Option<HANDLE>; READER_EVENT_SLOTS] {
        std::array::from_fn(|i| {
            let name = format!("{READER_EVENT_PREFIX}{i}");
            create_or_open_named_event(&name)
        })
    }

    fn create_all_reader_mutexes() -> [Option<HANDLE>; READER_EVENT_SLOTS] {
        std::array::from_fn(|i| {
            let name_w = wide_null(&format!("{READER_MUTEX_PREFIX}{i}"));
            unsafe { CreateMutexW(None, false, PCWSTR(name_w.as_ptr())) }.ok()
        })
    }

    fn claim_reader_event_slot() -> (Option<usize>, Option<HANDLE>, Option<HANDLE>) {
        for i in 0..READER_EVENT_SLOTS {
            // Reserve within this process first so multiple readers on the same thread
            // (e.g. unit tests or multi-pin hosts) never alias the same named OS Mutex.
            {
                let mut guard = local_slots_lock().lock().unwrap_or_else(|e| e.into_inner());
                if guard[i] {
                    continue;
                }
                guard[i] = true;
            }

            let mutex_name = wide_null(&format!("{READER_MUTEX_PREFIX}{i}"));
            let Ok(mtx) = (unsafe { CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr())) })
            else {
                let mut guard = local_slots_lock().lock().unwrap_or_else(|e| e.into_inner());
                guard[i] = false;
                continue;
            };

            let wait = unsafe { WaitForSingleObject(mtx, 0) };
            if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
                let ev_name = format!("{READER_EVENT_PREFIX}{i}");
                if let Some(ev) = create_or_open_named_event(&ev_name) {
                    unsafe {
                        let _ = ResetEvent(ev);
                    }
                    return (Some(i), Some(mtx), Some(ev));
                }
                unsafe {
                    let _ = ReleaseMutex(mtx);
                    let _ = CloseHandle(mtx);
                }
            } else {
                unsafe {
                    let _ = CloseHandle(mtx);
                }
            }

            let mut guard = local_slots_lock().lock().unwrap_or_else(|e| e.into_inner());
            guard[i] = false;
        }

        (None, None, create_or_open_frame_event())
    }

    pub struct SharedFrameWriter {
        handle: HANDLE,
        view: MEMORY_MAPPED_VIEW_ADDRESS,
        frame_event: Option<HANDLE>,
        reader_events: [Option<HANDLE>; READER_EVENT_SLOTS],
        reader_mutexes: [Option<HANDLE>; READER_EVENT_SLOTS],
        cached_reader_mask: u32,
        cached_mutex_mask: u32,
        last_mutex_probe: Instant,
        front_slot: u32,
        counter: u64,
    }

    unsafe impl Send for SharedFrameWriter {}
    unsafe impl Sync for SharedFrameWriter {}

    impl SharedFrameWriter {
        pub fn create_or_open() -> Result<Self, String> {
            let name_w = wide_null(SHARED_MEM_NAME);
            let size_high = ((SHARED_MEM_TOTAL_SIZE as u64) >> 32) as u32;
            let size_low = (SHARED_MEM_TOTAL_SIZE as u64 & 0xFFFF_FFFF) as u32;

            let handle = unsafe {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    None,
                    PAGE_READWRITE,
                    size_high,
                    size_low,
                    PCWSTR(name_w.as_ptr()),
                )
            }
            .map_err(|e| format!("CreateFileMappingW failed: {e}"))?;

            let view =
                unsafe { MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, SHARED_MEM_TOTAL_SIZE) };
            if view.Value.is_null() {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return Err("MapViewOfFile failed".into());
            }

            let writer = Self {
                handle,
                view,
                frame_event: create_or_open_frame_event(),
                reader_events: create_all_reader_events(),
                reader_mutexes: create_all_reader_mutexes(),
                cached_reader_mask: 0,
                cached_mutex_mask: 0,
                last_mutex_probe: Instant::now() - Duration::from_secs(1),
                front_slot: 0,
                counter: 0,
            };
            writer.init_header();
            Ok(writer)
        }

        fn signal_all_events(&self) {
            let mask = self.cached_reader_mask;
            if mask == 0 {
                for ev in self.reader_events.iter().flatten() {
                    unsafe {
                        let _ = SetEvent(*ev);
                    }
                }
                if let Some(ev) = self.frame_event {
                    unsafe {
                        let _ = SetEvent(ev);
                    }
                }
                return;
            }
            for (i, ev_opt) in self.reader_events.iter().enumerate() {
                if (mask & (1u32 << i)) != 0 {
                    if let Some(ev) = ev_opt {
                        unsafe {
                            let _ = SetEvent(*ev);
                        }
                    }
                }
            }
            if (mask & (1u32 << READER_EVENT_SLOTS)) != 0 {
                if let Some(ev) = self.frame_event {
                    unsafe {
                        let _ = SetEvent(ev);
                    }
                }
            }
        }

        fn init_header(&self) {
            unsafe {
                let hdr = self.view.Value as *mut SharedMemHeader;
                (*hdr).magic = SHARED_MEM_MAGIC;
                (*hdr).version = SHARED_MEM_VERSION;
                (*hdr).front_slot = 0;
                (*hdr).active = 0;
                (*hdr).frame_counter = 0;
                (*hdr).vcam_flags = 0;
                (*hdr).reader_slot_mask = 0;
                (*hdr).last_reader_heartbeat_us = 0;
                (*hdr).reader_caps = 0;
                (*hdr)._reserved = [0; 2];
            }
        }

        /// Refreshes and returns `true` if at least one DirectShow reader (OBS/Discord/Zoom/Browser/test)
        /// currently has the Shared Memory open. Allows zero-cost idle gating when no consumer exists.
        pub fn refresh_active_readers(&mut self) -> bool {
            let mut mask = 0u32;

            // 1. In-process readers (e.g. unit tests) share the same OS mutex thread affinity
            if let Ok(local) = local_slots_lock().lock() {
                for (i, &taken) in local.iter().enumerate() {
                    if taken {
                        mask |= 1u32 << i;
                    }
                }
            }

            // 2. Heartbeat-backed reader slots written by compliant vcam readers
            unsafe {
                let hdr = self.view.Value as *const SharedMemHeader;
                let hb_atomic = &*(&(*hdr).last_reader_heartbeat_us as *const u64 as *const AtomicU64);
                let hb = hb_atomic.load(Ordering::Acquire);
                let fresh = hb != 0 && now_micros_shm().saturating_sub(hb) < READER_HEARTBEAT_TTL_US;
                if fresh {
                    let slot_mask_atomic =
                        &*(&(*hdr).reader_slot_mask as *const u32 as *const AtomicU32);
                    mask |= slot_mask_atomic.load(Ordering::Acquire);
                }
            }

            // 3. Probe per-reader OS Mutexes at <= 4 Hz so read-only/sandboxed/older readers are still detected
            if self.last_mutex_probe.elapsed() >= Duration::from_millis(250) {
                self.last_mutex_probe = Instant::now();
                let mut mutex_mask = 0u32;
                let local_snapshot = local_slots_lock()
                    .lock()
                    .map(|g| *g)
                    .unwrap_or([false; READER_EVENT_SLOTS]);
                for (i, mtx_opt) in self.reader_mutexes.iter().enumerate() {
                    if local_snapshot[i] {
                        continue;
                    }
                    if let Some(mtx) = mtx_opt {
                        let wait = unsafe { WaitForSingleObject(*mtx, 0) };
                        if wait == WAIT_TIMEOUT {
                            mutex_mask |= 1u32 << i;
                        } else if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
                            unsafe {
                                let _ = ReleaseMutex(*mtx);
                            }
                        }
                    }
                }
                self.cached_mutex_mask = mutex_mask;
            }
            self.cached_reader_mask = mask | self.cached_mutex_mask;
            self.cached_reader_mask != 0
        }

        pub fn has_active_readers(&mut self) -> bool {
            self.refresh_active_readers()
        }

        /// Returns `true` when all currently connected DirectShow readers advertise `SHM_CAP_NV12`.
        /// Safely returns `false` if an older `freecam_vcam.dll` (RGBA8-only) is connected.
        pub fn readers_support_nv12(&self) -> bool {
            unsafe {
                let hdr = self.view.Value as *const SharedMemHeader;
                let hb_atomic = &*(&(*hdr).last_reader_heartbeat_us as *const u64 as *const AtomicU64);
                let hb = hb_atomic.load(Ordering::Acquire);
                if hb == 0 || now_micros_shm().saturating_sub(hb) >= READER_HEARTBEAT_TTL_US {
                    return false;
                }
                let caps_atomic = &*(&(*hdr).reader_caps as *const u64 as *const AtomicU64);
                if (caps_atomic.load(Ordering::Acquire) & SHM_CAP_NV12) == 0 {
                    return false;
                }
                let slot_mask_atomic =
                    &*(&(*hdr).reader_slot_mask as *const u32 as *const AtomicU32);
                let hdr_slot_mask = slot_mask_atomic.load(Ordering::Acquire);
                let slot_bits = self.cached_reader_mask & ((1u32 << READER_EVENT_SLOTS) - 1);
                // If an OS mutex is held by a process that did NOT advertise via hdr_slot_mask,
                // it may be an older vcam DLL — stay on RGBA8 for 100% compatibility!
                (slot_bits & !hdr_slot_mask) == 0
            }
        }

        /// Stores virtual camera orientation flags (`VCAM_FLAG_MIRROR_H` / `VCAM_FLAG_FLIP_V`).
        pub fn set_vcam_flags(&self, flags: u32) {
            unsafe {
                let hdr = self.view.Value as *const SharedMemHeader;
                let flags_atomic = &*(&(*hdr).vcam_flags as *const u32 as *const AtomicU32);
                flags_atomic.store(flags, Ordering::Release);
            }
        }

        fn publish_slot(
            &mut self,
            back_slot: u32,
            width: u32,
            height: u32,
            stride: u32,
            format: u32,
            fps: u32,
            timestamp_us: u64,
        ) {
            let slot_offset = SHARED_HEADER_SIZE + (back_slot as usize) * SLOT_TOTAL_SIZE;
            self.counter = self.counter.wrapping_add(1);
            unsafe {
                let base = self.view.Value as *mut u8;
                let meta = base.add(slot_offset) as *mut FrameSlotMeta;
                (*meta).width = width;
                (*meta).height = height;
                (*meta).stride = stride;
                (*meta).format = format;
                (*meta).fps_num = fps.max(1);
                (*meta).fps_den = 1;
                (*meta).timestamp_us = timestamp_us;
                (*meta).sequence = self.counter;

                fence(Ordering::Release);
                let hdr = self.view.Value as *mut SharedMemHeader;
                (*hdr).magic = SHARED_MEM_MAGIC;
                (*hdr).version = SHARED_MEM_VERSION;
                let slot_atomic = &*(&(*hdr).front_slot as *const u32 as *const AtomicU32);
                let active_atomic = &*(&(*hdr).active as *const u32 as *const AtomicU32);
                let cnt_atomic = &*(&(*hdr).frame_counter as *const u64 as *const AtomicU64);

                slot_atomic.store(back_slot, Ordering::Release);
                active_atomic.store(1, Ordering::Release);
                cnt_atomic.store(self.counter, Ordering::Release);
            }
            self.front_slot = back_slot;
            self.signal_all_events();
        }

        /// Writes an RGBA8 frame completely into the back buffer slot via `fill`, then atomically
        /// flips `front_slot` so DirectShow readers never observe a partial write or flicker.
        pub fn write_frame_with<F>(
            &mut self,
            width: u32,
            height: u32,
            fps: u32,
            timestamp_us: u64,
            fill: F,
        ) -> bool
        where
            F: FnOnce(&mut [u8]),
        {
            let max_dim = MAX_SHM_WIDTH.max(MAX_SHM_HEIGHT);
            if width == 0 || height == 0 || width > max_dim || height > max_dim {
                return false;
            }
            let byte_len = (width as usize) * (height as usize) * 4;
            if byte_len > MAX_SHM_FRAME_BYTES {
                return false;
            }

            let back_slot = (self.front_slot + 1) % (SLOT_COUNT as u32);
            let slot_offset = SHARED_HEADER_SIZE + (back_slot as usize) * SLOT_TOTAL_SIZE;
            unsafe {
                let base = self.view.Value as *mut u8;
                let dst_pixels = base.add(slot_offset + SLOT_META_SIZE);
                let dst_slice = std::slice::from_raw_parts_mut(dst_pixels, byte_len);
                fill(dst_slice);
            }
            self.publish_slot(
                back_slot,
                width,
                height,
                width * 4,
                SHM_FORMAT_RGBA8,
                fps,
                timestamp_us,
            );
            true
        }

        /// Zero-copy dynamic frame write: exposes the full back-buffer pixel slot (up to 4K RGBA8)
        /// so the video decoder can convert NV12 -> RGBA directly into shared memory with ZERO
        /// intermediate 33 MB buffer copy. Publishes and wakes Virtual Camera only when `fill`
        /// returns `Some((width, height))`.
        pub fn write_frame_dynamic<F>(
            &mut self,
            fps: u32,
            timestamp_us: u64,
            fill: F,
        ) -> Option<(u32, u32)>
        where
            F: FnOnce(&mut [u8]) -> Option<(u32, u32)>,
        {
            let back_slot = (self.front_slot + 1) % (SLOT_COUNT as u32);
            let slot_offset = SHARED_HEADER_SIZE + (back_slot as usize) * SLOT_TOTAL_SIZE;

            let (width, height) = unsafe {
                let base = self.view.Value as *mut u8;
                let dst_pixels = base.add(slot_offset + SLOT_META_SIZE);
                let dst_slice = std::slice::from_raw_parts_mut(dst_pixels, MAX_SHM_FRAME_BYTES);
                fill(dst_slice)?
            };

            let max_dim = MAX_SHM_WIDTH.max(MAX_SHM_HEIGHT);
            if width == 0 || height == 0 || width > max_dim || height > max_dim {
                return None;
            }
            let byte_len = (width as usize) * (height as usize) * 4;
            if byte_len > MAX_SHM_FRAME_BYTES {
                return None;
            }

            self.publish_slot(
                back_slot,
                width,
                height,
                width * 4,
                SHM_FORMAT_RGBA8,
                fps,
                timestamp_us,
            );
            Some((width, height))
        }

        /// Zero-conversion dynamic NV12 frame write: writes tight NV12 (`stride = width`,
        /// `byte_len = width * height * 3 / 2`) straight into SHM without Desktop NV12->RGBA!
        pub fn write_nv12_frame_dynamic<F>(
            &mut self,
            fps: u32,
            timestamp_us: u64,
            fill: F,
        ) -> Option<(u32, u32)>
        where
            F: FnOnce(&mut [u8]) -> Option<(u32, u32)>,
        {
            let back_slot = (self.front_slot + 1) % (SLOT_COUNT as u32);
            let slot_offset = SHARED_HEADER_SIZE + (back_slot as usize) * SLOT_TOTAL_SIZE;

            let (width, height) = unsafe {
                let base = self.view.Value as *mut u8;
                let dst_pixels = base.add(slot_offset + SLOT_META_SIZE);
                let dst_slice = std::slice::from_raw_parts_mut(dst_pixels, MAX_SHM_FRAME_BYTES);
                fill(dst_slice)?
            };

            let max_dim = MAX_SHM_WIDTH.max(MAX_SHM_HEIGHT);
            if width == 0 || height == 0 || width > max_dim || height > max_dim {
                return None;
            }
            let byte_len = (width as usize) * (height as usize) * 3 / 2;
            if byte_len > MAX_SHM_FRAME_BYTES {
                return None;
            }

            self.publish_slot(
                back_slot,
                width,
                height,
                width,
                SHM_FORMAT_NV12,
                fps,
                timestamp_us,
            );
            Some((width, height))
        }

        /// Reads the currently published front slot on the writer side AFTER `SetEvent` has already
        /// woken the Virtual Camera (safe because only this writer modifies slots on the next frame).
        pub fn visit_published_front<F, R>(&self, f: F) -> Option<R>
        where
            F: FnOnce(&[u8], u32, u32) -> R,
        {
            self.visit_published_front_ex(|bytes, w, h, _stride, fmt| {
                if fmt == SHM_FORMAT_RGBA8 {
                    Some(f(bytes, w, h))
                } else {
                    None
                }
            })?
        }

        pub fn visit_published_front_ex<F, R>(&self, f: F) -> Option<R>
        where
            F: FnOnce(&[u8], u32, u32, u32, u32) -> R,
        {
            let slot = (self.front_slot as usize) % SLOT_COUNT;
            let slot_offset = SHARED_HEADER_SIZE + slot * SLOT_TOTAL_SIZE;
            unsafe {
                let base = self.view.Value as *const u8;
                let meta = base.add(slot_offset) as *const FrameSlotMeta;
                let w = (*meta).width;
                let h = (*meta).height;
                let fmt = (*meta).format;
                let max_dim = MAX_SHM_WIDTH.max(MAX_SHM_HEIGHT);
                if w == 0 || h == 0 || w > max_dim || h > max_dim {
                    return None;
                }
                let (stride, byte_len) = if fmt == SHM_FORMAT_NV12 {
                    let s = (*meta).stride.max(w);
                    (s, (s as usize) * (h as usize) * 3 / 2)
                } else {
                    (w * 4, (w as usize) * (h as usize) * 4)
                };
                if byte_len > MAX_SHM_FRAME_BYTES {
                    return None;
                }
                let pixels = std::slice::from_raw_parts(base.add(slot_offset + SLOT_META_SIZE), byte_len);
                Some(f(pixels, w, h, stride, fmt))
            }
        }

        /// Writes an RGBA8 frame slice into the back buffer slot and flips `front_slot`.
        pub fn write_frame(
            &mut self,
            width: u32,
            height: u32,
            rgba: &[u8],
            fps: u32,
            timestamp_us: u64,
        ) -> bool {
            let byte_len = (width as usize) * (height as usize) * 4;
            if rgba.len() < byte_len {
                return false;
            }
            self.write_frame_with(width, height, fps, timestamp_us, |dst| {
                dst.copy_from_slice(&rgba[..byte_len]);
            })
        }

        /// Marks the virtual camera feed as standby/inactive.
        pub fn set_inactive(&mut self) {
            unsafe {
                let hdr = self.view.Value as *mut SharedMemHeader;
                let active_atomic = &*(&(*hdr).active as *const u32 as *const AtomicU32);
                active_atomic.store(0, Ordering::Release);
            }
            self.signal_all_events();
        }
    }

    impl Drop for SharedFrameWriter {
        fn drop(&mut self) {
            self.set_inactive();
            unsafe {
                for ev in self.reader_events.iter().flatten() {
                    let _ = CloseHandle(*ev);
                }
                for mtx in self.reader_mutexes.iter().flatten() {
                    let _ = CloseHandle(*mtx);
                }
                if let Some(ev) = self.frame_event {
                    let _ = CloseHandle(ev);
                }
                let _ = UnmapViewOfFile(self.view);
                let _ = CloseHandle(self.handle);
            }
        }
    }

    pub struct SharedFrameReader {
        handle: HANDLE,
        view: MEMORY_MAPPED_VIEW_ADDRESS,
        can_write_hdr: bool,
        last_heartbeat_us: AtomicU64,
        reader_slot: Option<usize>,
        slot_mutex: Option<HANDLE>,
        frame_event: Option<HANDLE>,
    }

    unsafe impl Send for SharedFrameReader {}
    unsafe impl Sync for SharedFrameReader {}

    impl SharedFrameReader {
        pub fn try_open() -> Option<Self> {
            let name_w = wide_null(SHARED_MEM_NAME);
            let mut can_write_hdr = true;
            let handle = unsafe {
                OpenFileMappingW(FILE_MAP_READ.0 | FILE_MAP_WRITE.0, false, PCWSTR(name_w.as_ptr()))
            }
            .or_else(|_| {
                can_write_hdr = false;
                unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(name_w.as_ptr())) }
            })
            .ok()?;

            let access = if can_write_hdr {
                FILE_MAP_READ | FILE_MAP_WRITE
            } else {
                FILE_MAP_READ
            };
            let view = unsafe { MapViewOfFile(handle, access, 0, 0, SHARED_MEM_TOTAL_SIZE) };
            if view.Value.is_null() {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return None;
            }
            let (reader_slot, slot_mutex, frame_event) = claim_reader_event_slot();
            let reader = Self {
                handle,
                view,
                can_write_hdr,
                last_heartbeat_us: AtomicU64::new(0),
                reader_slot,
                slot_mutex,
                frame_event,
            };
            reader.touch_reader_state(true);
            Some(reader)
        }

        fn touch_reader_state(&self, force: bool) {
            if !self.can_write_hdr {
                return;
            }
            let now = now_micros_shm();
            let prev = self.last_heartbeat_us.load(Ordering::Relaxed);
            if !force && now.saturating_sub(prev) < 100_000 {
                return;
            }
            self.last_heartbeat_us.store(now, Ordering::Relaxed);
            unsafe {
                let hdr = self.view.Value as *const SharedMemHeader;
                let magic = std::ptr::read_volatile(&(*hdr).magic);
                let version = std::ptr::read_volatile(&(*hdr).version);
                if magic != SHARED_MEM_MAGIC || version != SHARED_MEM_VERSION {
                    return;
                }
                let hb_atomic = &*(&(*hdr).last_reader_heartbeat_us as *const u64 as *const AtomicU64);
                let caps_atomic = &*(&(*hdr).reader_caps as *const u64 as *const AtomicU64);
                hb_atomic.store(now, Ordering::Release);
                caps_atomic.fetch_or(SHM_CAP_NV12, Ordering::Release);
                let slot_bit = match self.reader_slot {
                    Some(slot) => 1u32 << slot,
                    None => 1u32 << READER_EVENT_SLOTS,
                };
                let slot_mask_atomic =
                    &*(&(*hdr).reader_slot_mask as *const u32 as *const AtomicU32);
                slot_mask_atomic.fetch_or(slot_bit, Ordering::Release);
            }
        }

        /// Blocks at 0% CPU until Desktop publishes a fresh frame (typically wakes in <0.05ms!),
        /// or until `timeout_ms` elapses. Returns `true` if woken by a fresh frame signal.
        pub fn wait_for_frame(&self, timeout_ms: u32) -> bool {
            self.touch_reader_state(false);
            if let Some(ev) = self.frame_event {
                let res = unsafe { WaitForSingleObject(ev, timeout_ms) };
                self.touch_reader_state(false);
                res == WAIT_OBJECT_0
            } else {
                std::thread::sleep(std::time::Duration::from_millis(timeout_ms as u64));
                false
            }
        }

        /// Quickly checks whether Desktop is currently streaming live frames.
        pub fn is_active(&self) -> bool {
            unsafe {
                let hdr = self.view.Value as *const SharedMemHeader;
                let magic = std::ptr::read_volatile(&(*hdr).magic);
                let version = std::ptr::read_volatile(&(*hdr).version);
                if magic != SHARED_MEM_MAGIC || version != SHARED_MEM_VERSION {
                    return false;
                }
                let active_atomic = &*(&(*hdr).active as *const u32 as *const AtomicU32);
                active_atomic.load(Ordering::Acquire) != 0
            }
        }

        /// Returns the latest published frame counter sequence number.
        pub fn latest_sequence(&self) -> u64 {
            unsafe {
                let hdr = self.view.Value as *const SharedMemHeader;
                let magic = std::ptr::read_volatile(&(*hdr).magic);
                let version = std::ptr::read_volatile(&(*hdr).version);
                if magic != SHARED_MEM_MAGIC || version != SHARED_MEM_VERSION {
                    return 0;
                }
                let cnt_atomic = &*(&(*hdr).frame_counter as *const u64 as *const AtomicU64);
                cnt_atomic.load(Ordering::Acquire)
            }
        }

        /// Loads the virtual camera orientation flags (`VCAM_FLAG_MIRROR_H` / `VCAM_FLAG_FLIP_V`).
        pub fn vcam_flags(&self) -> u32 {
            unsafe {
                let hdr = self.view.Value as *const SharedMemHeader;
                let magic = std::ptr::read_volatile(&(*hdr).magic);
                let version = std::ptr::read_volatile(&(*hdr).version);
                if magic != SHARED_MEM_MAGIC || version != SHARED_MEM_VERSION {
                    return 0;
                }
                let flags_atomic = &*(&(*hdr).vcam_flags as *const u32 as *const AtomicU32);
                flags_atomic.load(Ordering::Acquire)
            }
        }

        /// Reads the currently published front buffer slot cleanly as RGBA8 (converting from NV12 if needed).
        pub fn read_into(&self, out_buf: &mut Vec<u8>) -> Option<(u32, u32, u64, bool)> {
            let mut result: Option<(u32, u32, u64, bool)> = None;
            let visited = self.visit_front_frame_ex(|src, w, h, stride, fmt, seq| {
                let byte_len = (w as usize) * (h as usize) * 4;
                if out_buf.len() != byte_len {
                    out_buf.resize(byte_len, 255);
                }
                if fmt == SHM_FORMAT_NV12 {
                    crate::pixel_convert::nv12_to_rgba_buf(src, w, h, stride, out_buf);
                } else {
                    out_buf.copy_from_slice(&src[..byte_len]);
                }
                result = Some((w, h, seq, true));
            });
            match visited {
                Some(true) => result,
                Some(false) => Some((0, 0, 0, false)),
                None => None,
            }
        }

        /// Zero-copy direct access to the published front buffer slot (no intermediate copy!).
        /// Returns `Some(true)` if an active live frame was visited, `Some(false)` if explicitly standby,
        /// or `None` if shared memory header is uninitialized.
        pub fn visit_front_frame<F>(&self, f: F) -> Option<bool>
        where
            F: FnOnce(&[u8], u32, u32, u64),
        {
            self.visit_front_frame_ex(|src, w, h, _stride, _fmt, seq| {
                f(src, w, h, seq);
            })
        }

        pub fn visit_front_frame_ex<F>(&self, f: F) -> Option<bool>
        where
            F: FnOnce(&[u8], u32, u32, u32, u32, u64),
        {
            self.touch_reader_state(false);
            unsafe {
                let hdr = self.view.Value as *const SharedMemHeader;
                let magic = std::ptr::read_volatile(&(*hdr).magic);
                let version = std::ptr::read_volatile(&(*hdr).version);
                if magic != SHARED_MEM_MAGIC || version != SHARED_MEM_VERSION {
                    return None;
                }

                let active_atomic = &*(&(*hdr).active as *const u32 as *const AtomicU32);
                if active_atomic.load(Ordering::Acquire) == 0 {
                    return Some(false);
                }

                let slot_atomic = &*(&(*hdr).front_slot as *const u32 as *const AtomicU32);
                let slot = (slot_atomic.load(Ordering::Acquire) as usize) % SLOT_COUNT;
                fence(Ordering::Acquire);

                let slot_offset = SHARED_HEADER_SIZE + slot * SLOT_TOTAL_SIZE;
                let base = self.view.Value as *const u8;
                let meta = base.add(slot_offset) as *const FrameSlotMeta;

                let w = std::ptr::read_volatile(&(*meta).width);
                let h = std::ptr::read_volatile(&(*meta).height);
                let fmt = std::ptr::read_volatile(&(*meta).format);
                let seq = std::ptr::read_volatile(&(*meta).sequence);
                let max_dim = MAX_SHM_WIDTH.max(MAX_SHM_HEIGHT);
                if w == 0 || h == 0 || w > max_dim || h > max_dim {
                    return None;
                }
                let (stride, byte_len) = if fmt == SHM_FORMAT_NV12 {
                    let s = std::ptr::read_volatile(&(*meta).stride).max(w);
                    (s, (s as usize) * (h as usize) * 3 / 2)
                } else {
                    (w * 4, (w as usize) * (h as usize) * 4)
                };
                if byte_len > MAX_SHM_FRAME_BYTES {
                    return None;
                }
                let src_pixels = std::slice::from_raw_parts(base.add(slot_offset + SLOT_META_SIZE), byte_len);
                f(src_pixels, w, h, stride, fmt, seq);
                Some(true)
            }
        }
    }

    impl Drop for SharedFrameReader {
        fn drop(&mut self) {
            if self.can_write_hdr {
                unsafe {
                    let hdr = self.view.Value as *const SharedMemHeader;
                    let magic = std::ptr::read_volatile(&(*hdr).magic);
                    let version = std::ptr::read_volatile(&(*hdr).version);
                    if magic == SHARED_MEM_MAGIC && version == SHARED_MEM_VERSION {
                        let slot_mask_atomic =
                            &*(&(*hdr).reader_slot_mask as *const u32 as *const AtomicU32);
                        let bit = match self.reader_slot {
                            Some(slot) => 1u32 << slot,
                            None => 1u32 << READER_EVENT_SLOTS,
                        };
                        slot_mask_atomic.fetch_and(!bit, Ordering::Release);
                    }
                }
            }
            unsafe {
                if let Some(ev) = self.frame_event {
                    let _ = CloseHandle(ev);
                }
                if let Some(mtx) = self.slot_mutex {
                    let _ = ReleaseMutex(mtx);
                    let _ = CloseHandle(mtx);
                }
                let _ = UnmapViewOfFile(self.view);
                let _ = CloseHandle(self.handle);
            }
            if let Some(slot) = self.reader_slot {
                let mut guard = local_slots_lock().lock().unwrap_or_else(|e| e.into_inner());
                guard[slot] = false;
            }
        }
    }
}

#[cfg(windows)]
pub use win_impl::{SharedFrameReader, SharedFrameWriter};

#[cfg(not(windows))]
pub struct SharedFrameWriter;

#[cfg(not(windows))]
impl SharedFrameWriter {
    pub fn create_or_open() -> Result<Self, String> {
        Err("Windows Shared Memory VCam is only supported on Windows".into())
    }
    pub fn has_active_readers(&mut self) -> bool {
        false
    }
    pub fn readers_support_nv12(&self) -> bool {
        false
    }
    pub fn write_frame_with<F>(&mut self, _: u32, _: u32, _: u32, _: u64, _: F) -> bool
    where
        F: FnOnce(&mut [u8]),
    {
        false
    }
    pub fn write_frame_dynamic<F>(&mut self, _: u32, _: u64, _: F) -> Option<(u32, u32)>
    where
        F: FnOnce(&mut [u8]) -> Option<(u32, u32)>,
    {
        None
    }
    pub fn write_nv12_frame_dynamic<F>(&mut self, _: u32, _: u64, _: F) -> Option<(u32, u32)>
    where
        F: FnOnce(&mut [u8]) -> Option<(u32, u32)>,
    {
        None
    }
    pub fn visit_published_front<F, R>(&self, _: F) -> Option<R>
    where
        F: FnOnce(&[u8], u32, u32) -> R,
    {
        None
    }
    pub fn visit_published_front_ex<F, R>(&self, _: F) -> Option<R>
    where
        F: FnOnce(&[u8], u32, u32, u32, u32) -> R,
    {
        None
    }
    pub fn write_frame(&mut self, _: u32, _: u32, _: &[u8], _: u32, _: u64) -> bool {
        false
    }
    pub fn set_inactive(&mut self) {}
    pub fn set_vcam_flags(&self, _: u32) {}
}
