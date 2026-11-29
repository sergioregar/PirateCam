use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::Ordering;

use windows::Win32::Foundation::{E_FAIL, HMODULE};
use windows::Win32::Media::DirectShow::{
    IFilterMapper2, MERIT_DO_NOT_USE, REGFILTER2, REGFILTER2_0, REGFILTERPINS2, REGPINTYPES,
};
use windows::Win32::Media::MediaFoundation::{
    CLSID_FilterMapper2, CLSID_VideoInputDeviceCategory, MEDIASUBTYPE_RGB24, MEDIASUBTYPE_RGB32,
    MEDIASUBTYPE_YUY2, MEDIATYPE_Video, PIN_CATEGORY_CAPTURE,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW,
};
use windows_core::{GUID, PCWSTR};

use crate::{CLSID_FREECAMHD_VCAM, DLL_MODULE, FILTER_FRIENDLY_NAME};

const LEGACY_FRIENDLY_NAMES: &[&str] = &[
    "FreeCamHD Virtual Camera",
    "PirateCam Virtual Camera",
];

fn cleanup_filter_instances(mapper: &IFilterMapper2) {
    let vcat_str = format_guid_braced(&CLSID_VideoInputDeviceCategory);
    for name in LEGACY_FRIENDLY_NAMES
        .iter()
        .copied()
        .chain(std::iter::once(FILTER_FRIENDLY_NAME))
    {
        let name_w = wide_null(name);
        let _ = unsafe {
            mapper.UnregisterFilter(
                &CLSID_VideoInputDeviceCategory,
                PCWSTR(name_w.as_ptr()),
                &CLSID_FREECAMHD_VCAM,
            )
        };
        let inst_key = wide_null(&format!("CLSID\\{vcat_str}\\Instance\\{name}"));
        let _ = unsafe { RegDeleteTreeW(HKEY_CLASSES_ROOT, PCWSTR(inst_key.as_ptr())) };
    }
}

fn wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn format_guid_braced(g: &GUID) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7]
    )
}

fn current_dll_path() -> windows_core::Result<String> {
    let raw = DLL_MODULE.load(Ordering::SeqCst);
    let hmod = HMODULE(raw as *mut _);
    let mut buf = [0u16; 1024];
    let len = unsafe { GetModuleFileNameW(hmod, &mut buf) } as usize;
    if len == 0 {
        return Err(E_FAIL.into());
    }
    Ok(String::from_utf16_lossy(&buf[..len]))
}

fn set_reg_sz(root: HKEY, subkey: &str, value_name: Option<&str>, data: &str) -> windows_core::Result<()> {
    let subkey_w = wide_null(subkey);
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
    };
    if status.is_err() {
        return Err(windows_core::Error::from(status));
    }

    let val_name_w = value_name.map(wide_null);
    let val_name_ptr = match &val_name_w {
        Some(v) => PCWSTR(v.as_ptr()),
        None => PCWSTR::null(),
    };
    let data_w = wide_null(data);
    let data_bytes = unsafe {
        std::slice::from_raw_parts(data_w.as_ptr() as *const u8, data_w.len() * 2)
    };
    let set_status = unsafe { RegSetValueExW(hkey, val_name_ptr, 0, REG_SZ, Some(data_bytes)) };
    unsafe { let _ = RegCloseKey(hkey); }
    if set_status.is_err() {
        return Err(windows_core::Error::from(set_status));
    }
    Ok(())
}

pub fn register_server() -> windows_core::Result<()> {
    let clsid_str = format_guid_braced(&CLSID_FREECAMHD_VCAM);
    let dll_path = current_dll_path()?;

    let clsid_key = format!("CLSID\\{clsid_str}");
    let inproc_key = format!("CLSID\\{clsid_str}\\InprocServer32");

    set_reg_sz(HKEY_CLASSES_ROOT, &clsid_key, None, FILTER_FRIENDLY_NAME)?;
    set_reg_sz(HKEY_CLASSES_ROOT, &inproc_key, None, &dll_path)?;
    set_reg_sz(HKEY_CLASSES_ROOT, &inproc_key, Some("ThreadingModel"), "Both")?;

    let com_inited = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
    let reg_result = (|| -> windows_core::Result<()> {
        let mapper: IFilterMapper2 =
            unsafe { CoCreateInstance(&CLSID_FilterMapper2, None, CLSCTX_INPROC_SERVER)? };

        let pin_types = [
            REGPINTYPES {
                clsMajorType: &MEDIATYPE_Video,
                clsMinorType: &MEDIASUBTYPE_YUY2,
            },
            REGPINTYPES {
                clsMajorType: &MEDIATYPE_Video,
                clsMinorType: &MEDIASUBTYPE_RGB32,
            },
            REGPINTYPES {
                clsMajorType: &MEDIATYPE_Video,
                clsMinorType: &MEDIASUBTYPE_RGB24,
            },
        ];

        let pin_desc = REGFILTERPINS2 {
            dwFlags: 0x0000_0008, // REG_PINFLAG_B_OUTPUT
            cInstances: 1,
            nMediaTypes: pin_types.len() as u32,
            lpMediaType: pin_types.as_ptr(),
            nMediums: 0,
            lpMedium: std::ptr::null(),
            clsPinCategory: &PIN_CATEGORY_CAPTURE,
        };

        let rf2 = REGFILTER2 {
            dwVersion: 2,
            dwMerit: MERIT_DO_NOT_USE.0 as u32,
            Anonymous: REGFILTER2_0 {
                Anonymous2: windows::Win32::Media::DirectShow::REGFILTER2_0_1 {
                    cPins2: 1,
                    rgPins2: &pin_desc,
                },
            },
        };

        let name_w = wide_null(FILTER_FRIENDLY_NAME);
        cleanup_filter_instances(&mapper);
        let mut moniker = None;
        unsafe {
            mapper.RegisterFilter(
                &CLSID_FREECAMHD_VCAM,
                PCWSTR(name_w.as_ptr()),
                Some(&mut moniker),
                &CLSID_VideoInputDeviceCategory,
                PCWSTR(name_w.as_ptr()),
                &rf2,
            )?;
        }
        let vcat_str = format_guid_braced(&CLSID_VideoInputDeviceCategory);
        let inst_key = format!("CLSID\\{vcat_str}\\Instance\\{FILTER_FRIENDLY_NAME}");
        let _ = set_reg_sz(HKEY_CLASSES_ROOT, &inst_key, Some("DevicePath"), "piratecam:vcam:0");
        Ok(())
    })();

    if com_inited {
        unsafe { CoUninitialize() };
    }
    reg_result
}

pub fn unregister_server() -> windows_core::Result<()> {
    let com_inited = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
    if let Ok(mapper) = unsafe {
        CoCreateInstance::<_, IFilterMapper2>(&CLSID_FilterMapper2, None, CLSCTX_INPROC_SERVER)
    } {
        cleanup_filter_instances(&mapper);
    }
    if com_inited {
        unsafe { CoUninitialize() };
    }

    let clsid_str = format_guid_braced(&CLSID_FREECAMHD_VCAM);
    let clsid_key = wide_null(&format!("CLSID\\{clsid_str}"));
    let _ = unsafe { RegDeleteTreeW(HKEY_CLASSES_ROOT, PCWSTR(clsid_key.as_ptr())) };
    Ok(())
}
