use super::*;
pub struct Encoder {
    pub transform: IMFTransform,
    events: IMFMediaEventGenerator,
    pub credits: u32,
}
pub unsafe fn media(sub: GUID, kbps: u32, profile: Profile) -> Result<IMFMediaType> {
    let t = media_api::media_type()?;
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    t.SetGUID(&MF_MT_SUBTYPE, &sub)?;
    t.SetUINT64(
        &MF_MT_FRAME_SIZE,
        ((profile.width as u64) << 32) | profile.height as u64,
    )?;
    t.SetUINT64(&MF_MT_FRAME_RATE, ((profile.fps as u64) << 32) | 1)?;
    t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1)?;
    t.SetUINT32(&MF_MT_INTERLACE_MODE, 2)?;
    if sub == MFVideoFormat_H264 || sub == MFVideoFormat_HEVC {
        t.SetUINT32(&MF_MT_AVG_BITRATE, kbps * 1000)?;
        t.SetUINT32(
            &MF_MT_MPEG2_PROFILE,
            if sub == MFVideoFormat_HEVC { 1 } else { 77 },
        )?;
    }
    Ok(t)
}
unsafe fn setup(t: &IMFTransform, mgr: &IMFDXGIDeviceManager) -> Result<()> {
    let a = t.GetAttributes()?;
    if a.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 0 {
        return Err(Error::new(E_FAIL, "MFT 不支持 D3D11"));
    }
    let latency = a.SetUINT32(&MF_LOW_LATENCY, 1);
    let control = t.cast::<ICodecAPI>().and_then(|api| {
        api.SetValue(
            &CODECAPI_AVLowLatencyMode,
            &windows::Win32::System::Variant::VARIANT::from(true),
        )
    });
    if latency.is_err() && control.is_err() {
        println!("驱动未接受低延迟模式");
    }
    t.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize)
}
unsafe fn start(t: &IMFTransform) -> Result<()> {
    t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
    t.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
}
impl Encoder {
    pub unsafe fn for_subtype(
        mgr: &IMFDXGIDeviceManager,
        kbps: u32,
        profile: Profile,
        subtype: GUID,
    ) -> Result<Self> {
        let (mut ptr, mut n) = (std::ptr::null_mut(), 0);
        let ty = |sub| MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: sub,
        };
        media_api::enumerate(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            &ty(MFVideoFormat_NV12),
            &ty(subtype),
            &mut ptr,
            &mut n,
        )?;
        if n == 0 {
            return Err(Error::new(E_FAIL, "没有兼容的硬件编码器"));
        }
        let mut list = std::slice::from_raw_parts_mut(ptr, n as usize)
            .iter_mut()
            .filter_map(Option::take)
            .collect::<Vec<_>>();
        CoTaskMemFree(Some(ptr.cast()));
        static LAST: std::sync::Mutex<Option<GUID>> = std::sync::Mutex::new(None);
        if let Some(preferred) = *LAST.lock().unwrap() {
            list.sort_by_key(|a| a.GetGUID(&MFT_TRANSFORM_CLSID_Attribute).ok() != Some(preferred));
        }
        for activate in list {
            match Self::open(&activate, mgr, kbps, profile, subtype) {
                Ok(enc) => {
                    *LAST.lock().unwrap() = activate.GetGUID(&MFT_TRANSFORM_CLSID_Attribute).ok();
                    return Ok(enc);
                }
                Err(e) => {
                    println!("初始化失败 {e:?}");
                    let _ = activate.ShutdownObject();
                }
            }
        }
        Err(Error::new(E_FAIL, "无法初始化 GPU 编码器"))
    }
    unsafe fn open(
        a: &IMFActivate,
        mgr: &IMFDXGIDeviceManager,
        kbps: u32,
        profile: Profile,
        subtype: GUID,
    ) -> Result<Self> {
        let t: IMFTransform = a.ActivateObject()?;
        t.GetAttributes()?
            .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
        setup(&t, mgr)?;
        t.SetOutputType(0, &media(subtype, kbps, profile)?, 0)?;
        t.SetInputType(0, &media(MFVideoFormat_NV12, kbps, profile)?, 0)?;
        let events = t.cast()?;
        start(&t)?;
        Ok(Self {
            transform: t,
            events,
            credits: 0,
        })
    }
    pub unsafe fn bitrate(&self, kbps: u32) -> Result<()> {
        let api = self.transform.cast::<ICodecAPI>()?;
        api.SetValue(
            &CODECAPI_AVEncCommonMeanBitRate,
            &windows::Win32::System::Variant::VARIANT::from(kbps * 1000),
        )
    }
    pub unsafe fn pop(&mut self) -> Result<Option<IMFSample>> {
        loop {
            let e = match self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                Ok(e) => e,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(None),
                Err(e) => return Err(e),
            };
            e.GetStatus()?.ok()?;
            let k = e.GetType()? as i32;
            if k == METransformNeedInput.0 {
                self.credits += 1
            }
            if k == METransformHaveOutput.0 {
                return output(&self.transform);
            }
        }
    }
}
pub unsafe fn decoder(
    mgr: Option<&IMFDXGIDeviceManager>,
    ty: &IMFMediaType,
) -> Result<IMFTransform> {
    let id = if ty.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_HEVC {
        &CLSID_MSH265DecoderMFT
    } else {
        &CLSID_MSH264DecoderMFT
    };
    let t: IMFTransform = CoCreateInstance(id, None, CLSCTX_INPROC_SERVER)?;
    if let Some(mgr) = mgr {
        setup(&t, mgr)?;
    } else if let Ok(attributes) = t.GetAttributes() {
        let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
    }
    t.SetInputType(0, ty, 0)?;
    nv12(&t)?;
    start(&t)?;
    Ok(t)
}
pub unsafe fn nv12(t: &IMFTransform) -> Result<()> {
    for i in 0..32 {
        let ty = t.GetOutputAvailableType(0, i)?;
        if ty.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
            return t.SetOutputType(0, &ty, 0);
        }
    }
    Err(E_FAIL.into())
}
pub unsafe fn output(t: &IMFTransform) -> Result<Option<IMFSample>> {
    let info = t.GetOutputStreamInfo(0)?;
    let mut out = MFT_OUTPUT_DATA_BUFFER::default();
    if info.dwFlags
        & ((MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32)
        == 0
    {
        let s = media_api::sample()?;
        s.AddBuffer(&media_api::aligned(
            info.cbSize.max(4_194_304),
            info.cbAlignment.saturating_sub(1),
        )?)?;
        out.pSample = MD::new(Some(s));
    }
    let r = t.ProcessOutput(0, std::slice::from_mut(&mut out), &mut 0);
    MD::drop(&mut out.pEvents);
    let sample = MD::take(&mut out.pSample);
    match r {
        Ok(()) => Ok(sample),
        Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(None),
        Err(e) => Err(e),
    }
}
