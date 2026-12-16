use super::*;
pub struct Gpu {
    pub profile: Profile,
    pub dev: ID3D11Device,
    pub mgr: IMFDXGIDeviceManager,
    pub capture: Option<(Direct3D11CaptureFramePool, GraphicsCaptureSession)>,
    swap: Option<IDXGISwapChain>,
    ctx: ID3D11VideoContext,
    vd: ID3D11VideoDevice,
    pub size: (i32, i32),
    // Samples return to the allocator only after the asynchronous MFT releases them.
    allocator: Option<IMFVideoSampleAllocatorEx>,
    pub pooled: bool,
    input: Processor,
    output: Processor,
}
struct Processor(ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor);
impl Processor {
    unsafe fn new(
        v: &ID3D11VideoDevice,
        iw: u32,
        ih: u32,
        ow: u32,
        oh: u32,
        fps: u32,
    ) -> Result<Self> {
        let rate = DXGI_RATIONAL {
            Numerator: fps,
            Denominator: 1,
        };
        let e = v.CreateVideoProcessorEnumerator(&D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: iw,
            InputHeight: ih,
            OutputFrameRate: rate,
            OutputWidth: ow,
            OutputHeight: oh,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        })?;
        let p = v.CreateVideoProcessor(&e, 0)?;
        Ok(Self(e, p))
    }
}
impl Gpu {
    pub unsafe fn new(
        surface: Option<HWND>,
        source: Option<&GraphicsCaptureItem>,
        profile: Profile,
    ) -> Result<Self> {
        let desc = DXGI_SWAP_CHAIN_DESC {
            BufferDesc: DXGI_MODE_DESC {
                Width: profile.width,
                Height: profile.height,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                ..Default::default()
            },
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            OutputWindow: surface.unwrap_or_default(),
            Windowed: true.into(),
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            ..Default::default()
        };
        let (mut dev, mut ctx, mut swap) = (None, None, None);
        D3D11CreateDeviceAndSwapChain(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            surface.map(|_| &desc as *const _),
            surface.map(|_| &mut swap as *mut _),
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )?;
        let dev = dev.unwrap();
        let ctx = ctx.unwrap();
        let _ = ctx
            .cast::<ID3D11Multithread>()?
            .SetMultithreadProtected(true);
        let (capture, iw, ih) = if let Some(item) = source {
            let size = item.Size()?;
            if size.Width < 2 || size.Height < 2 {
                return Err(fail("窗口不可见或尺寸无效"));
            }
            let dx: IDXGIDevice = dev.cast()?;
            let rt: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dx)?.cast()?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &rt,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                size,
            )?;
            let session = pool.CreateCaptureSession(item)?;
            (Some((pool, session)), size.Width as u32, size.Height as u32)
        } else {
            (None, profile.width, profile.height)
        };
        let (mut token, mut mgr) = (0, None);
        MFCreateDXGIDeviceManager(&mut token, &mut mgr)?;
        let mgr = mgr.unwrap();
        mgr.ResetDevice(&dev, token)?;
        let vd = dev.cast()?;
        let input = Processor::new(&vd, iw, ih, profile.width, profile.height, profile.fps)?;
        let output = Processor::new(
            &vd,
            profile.width,
            profile.height,
            profile.width,
            profile.height,
            profile.fps,
        )?;
        let allocator = source.and_then(|_| Self::allocator(&mgr, profile).ok());
        let gpu = Self {
            allocator,
            pooled: false,
            profile,
            dev,
            mgr,
            capture,
            swap,
            ctx: ctx.cast()?,
            vd,
            size: (iw as i32, ih as i32),
            input,
            output,
        };
        if source.is_some() {
            gpu.configure_blit();
        }
        Ok(gpu)
    }
    pub unsafe fn resize(&mut self, size: windows::Graphics::SizeInt32) -> Result<()> {
        let dx: IDXGIDevice = self.dev.cast()?;
        let rt: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dx)?.cast()?;
        self.capture.as_ref().unwrap().0.Recreate(
            &rt,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size,
        )?;
        self.input = Processor::new(
            &self.vd,
            size.Width as _,
            size.Height as _,
            self.profile.width,
            self.profile.height,
            self.profile.fps,
        )?;
        self.size = (size.Width, size.Height);
        self.configure_blit();
        Ok(())
    }
    unsafe fn blit(
        &self,
        p: &Processor,
        src: &ID3D11Texture2D,
        index: u32,
        dst: &ID3D11Texture2D,
    ) -> Result<()> {
        let (mut iv, mut ov) = (None, None);
        let mut desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        desc.Anonymous.Texture2D.ArraySlice = index;
        self.vd
            .CreateVideoProcessorInputView(src, &p.0, &desc, Some(&mut iv))?;
        self.vd.CreateVideoProcessorOutputView(
            dst,
            &p.0,
            &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            },
            Some(&mut ov),
        )?;
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: MD::new(iv),
            ..Default::default()
        };
        let result =
            self.ctx
                .VideoProcessorBlt(&p.1, &ov.unwrap(), 0, std::slice::from_ref(&stream));
        MD::drop(&mut stream.pInputSurface);
        result
    }
    pub fn limit_capture(&self) -> bool {
        let Some((_, session)) = &self.capture else {
            return false;
        };
        // Leave 1 ms for presentation jitter. The PTS gate enforces the exact cap.
        let interval = windows::Foundation::TimeSpan {
            Duration: self.profile.period() - 10_000,
        };
        session.SetMinUpdateInterval(interval).is_ok()
    }
    unsafe fn allocator(
        mgr: &IMFDXGIDeviceManager,
        profile: Profile,
    ) -> Result<IMFVideoSampleAllocatorEx> {
        let mut raw = std::ptr::null_mut();
        MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut raw)?;
        let pool = IMFVideoSampleAllocatorEx::from_raw(raw);
        pool.SetDirectXManager(mgr)?;
        let ty = codec::media(MFVideoFormat_NV12, 0, profile)?;
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 2)?;
        let attrs = attrs.unwrap();
        attrs.SetUINT32(&MF_SA_D3D11_BINDFLAGS, D3D11_BIND_RENDER_TARGET.0 as u32)?;
        attrs.SetUINT32(&MF_SA_BUFFERS_PER_SAMPLE, 1)?;
        pool.InitializeSampleAllocatorEx(2, 4, &attrs, &ty)?;
        Ok(pool)
    }
    unsafe fn configure_blit(&self) {
        let profile = self.profile;
        let (left, top, w, h) = super::fit::source(
            self.size.0,
            self.size.1,
            profile.width as i32,
            profile.height as i32,
        );
        let dest = RECT {
            left,
            top,
            right: left + w,
            bottom: top + h,
        };
        self.ctx
            .VideoProcessorSetStreamDestRect(&self.input.1, 0, true, Some(&dest));
        self.ctx.VideoProcessorSetOutputBackgroundColor(
            &self.input.1,
            false,
            &D3D11_VIDEO_COLOR {
                Anonymous: D3D11_VIDEO_COLOR_0 {
                    RGBA: D3D11_VIDEO_COLOR_RGBA {
                        A: 1.,
                        ..Default::default()
                    },
                },
            },
        );
    }
    unsafe fn pooled_frame(
        &self,
        pool: &IMFVideoSampleAllocatorEx,
        src: &ID3D11Texture2D,
    ) -> Result<IMFSample> {
        let sample = pool.AllocateSample()?;
        let buffer = sample.GetBufferByIndex(0)?;
        let surface: IMFDXGIBuffer = buffer.cast()?;
        let mut raw = std::ptr::null_mut();
        surface.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
        let dst = ID3D11Texture2D::from_raw(raw);
        if surface.GetSubresourceIndex()? != 0 {
            return Err(E_FAIL.into());
        }
        buffer.SetCurrentLength(buffer.GetMaxLength()?)?;
        self.blit(&self.input, src, 0, &dst)?;
        Ok(sample)
    }
    unsafe fn fresh_frame(&self, src: &ID3D11Texture2D) -> Result<IMFSample> {
        let profile = self.profile;
        let mut out = None;
        self.dev.CreateTexture2D(
            &D3D11_TEXTURE2D_DESC {
                Width: profile.width,
                Height: profile.height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as _,
                ..Default::default()
            },
            None,
            Some(&mut out),
        )?;
        let dst = out.unwrap();
        self.blit(&self.input, src, 0, &dst)?;
        let b = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &dst, 0, false)?;
        b.SetCurrentLength(b.GetMaxLength()?)?;
        let s = MFCreateSample()?;
        s.AddBuffer(&b)?;
        Ok(s)
    }
    pub fn disable_pool(&mut self) {
        self.allocator = None;
        self.pooled = false;
    }
    pub unsafe fn convert(
        &mut self,
        frame: &Direct3D11CaptureFrame,
        pts: i64,
    ) -> Result<IMFSample> {
        let src: ID3D11Texture2D = frame
            .Surface()?
            .cast::<IDirect3DDxgiInterfaceAccess>()?
            .GetInterface()?;

        self.pooled = false;
        let s = if let Some(pool) = &self.allocator {
            match self.pooled_frame(pool, &src) {
                Ok(sample) => {
                    self.pooled = true;
                    sample
                }
                Err(err) => {
                    // Never stall capture or overwrite a texture still in use.
                    if err.code() != MF_E_SAMPLEALLOCATOR_EMPTY {
                        self.disable_pool();
                    }
                    self.fresh_frame(&src)?
                }
            }
        } else {
            self.fresh_frame(&src)?
        };
        s.SetSampleTime(pts)?;
        s.SetSampleDuration(self.profile.period())?;
        Ok(s)
    }
    pub unsafe fn show(&self, s: &IMFSample) -> Result<()> {
        let b: IMFDXGIBuffer = s.GetBufferByIndex(0)?.cast()?;
        let mut raw = std::ptr::null_mut();
        b.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
        let tex = ID3D11Texture2D::from_raw(raw);
        let swap = self.swap.as_ref().ok_or_else(|| fail("未创建观看窗口"))?;
        let target = swap.GetBuffer(0)?;
        self.blit(&self.output, &tex, b.GetSubresourceIndex()?, &target)?;
        swap.Present(0, DXGI_PRESENT(0)).ok()
    }
}
