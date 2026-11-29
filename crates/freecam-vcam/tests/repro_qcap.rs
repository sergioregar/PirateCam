#[cfg(windows)]
#[test]
fn repro_obs_full_dshow_sequence_and_null_out_ptrs() {
    use freecam_vcam::safe_com::SafeIBaseFilter;
    use windows::Win32::Media::DirectShow::{
        IAMStreamConfig, IBaseFilter, ICaptureGraphBuilder2, IFilterGraph2, IGraphBuilder,
        IMediaControl, IPin, VIDEO_STREAM_CONFIG_CAPS,
    };
    use windows::Win32::Media::MediaFoundation::{
        AM_MEDIA_TYPE, CLSID_CaptureGraphBuilder2, CLSID_FilterGraph, MEDIATYPE_Audio,
        MEDIATYPE_Video, PIN_CATEGORY_CAPTURE,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize,
    };
    use windows_core::{Interface, w};

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);

        let safe_filter: SafeIBaseFilter = freecam_vcam::filter::FreeCamFilter::new().into();
        let source: IBaseFilter = safe_filter.0;

        // 1. Regression test for qcap.dll!+0xE132 OBS crash:
        //    Pass NON-NULL stack garbage into IPin::ConnectedTo and IMediaFilter::GetSyncSource
        //    and assert BOTH write NULL into the out-pointer!
        {
            let mut garbage_clock = 0xDEAD_BEEF_CAFE_BABEu64 as *mut std::ffi::c_void;
            let hr_clk = (Interface::vtable(&source).base__.GetSyncSource)(
                source.as_raw(),
                &mut garbage_clock,
            );
            assert!(hr_clk.is_ok(), "GetSyncSource must return S_OK when no clock");
            assert!(
                garbage_clock.is_null(),
                "GetSyncSource MUST zero *ppClock (got {garbage_clock:?})"
            );

            let ep = source.EnumPins().unwrap();
            let mut pins = [None];
            let mut fetched = 0u32;
            ep.Next(&mut pins, Some(&mut fetched)).ok().unwrap();
            let pin: IPin = pins[0].take().unwrap();

            let mut garbage_pin = 0xDEAD_BEEF_CAFE_BABEu64 as *mut std::ffi::c_void;
            let hr_conn =
                (Interface::vtable(&pin).ConnectedTo)(pin.as_raw(), &mut garbage_pin);
            assert!(hr_conn.is_err(), "Unconnected pin must return VFW_E_NOT_CONNECTED");
            assert!(
                garbage_pin.is_null(),
                "ConnectedTo MUST zero *ppPin on error to prevent qcap.dll!+0xE132 crash (got {garbage_pin:?})"
            );
        }

        // 2. Full OBS lifecycle: AddFilter -> FindInterface(IAMStreamConfig) -> SetFormat ->
        //    RenderStream(Video) -> RenderStream(Audio) -> Run -> Stop -> Disconnect ->
        //    SetFormat(720p60) -> RenderStream #2 -> Run -> Stop -> RemoveFilter!
        let graph: IGraphBuilder =
            CoCreateInstance(&CLSID_FilterGraph, None, CLSCTX_INPROC_SERVER).unwrap();
        let builder: ICaptureGraphBuilder2 =
            CoCreateInstance(&CLSID_CaptureGraphBuilder2, None, CLSCTX_INPROC_SERVER).unwrap();
        builder.SetFiltergraph(&graph).unwrap();

        let fg2: IFilterGraph2 = graph.cast().unwrap();
        fg2.AddFilter(&source, w!("FreeCamHD Virtual Camera")).unwrap();

        let mut cfg_ptr = std::ptr::null_mut();
        builder
            .FindInterface(
                Some(&PIN_CATEGORY_CAPTURE),
                Some(&MEDIATYPE_Video),
                &source,
                &IAMStreamConfig::IID,
                &mut cfg_ptr,
            )
            .expect("FindInterface IAMStreamConfig");
        let cfg: IAMStreamConfig = IAMStreamConfig::from_raw(cfg_ptr);

        let mut count = 0i32;
        let mut size = 0i32;
        cfg.GetNumberOfCapabilities(&mut count, &mut size).unwrap();
        assert!(count >= 5);

        for i in 0..count {
            let mut pmt: *mut AM_MEDIA_TYPE = std::ptr::null_mut();
            let mut scc = VIDEO_STREAM_CONFIG_CAPS::default();
            cfg.GetStreamCaps(i, &mut pmt, &mut scc as *mut _ as *mut u8).unwrap();
            assert_eq!(
                scc.MinOutputSize.cx, scc.MaxOutputSize.cx,
                "OBS AddCap requires exact MinOutputSize == MaxOutputSize for cap #{i}"
            );
            assert_eq!(
                scc.MinOutputSize.cy, scc.MaxOutputSize.cy,
                "OBS AddCap requires exact MinOutputSize == MaxOutputSize for cap #{i}"
            );
            if i == 0 {
                assert_eq!(
                    (*pmt).subtype,
                    windows::Win32::Media::MediaFoundation::MEDIASUBTYPE_YUY2,
                    "Primary cap should advertise top-down YUY2 for OBS/Discord"
                );
                cfg.SetFormat(pmt).expect("SetFormat cap 0");
            }
            if !pmt.is_null() {
                if !(*pmt).pbFormat.is_null() {
                    CoTaskMemFree(Some((*pmt).pbFormat as *const _));
                }
                CoTaskMemFree(Some(pmt as *const _));
            }
        }

        let clsid_null_renderer =
            windows_core::GUID::from_u128(0xc1f4_00a4_3f08_11d3_9f0b_006008039e37);
        let sink: IBaseFilter =
            CoCreateInstance(&clsid_null_renderer, None, CLSCTX_INPROC_SERVER).unwrap();
        fg2.AddFilter(&sink, w!("Null Renderer")).unwrap();

        builder
            .RenderStream(
                Some(&PIN_CATEGORY_CAPTURE),
                &MEDIATYPE_Video,
                &source,
                None,
                &sink,
            )
            .expect("RenderStream #1 must succeed");

        // Audio probe on video-only filter must fail cleanly without crashing!
        let _ = builder.RenderStream(
            Some(&PIN_CATEGORY_CAPTURE),
            &MEDIATYPE_Audio,
            &source,
            None,
            None,
        );

        let ctrl: IMediaControl = graph.cast().unwrap();
        ctrl.Run().expect("Run 1");
        std::thread::sleep(std::time::Duration::from_millis(120));
        ctrl.Stop().expect("Stop 1");

        // OBS DisconnectFilters disconnects BOTH source & sink pins (and any intermediate filters)
        for flt in [&source, &sink] {
            let ep = flt.EnumPins().unwrap();
            let mut pins = [None];
            let mut fetched = 0u32;
            while ep.Next(&mut pins, Some(&mut fetched)).is_ok() && fetched == 1 {
                if let Some(p) = pins[0].take() {
                    if let Ok(other) = p.ConnectedTo() {
                        let _ = graph.Disconnect(&other);
                        let _ = graph.Disconnect(&p);
                    }
                }
            }
        }

        let mut pmt3: *mut AM_MEDIA_TYPE = std::ptr::null_mut();
        let mut scc3 = VIDEO_STREAM_CONFIG_CAPS::default();
        cfg.GetStreamCaps(3, &mut pmt3, &mut scc3 as *mut _ as *mut u8).unwrap();
        cfg.SetFormat(pmt3).unwrap();
        CoTaskMemFree(Some((*pmt3).pbFormat as *const _));
        CoTaskMemFree(Some(pmt3 as *const _));

        builder
            .RenderStream(
                Some(&PIN_CATEGORY_CAPTURE),
                &MEDIATYPE_Video,
                &source,
                None,
                &sink,
            )
            .expect("RenderStream #2 (OBS reconfigure) must succeed!");

        ctrl.Run().expect("Run 2");
        std::thread::sleep(std::time::Duration::from_millis(120));
        ctrl.Stop().expect("Stop 2");

        fg2.RemoveFilter(&source).expect("RemoveFilter must succeed");
        drop(cfg);
        drop(source);

        CoUninitialize();
    }
}
