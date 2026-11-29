//! Lock-free Triple-Buffered Windows Shared Memory writer (`freecam-desktop`)
//! and multi-consumer reader (`freecam-vcam` DirectShow Virtual Camera DLL).
//! Zero flicker, zero contention, multi-reader fanout event wakeup at 60+ fps.

use freecam_protocol::shm::{
    FrameSlotMeta, MAX_SHM_FRAME_BYTES, MAX_SHM_HEIGHT, MAX_SHM_WIDTH, READER_EVENT_PREFIX,
    READER_EVENT_SLOTS, READER_MUTEX_PREFIX, SHARED_EVENT_NAME, SHARED_HEADER_SIZE,
    SHARED_MEM_MAGIC, SHARED_MEM_NAME, SHARED_MEM_TOTAL_SIZE, SHARED_MEM_VERSION, SHM_FORMAT_RGBA8,
    SLOT_COUNT, SLOT_META_SIZE, SLOT_TOTAL_SIZE, SharedMemHeader,
};

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::{Mutex, OnceLock};
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

    use windows::Win32::Foundation::{
        CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_ABANDONED, WAIT_OBJECT_0,
    };
    use windows::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_ALL_ACCESS, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS,
        MapViewOfFile, OpenFileMappingW, PAGE_READWRITE, UnmapViewOfFile,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, CreateMutexW, ReleaseMutex, ResetEvent, SetEvent, WaitForSingleObject,
    };
    use windows_core::PCWSTR;

    static LOCAL_READER_SLOTS: OnceLock<Mutex<[bool; READER_EVENT_SLOTS]>> = OnceLock::new();

    fn local_slots_lock() -> &'static Mutex<[bool; READER_EVENT_SLOTS]> {
        LOCAL_READER_SLOTS.get_or_init(|| Mutex::new([false; READER_EVENT_SLOTS]))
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
                front_slot: 0,
                counter: 0,
            };
            writer.init_header();
            Ok(writer)
        }

        fn signal_all_events(&self) {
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
                (*hdr)._pad0 = 0;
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
            self.counter = self.counter.wrapping_add(1);

            unsafe {
                let base = self.view.Value as *mut u8;
                let meta = base.add(slot_offset) as *mut FrameSlotMeta;
                let dst_pixels = base.add(slot_offset + SLOT_META_SIZE);

                // 1. Write metadata & fill pixels directly into back slot
                (*meta).width = width;
                (*meta).height = height;
                (*meta).stride = width * 4;
                (*meta).format = SHM_FORMAT_RGBA8;
                (*meta).fps_num = fps.max(1);
                (*meta).fps_den = 1;
                (*meta).timestamp_us = timestamp_us;
                (*meta).sequence = self.counter;
                let dst_slice = std::slice::from_raw_parts_mut(dst_pixels, byte_len);
                fill(dst_slice);

                // 2. Release fence, then atomically publish back_slot as new front_slot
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

            self.counter = self.counter.wrapping_add(1);
            unsafe {
                let base = self.view.Value as *mut u8;
                let meta = base.add(slot_offset) as *mut FrameSlotMeta;
                (*meta).width = width;
                (*meta).height = height;
                (*meta).stride = width * 4;
                (*meta).format = SHM_FORMAT_RGBA8;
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
            Some((width, height))
        }

        /// Reads the currently published front slot on the writer side AFTER `SetEvent` has already
        /// woken the Virtual Camera (safe because only this writer modifies slots on the next frame).
        pub fn visit_published_front<F, R>(&self, f: F) -> Option<R>
        where
            F: FnOnce(&[u8], u32, u32) -> R,
        {
            let slot = (self.front_slot as usize) % SLOT_COUNT;
            let slot_offset = SHARED_HEADER_SIZE + (slot as usize) * SLOT_TOTAL_SIZE;
            unsafe {
                let base = self.view.Value as *const u8;
                let meta = base.add(slot_offset) as *const FrameSlotMeta;
                let w = (*meta).width;
                let h = (*meta).height;
                let max_dim = MAX_SHM_WIDTH.max(MAX_SHM_HEIGHT);
                if w == 0 || h == 0 || w > max_dim || h > max_dim {
                    return None;
                }
                let byte_len = (w as usize) * (h as usize) * 4;
                if byte_len > MAX_SHM_FRAME_BYTES {
                    return None;
                }
                let pixels = std::slice::from_raw_parts(base.add(slot_offset + SLOT_META_SIZE), byte_len);
                Some(f(pixels, w, h))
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
        reader_slot: Option<usize>,
        slot_mutex: Option<HANDLE>,
        frame_event: Option<HANDLE>,
    }

    unsafe impl Send for SharedFrameReader {}
    unsafe impl Sync for SharedFrameReader {}

    impl SharedFrameReader {
        pub fn try_open() -> Option<Self> {
            let name_w = wide_null(SHARED_MEM_NAME);
            let handle =
                unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(name_w.as_ptr())) }.ok()?;

            let view =
                unsafe { MapViewOfFile(handle, FILE_MAP_READ, 0, 0, SHARED_MEM_TOTAL_SIZE) };
            if view.Value.is_null() {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return None;
            }
            let (reader_slot, slot_mutex, frame_event) = claim_reader_event_slot();
            Some(Self {
                handle,
                view,
                reader_slot,
                slot_mutex,
                frame_event,
            })
        }

        /// Blocks at 0% CPU until Desktop publishes a fresh frame (typically wakes in <0.05ms!),
        /// or until `timeout_ms` elapses. Returns `true` if woken by a fresh frame signal.
        pub fn wait_for_frame(&self, timeout_ms: u32) -> bool {
            if let Some(ev) = self.frame_event {
                let res = unsafe { WaitForSingleObject(ev, timeout_ms) };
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

        /// Reads the currently published front buffer slot cleanly with zero contention.
        pub fn read_into(&self, out_buf: &mut Vec<u8>) -> Option<(u32, u32, u64, bool)> {
            unsafe {
                let hdr = self.view.Value as *const SharedMemHeader;
                let magic = std::ptr::read_volatile(&(*hdr).magic);
                let version = std::ptr::read_volatile(&(*hdr).version);
                if magic != SHARED_MEM_MAGIC || version != SHARED_MEM_VERSION {
                    return None;
                }

                let active_atomic = &*(&(*hdr).active as *const u32 as *const AtomicU32);
                if active_atomic.load(Ordering::Acquire) == 0 {
                    return Some((0, 0, 0, false));
                }

                let slot_atomic = &*(&(*hdr).front_slot as *const u32 as *const AtomicU32);
                let slot = (slot_atomic.load(Ordering::Acquire) as usize) % SLOT_COUNT;
                fence(Ordering::Acquire);

                let slot_offset = SHARED_HEADER_SIZE + slot * SLOT_TOTAL_SIZE;
                let base = self.view.Value as *const u8;
                let meta = base.add(slot_offset) as *const FrameSlotMeta;

                let w = std::ptr::read_volatile(&(*meta).width);
                let h = std::ptr::read_volatile(&(*meta).height);
                let seq = std::ptr::read_volatile(&(*meta).sequence);
                let max_dim = MAX_SHM_WIDTH.max(MAX_SHM_HEIGHT);
                if w == 0 || h == 0 || w > max_dim || h > max_dim {
                    return None;
                }
                let byte_len = (w as usize) * (h as usize) * 4;
                if byte_len > MAX_SHM_FRAME_BYTES {
                    return None;
                }
                if out_buf.len() != byte_len {
                    out_buf.resize(byte_len, 0);
                }
                let src_pixels = base.add(slot_offset + SLOT_META_SIZE);
                std::ptr::copy_nonoverlapping(src_pixels, out_buf.as_mut_ptr(), byte_len);

                Some((w, h, seq, true))
            }
        }

        /// Zero-copy direct access to the published front buffer slot (no intermediate 8.3 MB copy!).
        /// Returns `Some(true)` if an active live frame was visited, `Some(false)` if explicitly standby,
        /// or `None` if shared memory header is uninitialized.
        pub fn visit_front_frame<F>(&self, f: F) -> Option<bool>
        where
            F: FnOnce(&[u8], u32, u32, u64),
        {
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
                let seq = std::ptr::read_volatile(&(*meta).sequence);
                let max_dim = MAX_SHM_WIDTH.max(MAX_SHM_HEIGHT);
                if w == 0 || h == 0 || w > max_dim || h > max_dim {
                    return None;
                }
                let byte_len = (w as usize) * (h as usize) * 4;
                if byte_len > MAX_SHM_FRAME_BYTES {
                    return None;
                }
                let src_pixels = std::slice::from_raw_parts(base.add(slot_offset + SLOT_META_SIZE), byte_len);
                f(src_pixels, w, h, seq);
                Some(true)
            }
        }
    }

    impl Drop for SharedFrameReader {
        fn drop(&mut self) {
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
    pub fn visit_published_front<F, R>(&self, _: F) -> Option<R>
    where
        F: FnOnce(&[u8], u32, u32) -> R,
    {
        None
    }
    pub fn write_frame(&mut self, _: u32, _: u32, _: &[u8], _: u32, _: u64) -> bool {
        false
    }
    pub fn set_inactive(&mut self) {}
    pub fn set_vcam_flags(&self, _: u32) {}
}
