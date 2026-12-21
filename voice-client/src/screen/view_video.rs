//! Rendering state belongs only to the viewer. A failed hardware path gets
//! one downgrade per session, without restarting the player or subscription.
use super::*;
use windows_sys::Win32::{
    Foundation::RECT, Graphics::Gdi::*, UI::WindowsAndMessaging::GetClientRect,
};

pub(super) struct Video {
    frames: std::collections::VecDeque<(i64, IMFSample)>,
    decoder: Option<IMFTransform>,
    gpu: Option<gpu::Gpu>,
    pixels: Vec<u32>,
    ty: IMFMediaType,
    subtype: GUID,
    profile: Profile,
    surface: usize,
}

impl Video {
    #[cfg(test)]
    pub(super) unsafe fn new(surface: usize, profile: Profile, hardware: bool) -> Result<Self> {
        Self::with_subtype(surface, profile, hardware, MFVideoFormat_H264)
    }
    pub(super) unsafe fn with_subtype(
        surface: usize,
        profile: Profile,
        hardware: bool,
        subtype: GUID,
    ) -> Result<Self> {
        let gpu = if hardware {
            gpu::Gpu::new(Some(HWND(surface as _)), None, profile).ok()
        } else {
            None
        };
        Ok(Self {
            frames: Default::default(),
            decoder: None,
            gpu,
            pixels: Vec::new(),
            ty: codec::media(subtype, 6000, profile)?,
            subtype,
            profile,
            surface,
        })
    }

    pub(super) fn hardware(&self) -> bool {
        self.gpu.is_some()
    }

    pub(super) unsafe fn resize(&mut self, profile: Profile) -> Result<()> {
        let hardware = self.hardware();
        // Release every reference to the old swap chain before creating another.
        self.software();
        *self = Self::with_subtype(self.surface, profile, hardware, self.subtype)?;
        Ok(())
    }

    fn software(&mut self) {
        self.frames.clear();
        self.decoder = None;
        self.gpu = None;
    }

    pub(super) unsafe fn display(&mut self, time: i64) -> Result<bool> {
        let mut display = None;
        while self.frames.front().is_some_and(|(due, _)| *due <= time) {
            display = self.frames.pop_front()
        }
        let Some((_, frame)) = display else {
            return Ok(false);
        };
        if let Some(gpu) = &self.gpu {
            gpu.show(&frame)?;
        } else {
            let ty = self
                .decoder
                .as_ref()
                .ok_or(E_POINTER)?
                .GetOutputCurrentType(0)?;
            let stride = ty
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .unwrap_or(self.profile.width);
            self.paint(&frame, stride as usize)?;
        }
        Ok(true)
    }

    pub(super) unsafe fn input(
        &mut self,
        key: bool,
        config: &[u8],
        body: &[u8],
        pts: i64,
        base: i64,
    ) -> Result<()> {
        if self.decoder.is_none() {
            if !key {
                return Ok(());
            }
            if !config.is_empty() && self.subtype != MFVideoFormat_HEVC {
                self.ty.SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, config)?;
            }
            self.decoder = Some(codec::decoder(self.gpu.as_ref().map(|g| &g.mgr), &self.ty)?);
        }
        let d = self.decoder.as_ref().unwrap();
        let header = if key && self.subtype == MFVideoFormat_HEVC {
            config
        } else {
            &[]
        };
        let n = header.len() + body.len();
        let buf = media_api::buffer(n as u32)?;
        let mut ptr = std::ptr::null_mut();
        buf.Lock(&mut ptr, None, None)?;
        std::ptr::copy_nonoverlapping(header.as_ptr(), ptr, header.len());
        std::ptr::copy_nonoverlapping(body.as_ptr(), ptr.add(header.len()), body.len());
        buf.Unlock()?;
        buf.SetCurrentLength(n as u32)?;
        let sample = media_api::sample()?;
        sample.AddBuffer(&buf)?;
        sample.SetSampleTime(pts)?;
        sample.SetSampleDuration(self.profile.period())?;
        if key {
            sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?
        }
        d.ProcessInput(0, &sample, 0)?;
        loop {
            match codec::output(d) {
                Ok(Some(frame)) => {
                    if self.frames.len() >= 3 {
                        self.frames.pop_front();
                    }
                    self.frames
                        .push_back((base + frame.GetSampleTime()? + 300000, frame));
                }
                Ok(None) => return Ok(()),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => codec::nv12(d)?,
                Err(e) => return Err(e),
            }
        }
    }

    pub(super) fn downgrade(&mut self, error: Error, info: &mpsc::Sender<String>) -> Result<()> {
        if self.gpu.is_none() {
            return Err(error);
        }
        self.software();
        let _ = info.send("已切换为兼容解码".into());
        Ok(())
    }

    unsafe fn paint(&mut self, frame: &IMFSample, stride: usize) -> Result<()> {
        let w = self.profile.width as i32;
        let h = self.profile.height as i32;
        let buf = frame.ConvertToContiguousBuffer()?;
        let (mut data, mut len, mut capacity) = (std::ptr::null_mut(), 0, 0);
        buf.Lock(&mut data, Some(&mut capacity), Some(&mut len))?;
        let converted = !data.is_null()
            && len <= capacity
            && crate::nv12::convert(
                std::slice::from_raw_parts(data, len as usize),
                stride,
                w as usize,
                h as usize,
                &mut self.pixels,
            );
        buf.Unlock()?;
        if !converted {
            return Err(fail("解码帧尺寸异常"));
        }
        let win = self.surface as windows_sys::Win32::Foundation::HWND;
        let mut rect = RECT::default();
        if GetClientRect(win, &mut rect) == 0 || rect.right <= 0 || rect.bottom <= 0 {
            return Ok(());
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = GetDC(win);
        if dc.is_null() {
            return Err(Error::from_win32());
        }
        let rows = StretchDIBits(
            dc,
            0,
            0,
            rect.right,
            rect.bottom,
            0,
            0,
            w,
            h,
            self.pixels.as_ptr().cast(),
            &info,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
        ReleaseDC(win, dc);
        if rows == GDI_ERROR {
            return Err(fail("兼容显示失败"));
        }
        Ok(())
    }
}

#[test]
#[ignore = "requires a Windows desktop and Media Foundation"]
fn software_viewer_without_capture() {
    unsafe {
        use windows_sys::Win32::UI::Controls::*;
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_BAR_CLASSES,
        });
        RoInitialize(RO_INIT_MULTITHREADED).unwrap();
        media_api::check().unwrap();
        media_api::startup().unwrap();
        {
            let viewer = window::Viewer::open().unwrap();
            let mut renderer =
                Video::new(viewer.surface, Profile::parse(&[72, 30]).unwrap(), false).unwrap();
            for quality in [[72, 30], [108, 60], [72, 60]] {
                let profile = Profile::parse(&quality).unwrap();
                renderer.resize(profile).unwrap();
                assert!(!renderer.hardware());
                let size = profile.width * profile.height * 3 / 2;
                let buf = media_api::buffer(size).unwrap();
                let mut data = std::ptr::null_mut();
                buf.Lock(&mut data, None, None).unwrap();
                data.write_bytes(128, size as usize);
                buf.Unlock().unwrap();
                buf.SetCurrentLength(size).unwrap();
                let frame = media_api::sample().unwrap();
                frame.AddBuffer(&buf).unwrap();
                renderer.paint(&frame, profile.width as usize).unwrap();
                assert_eq!(
                    renderer.pixels.len(),
                    (profile.width * profile.height) as usize
                );
            }
        }
        media_api::shutdown().unwrap();
        RoUninitialize();
    }
}

#[test]
#[ignore = "requires a Windows render endpoint"]
fn viewer_audio_without_capture() {
    unsafe {
        RoInitialize(RO_INIT_MULTITHREADED).unwrap();
        {
            let mut player = sound::Player::new().unwrap();
            let mut encoder = crate::share_audio::Encoder::default();
            let packet = encoder.packet(&[0; 480 * 4]);
            let pcm = crate::share_audio::unpack(&packet).unwrap();
            assert_eq!(pcm.len(), 480 * 4);
            player.push(&pcm).unwrap();
        }
        RoUninitialize();
    }
}

// Set VOICE_TEST_FRAMES to a directory of twelve 720p30 Annex B access
// units, starting with SPS, PPS and an IDR. No account or network required.
#[test]
#[ignore = "requires H.264 fixtures, Media Foundation and a render endpoint"]
fn compatible_video_and_audio() {
    let path = std::path::PathBuf::from(std::env::var_os("VOICE_TEST_FRAMES").unwrap());
    unsafe {
        use windows_sys::Win32::UI::Controls::*;
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_BAR_CLASSES,
        });
        RoInitialize(RO_INIT_MULTITHREADED).unwrap();
        media_api::check().unwrap();
        media_api::startup().unwrap();
        {
            let viewer = window::Viewer::open().unwrap();
            let profile = Profile::parse(&[72, 30]).unwrap();
            let mut renderer = Video::new(viewer.surface, profile, false).unwrap();
            let mut player = sound::Player::new().unwrap();
            let mut encoder = crate::share_audio::Encoder::default();
            let mut shown = 0;
            // One video interval at 48 kHz, stereo, with a quiet synthetic tone.
            let pcm: Vec<_> = (0..1600)
                .flat_map(|i| {
                    let sample = ((i as f32 * std::f32::consts::TAU / 120.).sin() * 512.) as i16;
                    [sample, sample].into_iter().flat_map(i16::to_le_bytes)
                })
                .collect();
            for i in 0..12 {
                let data = std::fs::read(path.join(format!("frame{i:02}.h264"))).unwrap();
                let pts = i * profile.period();
                renderer.input(i == 0, &[], &data, pts, 0).unwrap();
                let packet = encoder.packet(&pcm);
                let decoded = crate::share_audio::unpack(&packet).unwrap();
                assert_eq!(decoded.len(), pcm.len());
                assert!(decoded.iter().any(|&v| v != 0));
                player.push(&decoded).unwrap();
                shown += usize::from(renderer.display(pts + 300000).unwrap());
                thread::sleep(Duration::from_millis(33));
            }
            assert!(shown > 0);
            assert_eq!(renderer.pixels.len(), 1280 * 720);
            println!("rendered {shown} frames");
        }
        media_api::shutdown().unwrap();
        RoUninitialize();
    }
}
