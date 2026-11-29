//! DirectShow COM vtable safety wrappers for `windows` 0.58.
//!
//! Microsoft's `qcap.dll` (`ICaptureGraphBuilder2::RenderStream` / `FindInterface`, used by OBS
//! Studio's `win-dshow.dll`) passes **uninitialized stack pointers** to `IPin::ConnectedTo(&pOther)`
//! and `IMediaFilter::GetSyncSource(&pClock)`, ignores `VFW_E_NOT_CONNECTED`, and dereferences the
//! out-pointer if non-null.
//!
//! `windows` 0.58's auto-generated COM server trampolines do not zero out-pointers on `Err(...)`,
//! which causes an access violation (`0xC0000005`) at `qcap.dll!+0xE132`.
//!
//! `SafeIPin` and `SafeIBaseFilter` wrap `IPin_Vtbl` and `IBaseFilter_Vtbl` and guarantee every
//! out-pointer is initialized to `NULL` before invoking the underlying implementation.

use std::ffi::c_void;

use windows::Win32::Foundation::S_OK;
use windows::Win32::Media::DirectShow::{
    IBaseFilter, IBaseFilter_Impl, IBaseFilter_Vtbl, IMediaFilter_Impl, IPin, IPin_Impl, IPin_Vtbl,
};
use windows_core::{GUID, HRESULT, Interface, PCWSTR, PWSTR};

#[repr(transparent)]
#[derive(Clone, PartialEq, Eq)]
pub struct SafeIPin(pub IPin);

#[repr(transparent)]
#[allow(non_camel_case_types)]
pub struct SafeIPin_Vtbl(pub IPin_Vtbl);

unsafe impl Interface for SafeIPin {
    type Vtable = SafeIPin_Vtbl;
    const IID: GUID = IPin::IID;
}

impl windows_core::RuntimeName for SafeIPin {}

impl SafeIPin_Vtbl {
    pub const fn new<Identity: windows_core::IUnknownImpl + IPin_Impl, const OFFSET: isize>(
    ) -> Self {
        unsafe extern "system" fn safe_connected_to<
            Identity: windows_core::IUnknownImpl + IPin_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            ppin: *mut *mut c_void,
        ) -> HRESULT {
            if !ppin.is_null() {
                unsafe { *ppin = std::ptr::null_mut() };
            }
            let inner = IPin_Vtbl::new::<Identity, OFFSET>();
            unsafe { (inner.ConnectedTo)(this, ppin) }
        }

        unsafe extern "system" fn safe_enum_media_types<
            Identity: windows_core::IUnknownImpl + IPin_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            ppenum: *mut *mut c_void,
        ) -> HRESULT {
            if !ppenum.is_null() {
                unsafe { *ppenum = std::ptr::null_mut() };
            }
            let inner = IPin_Vtbl::new::<Identity, OFFSET>();
            unsafe { (inner.EnumMediaTypes)(this, ppenum) }
        }

        unsafe extern "system" fn safe_query_id<
            Identity: windows_core::IUnknownImpl + IPin_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            id: *mut PWSTR,
        ) -> HRESULT {
            if !id.is_null() {
                unsafe { *id = PWSTR::null() };
            }
            let inner = IPin_Vtbl::new::<Identity, OFFSET>();
            unsafe { (inner.QueryId)(this, id) }
        }

        let mut vtbl = IPin_Vtbl::new::<Identity, OFFSET>();
        vtbl.ConnectedTo = safe_connected_to::<Identity, OFFSET>;
        vtbl.EnumMediaTypes = safe_enum_media_types::<Identity, OFFSET>;
        vtbl.QueryId = safe_query_id::<Identity, OFFSET>;
        Self(vtbl)
    }

    pub fn matches(iid: &GUID) -> bool {
        IPin_Vtbl::matches(iid)
    }
}

#[repr(transparent)]
#[derive(Clone, PartialEq, Eq)]
pub struct SafeIBaseFilter(pub IBaseFilter);

#[repr(transparent)]
#[allow(non_camel_case_types)]
pub struct SafeIBaseFilter_Vtbl(pub IBaseFilter_Vtbl);

unsafe impl Interface for SafeIBaseFilter {
    type Vtable = SafeIBaseFilter_Vtbl;
    const IID: GUID = IBaseFilter::IID;
}

impl windows_core::RuntimeName for SafeIBaseFilter {}

impl SafeIBaseFilter_Vtbl {
    pub const fn new<
        Identity: windows_core::IUnknownImpl + IBaseFilter_Impl + IMediaFilter_Impl,
        const OFFSET: isize,
    >() -> Self {
        unsafe extern "system" fn safe_get_sync_source<
            Identity: windows_core::IUnknownImpl + IBaseFilter_Impl + IMediaFilter_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            pclock: *mut *mut c_void,
        ) -> HRESULT {
            if !pclock.is_null() {
                unsafe { *pclock = std::ptr::null_mut() };
            }
            let inner = IBaseFilter_Vtbl::new::<Identity, OFFSET>();
            let hr = unsafe { (inner.base__.GetSyncSource)(this, pclock) };
            // DirectShow spec: GetSyncSource returns S_OK with *pClock == NULL when no clock is set.
            if hr.is_err() && !pclock.is_null() {
                unsafe { *pclock = std::ptr::null_mut() };
                S_OK
            } else {
                hr
            }
        }

        unsafe extern "system" fn safe_find_pin<
            Identity: windows_core::IUnknownImpl + IBaseFilter_Impl + IMediaFilter_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            id: PCWSTR,
            pppin: *mut *mut c_void,
        ) -> HRESULT {
            if !pppin.is_null() {
                unsafe { *pppin = std::ptr::null_mut() };
            }
            let inner = IBaseFilter_Vtbl::new::<Identity, OFFSET>();
            unsafe { (inner.FindPin)(this, id, pppin) }
        }

        unsafe extern "system" fn safe_enum_pins<
            Identity: windows_core::IUnknownImpl + IBaseFilter_Impl + IMediaFilter_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            ppenum: *mut *mut c_void,
        ) -> HRESULT {
            if !ppenum.is_null() {
                unsafe { *ppenum = std::ptr::null_mut() };
            }
            let inner = IBaseFilter_Vtbl::new::<Identity, OFFSET>();
            unsafe { (inner.EnumPins)(this, ppenum) }
        }

        unsafe extern "system" fn safe_query_vendor_info<
            Identity: windows_core::IUnknownImpl + IBaseFilter_Impl + IMediaFilter_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            pvendorinfo: *mut PWSTR,
        ) -> HRESULT {
            if !pvendorinfo.is_null() {
                unsafe { *pvendorinfo = PWSTR::null() };
            }
            let inner = IBaseFilter_Vtbl::new::<Identity, OFFSET>();
            unsafe { (inner.QueryVendorInfo)(this, pvendorinfo) }
        }

        let mut vtbl = IBaseFilter_Vtbl::new::<Identity, OFFSET>();
        vtbl.base__.GetSyncSource = safe_get_sync_source::<Identity, OFFSET>;
        vtbl.FindPin = safe_find_pin::<Identity, OFFSET>;
        vtbl.EnumPins = safe_enum_pins::<Identity, OFFSET>;
        vtbl.QueryVendorInfo = safe_query_vendor_info::<Identity, OFFSET>;
        Self(vtbl)
    }

    pub fn matches(iid: &GUID) -> bool {
        IBaseFilter_Vtbl::matches(iid)
    }
}
