#[cfg(windows)]
#[test]
fn shm_writer_reader_and_com_class_factory_roundtrip() {
    use freecam_vcam::shm_io::{SharedFrameReader, SharedFrameWriter};
    use windows::Win32::Media::DirectShow::{
        AM_FILTER_MISC_FLAGS_IS_SOURCE, AMPROPERTY_PIN_CATEGORY, IAMFilterMiscFlags,
        IAMStreamConfig, IBaseFilter,
    };
    use windows::Win32::Media::KernelStreaming::IKsPropertySet;
    use windows::Win32::Media::MediaFoundation::{AMPROPSETID_Pin, PIN_CATEGORY_CAPTURE};
    use windows::Win32::System::Com::IClassFactory;
    use windows_core::{GUID, Interface};

    // 1. Verify lock-free Seqlock Shared Memory Writer -> Reader
    let mut writer = SharedFrameWriter::create_or_open().expect("create shm writer");
    let reader = SharedFrameReader::try_open().expect("open shm reader");

    let w = 64u32;
    let h = 36u32;
    let mut frame = vec![0u8; (w * h * 4) as usize];
    for (i, px) in frame.chunks_exact_mut(4).enumerate() {
        px[0] = (i % 255) as u8;
        px[1] = 180;
        px[2] = 255;
        px[3] = 255;
    }
    assert!(writer.write_frame(w, h, &frame, 60, 12345));

    let mut read_buf = Vec::new();
    let (rw, rh, _seq, active) = reader.read_into(&mut read_buf).expect("read shm frame");
    assert!(active);
    assert_eq!((rw, rh), (w, h));
    assert_eq!(read_buf, frame);

    // 1b. Verify 8-slot Multi-Consumer Event Fanout & 3-Slot Triple-Buffer Wrap-Around
    let reader_a = SharedFrameReader::try_open().expect("open shm reader A");
    let reader_b = SharedFrameReader::try_open().expect("open shm reader B");
    let reader_c = SharedFrameReader::try_open().expect("open shm reader C");

    let mut frame_seq = Vec::with_capacity(6);
    for step in 0u8..6u8 {
        let mut pat = vec![0u8; (w * h * 4) as usize];
        for px in pat.chunks_exact_mut(4) {
            px[0] = step.wrapping_mul(37).wrapping_add(1);
            px[1] = 200u8.wrapping_sub(step);
            px[2] = 99;
            px[3] = 255;
        }
        assert!(writer.write_frame(w, h, &pat, 60, 20000 + u64::from(step)));
        assert!(reader.wait_for_frame(500), "primary reader should wake on step {step}");
        assert!(reader_a.wait_for_frame(500), "reader A should wake on step {step}");
        assert!(reader_b.wait_for_frame(500), "reader B should wake on step {step}");
        assert!(reader_c.wait_for_frame(500), "reader C should wake on step {step}");

        let (wa, ha, seq_a, act_a) = reader_a.read_into(&mut read_buf).expect("read A");
        assert!(act_a && (wa, ha) == (w, h));
        assert_eq!(read_buf, pat);

        let (_wb, _hb, seq_b, _act_b) = reader_b.read_into(&mut read_buf).expect("read B");
        assert_eq!(read_buf, pat);

        let (_wc, _hc, seq_c, _act_c) = reader_c.read_into(&mut read_buf).expect("read C");
        assert_eq!(read_buf, pat);
        assert_eq!(seq_a, seq_b);
        assert_eq!(seq_b, seq_c);
        frame_seq.push(seq_a);
    }
    assert_eq!(frame_seq.windows(2).filter(|w| w[1] > w[0]).count(), 5);

    // 1c. Verify active-reader tracking & SHM_FORMAT_NV12 roundtrip
    assert!(writer.has_active_readers(), "writer should detect active readers");
    assert!(writer.readers_support_nv12(), "active readers should advertise SHM_CAP_NV12");
    let nv12_res = writer.write_nv12_frame_dynamic(60, 30000, |dst| {
        let y_len = (w as usize) * (h as usize);
        let uv_len = y_len / 2;
        dst[..y_len].fill(180);
        dst[y_len..y_len + uv_len].fill(128);
        Some((w, h))
    });
    assert_eq!(nv12_res, Some((w, h)));
    let mut visited_nv12 = false;
    assert_eq!(
        reader.visit_front_frame_ex(|bytes, vw, vh, vstride, vfmt, _seq| {
            visited_nv12 = true;
            assert_eq!((vw, vh, vstride), (w, h, w));
            assert_eq!(vfmt, freecam_protocol::shm::SHM_FORMAT_NV12);
            assert_eq!(bytes.len(), (w as usize) * (h as usize) * 3 / 2);
        }),
        Some(true)
    );
    assert!(visited_nv12);
    let (rw2, rh2, _seq2, act2) = reader.read_into(&mut read_buf).expect("read_into NV12->RGBA");
    assert!(act2 && (rw2, rh2) == (w, h));
    assert!((read_buf[0] as i32 - read_buf[1] as i32).abs() <= 3);
    drop(reader);
    drop(reader_a);
    drop(reader_b);
    drop(reader_c);
    assert!(
        !writer.has_active_readers(),
        "writer should detect zero readers after all readers drop"
    );

    // 2. Verify DirectShow COM ClassFactory & Filter instantiation
    let mut factory_ptr = std::ptr::null_mut();
    let hr = unsafe {
        freecam_vcam::DllGetClassObject(
            &freecam_vcam::CLSID_FREECAMHD_VCAM,
            &IClassFactory::IID,
            &mut factory_ptr,
        )
    };
    assert!(hr.is_ok(), "DllGetClassObject failed: {hr:?}");
    let factory: IClassFactory = unsafe { IClassFactory::from_raw(factory_ptr) };

    let filter: IBaseFilter =
        unsafe { factory.CreateInstance(None).expect("CreateInstance IBaseFilter") };
    let misc: IAMFilterMiscFlags = filter.cast().expect("QueryInterface IAMFilterMiscFlags");
    let flags = unsafe { misc.GetMiscFlags() };
    assert_eq!(flags, AM_FILTER_MISC_FLAGS_IS_SOURCE.0 as u32);

    // 3. Verify Capture Output Pin exposes IAMStreamConfig + IKsPropertySet(PIN_CATEGORY_CAPTURE)
    let enum_pins = unsafe { filter.EnumPins().expect("EnumPins") };
    let mut pins = [None];
    let mut fetched = 0u32;
    let next_hr = unsafe { enum_pins.Next(&mut pins, Some(&mut fetched)) };
    assert!(next_hr.is_ok());
    assert_eq!(fetched, 1);
    let pin = pins[0].take().expect("output pin");

    let cfg: IAMStreamConfig = pin.cast().expect("QueryInterface IAMStreamConfig");
    let mut cap_count = 0i32;
    let mut cap_size = 0i32;
    unsafe { cfg.GetNumberOfCapabilities(&mut cap_count, &mut cap_size).expect("caps") };
    assert!(cap_count >= 5, "expected multiple capture resolutions/FPS");
    assert!(cap_size > 0);

    let ks: IKsPropertySet = pin.cast().expect("QueryInterface IKsPropertySet");
    let mut category = GUID::zeroed();
    let mut returned = 0u32;
    unsafe {
        ks.Get(
            &AMPROPSETID_Pin,
            AMPROPERTY_PIN_CATEGORY.0 as u32,
            std::ptr::null(),
            0,
            &mut category as *mut GUID as *mut _,
            std::mem::size_of::<GUID>() as u32,
            &mut returned,
        )
        .expect("IKsPropertySet::Get PIN_CATEGORY_CAPTURE");
    }
    assert_eq!(category, PIN_CATEGORY_CAPTURE);
}
