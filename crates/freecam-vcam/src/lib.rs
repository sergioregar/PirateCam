//! FreeCamHD DirectShow Virtual Camera COM Filter (`freecam_vcam.dll`)
//! and Shared Memory IPC bridge (`shm_io`).

pub mod pixel_convert;
pub mod shm_io;

#[cfg(windows)]
pub mod filter;
#[cfg(windows)]
pub mod media_type;
#[cfg(windows)]
pub mod registration;
#[cfg(windows)]
pub mod safe_com;

#[cfg(windows)]
pub use com_exports::*;

#[cfg(windows)]
mod com_exports {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};

    use windows::Win32::Foundation::{
        BOOL, CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_INVALIDARG, HINSTANCE, S_FALSE,
        S_OK, TRUE,
    };
    use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
    use windows::Win32::System::LibraryLoader::DisableThreadLibraryCalls;
    use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
    use windows_core::{GUID, HRESULT, IUnknown, Interface, implement};

    use crate::filter::FreeCamFilter;
    use crate::registration;

    /// CLSID for PirateCam DirectShow Source Filter:
    /// `{F4EEC44D-81A2-4C9B-B771-465245454341}`
    pub const CLSID_FREECAMHD_VCAM: GUID = GUID::from_u128(0xf4ee_c44d_81a2_4c9b_b771_4652_4545_4341);

    pub const FILTER_FRIENDLY_NAME: &str = "PirateCam";

    pub(crate) static DLL_MODULE: AtomicIsize = AtomicIsize::new(0);
    pub(crate) static ACTIVE_OBJECTS: AtomicU32 = AtomicU32::new(0);

    pub(crate) fn inc_objects() {
        ACTIVE_OBJECTS.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn dec_objects() {
        ACTIVE_OBJECTS.fetch_sub(1, Ordering::Relaxed);
    }

    #[implement(IClassFactory)]
    struct FreeCamClassFactory;

    impl FreeCamClassFactory {
        fn new() -> Self {
            inc_objects();
            Self
        }
    }

    impl Drop for FreeCamClassFactory {
        fn drop(&mut self) {
            dec_objects();
        }
    }

    impl IClassFactory_Impl for FreeCamClassFactory_Impl {
        fn CreateInstance(
            &self,
            punkouter: Option<&IUnknown>,
            riid: *const GUID,
            ppvobject: *mut *mut c_void,
        ) -> windows_core::Result<()> {
            if ppvobject.is_null() || riid.is_null() {
                return Err(E_INVALIDARG.into());
            }
            unsafe { *ppvobject = std::ptr::null_mut() };
            if punkouter.is_some() {
                return Err(CLASS_E_NOAGGREGATION.into());
            }
            let filter: IUnknown = FreeCamFilter::new().into();
            unsafe { filter.query(riid, ppvobject).ok() }
        }

        fn LockServer(&self, flock: BOOL) -> windows_core::Result<()> {
            if flock.as_bool() {
                inc_objects();
            } else {
                dec_objects();
            }
            Ok(())
        }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn DllMain(
        hinst: HINSTANCE,
        reason: u32,
        _reserved: *mut c_void,
    ) -> BOOL {
        if reason == DLL_PROCESS_ATTACH {
            DLL_MODULE.store(hinst.0 as isize, Ordering::SeqCst);
            let _ = unsafe { DisableThreadLibraryCalls(hinst) };
        }
        TRUE
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn DllGetClassObject(
        rclsid: *const GUID,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT {
        if rclsid.is_null() || riid.is_null() || ppv.is_null() {
            return E_INVALIDARG;
        }
        unsafe { *ppv = std::ptr::null_mut() };
        let clsid = unsafe { *rclsid };
        if clsid != CLSID_FREECAMHD_VCAM {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: IUnknown = FreeCamClassFactory::new().into();
        unsafe { factory.query(riid, ppv) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn DllCanUnloadNow() -> HRESULT {
        if ACTIVE_OBJECTS.load(Ordering::SeqCst) == 0 {
            S_OK
        } else {
            S_FALSE
        }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn DllRegisterServer() -> HRESULT {
        match registration::register_server() {
            Ok(()) => S_OK,
            Err(e) => e.code(),
        }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn DllUnregisterServer() -> HRESULT {
        match registration::unregister_server() {
            Ok(()) => S_OK,
            Err(e) => e.code(),
        }
    }
}
