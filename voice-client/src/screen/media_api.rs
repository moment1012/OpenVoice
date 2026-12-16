//! Only the screen worker resolves these Windows APIs. A normal PE import,
//! even inside a branch never reached by the parent, can prevent login.
use super::*;
use std::{
    ffi::c_void,
    ptr::{null, null_mut},
    sync::OnceLock,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

type Raw = *mut c_void;
type Out = *mut Raw;

// SAFETY: each field lists the system ABI of the named SDK export. Keep the
// system libraries loaded for this worker's lifetime, including COM teardown.
macro_rules! media_api {
    ($($dll:ident: $file:literal {
        $($field:ident = $export:ident($($arg:ty),*);)*
        @optional { $($opt:ident = $name:ident($($ty:ty),*);)* }
    })+) => {
        struct Api {
            $($($field: unsafe extern "system" fn($($arg),*) -> HRESULT,)*
            $($opt: Option<unsafe extern "system" fn($($ty),*) -> HRESULT>,)*)+
        }

        unsafe fn load() -> Outcome<Api> {
            $(
                let $dll = LoadLibraryExW(crate::wide($file).as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
                if $dll.is_null() && !stringify!($($field)*).is_empty() {
                    return Err(format!("无法加载 {}，请检查 Windows 媒体或图形组件", $file));
                }
            )+
            Ok(Api {
                $($($field: {
                    let name = concat!(stringify!($export), "\0");
                    let address = GetProcAddress($dll, name.as_ptr())
                        .ok_or_else(|| format!("{} 缺少 {}", $file, stringify!($export)))?;
                    std::mem::transmute::<unsafe extern "system" fn() -> isize,
                        unsafe extern "system" fn($($arg),*) -> HRESULT>(address)
                },)*
                $($opt: if $dll.is_null() { None } else { GetProcAddress($dll, concat!(stringify!($name),"\0").as_ptr()) }
                    .map(|address| std::mem::transmute::<unsafe extern "system" fn() -> isize,
                        unsafe extern "system" fn($($ty),*) -> HRESULT>(address)),)*)+
            })
        }
    };
}

media_api! {
    mf: "mfplat.dll" {
        startup = MFStartup(u32, u32);
        shutdown = MFShutdown();
        media_type = MFCreateMediaType(Out);
        sample = MFCreateSample(Out);
        buffer = MFCreateMemoryBuffer(u32, Out);
        aligned = MFCreateAlignedMemoryBuffer(u32, u32, Out);
        @optional {
            attributes = MFCreateAttributes(Out, u32);
            manager = MFCreateDXGIDeviceManager(*mut u32, Out);
            surface = MFCreateDXGISurfaceBuffer(*const GUID, Raw, u32, BOOL, Out);
            enumerate = MFTEnumEx(GUID, u32, *const MFT_REGISTER_TYPE_INFO, *const MFT_REGISTER_TYPE_INFO, *mut Out, *mut u32);
            allocator = MFCreateVideoSampleAllocatorEx(*const GUID, Out);
        }
    }
    d3d: "d3d11.dll" {
        @optional {
            device = D3D11CreateDeviceAndSwapChain(Raw, D3D_DRIVER_TYPE, HMODULE, D3D11_CREATE_DEVICE_FLAG,
                *const D3D_FEATURE_LEVEL, u32, u32, *const DXGI_SWAP_CHAIN_DESC, Out, Out, *mut D3D_FEATURE_LEVEL, Out);
            capture = CreateDirect3D11DeviceFromDXGIDevice(Raw, Out);
        }
    }
}

static API: OnceLock<Outcome<Api>> = OnceLock::new();

pub(super) fn check() -> Outcome<()> {
    API.get_or_init(|| unsafe { load() })
        .as_ref()
        .map(|_| ())
        .map_err(Clone::clone)
}

fn api() -> Result<&'static Api> {
    API.get()
        .and_then(|r| r.as_ref().ok())
        .ok_or_else(|| fail("屏幕共享组件未就绪"))
}

// A successful factory call transfers one reference of the requested type.
unsafe fn create<T: Interface>(factory: impl FnOnce(Out) -> HRESULT) -> Result<T> {
    let mut raw = null_mut();
    factory(&mut raw).ok()?;
    if raw.is_null() {
        return Err(E_POINTER.into());
    }
    Ok(T::from_raw(raw))
}
pub(super) unsafe fn startup() -> Result<()> {
    (api()?.startup)(MF_VERSION, MFSTARTUP_FULL).ok()
}
pub(super) unsafe fn shutdown() -> Result<()> {
    (api()?.shutdown)().ok()
}
pub(super) unsafe fn media_type() -> Result<IMFMediaType> {
    let f = api()?.media_type;
    create(|out| f(out))
}
pub(super) unsafe fn sample() -> Result<IMFSample> {
    let f = api()?.sample;
    create(|out| f(out))
}
pub(super) unsafe fn buffer(size: u32) -> Result<IMFMediaBuffer> {
    let f = api()?.buffer;
    create(|out| f(size, out))
}
pub(super) unsafe fn aligned(size: u32, alignment: u32) -> Result<IMFMediaBuffer> {
    let f = api()?.aligned;
    create(|out| f(size, alignment, out))
}
pub(super) unsafe fn attributes(count: u32) -> Result<IMFAttributes> {
    let f = api()?.attributes.ok_or(E_NOTIMPL)?;
    create(|out| f(out, count))
}
pub(super) unsafe fn manager(token: &mut u32) -> Result<IMFDXGIDeviceManager> {
    let f = api()?.manager.ok_or(E_NOTIMPL)?;
    create(|out| f(token, out))
}
pub(super) unsafe fn surface(texture: &ID3D11Texture2D) -> Result<IMFMediaBuffer> {
    let f = api()?.surface.ok_or(E_NOTIMPL)?;
    create(|out| {
        f(
            &ID3D11Texture2D::IID,
            texture.as_raw(),
            0,
            false.into(),
            out,
        )
    })
}
pub(super) unsafe fn allocator() -> Result<IMFVideoSampleAllocatorEx> {
    let f = api()?.allocator.ok_or(E_NOTIMPL)?;
    create(|out| f(&IMFVideoSampleAllocatorEx::IID, out))
}
pub(super) unsafe fn enumerate(
    category: GUID,
    flags: MFT_ENUM_FLAG,
    input: &MFT_REGISTER_TYPE_INFO,
    output: &MFT_REGISTER_TYPE_INFO,
    list: &mut *mut Option<IMFActivate>,
    count: &mut u32,
) -> Result<()> {
    (api()?.enumerate.ok_or(E_NOTIMPL)?)(
        category,
        flags.0 as u32,
        input,
        output,
        std::ptr::from_mut(list).cast(),
        count,
    )
    .ok()
}

pub(super) unsafe fn device(
    desc: Option<&DXGI_SWAP_CHAIN_DESC>,
) -> Result<(ID3D11Device, ID3D11DeviceContext, Option<IDXGISwapChain>)> {
    let mut dev: Option<ID3D11Device> = None;
    let mut ctx: Option<ID3D11DeviceContext> = None;
    let mut swap: Option<IDXGISwapChain> = None;
    let swap_out = if desc.is_some() {
        std::ptr::from_mut(&mut swap).cast()
    } else {
        null_mut()
    };
    (api()?.device.ok_or(E_NOTIMPL)?)(
        null_mut(),
        D3D_DRIVER_TYPE_HARDWARE,
        HMODULE::default(),
        D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
        null(),
        0,
        D3D11_SDK_VERSION,
        desc.map_or(null(), std::ptr::from_ref),
        swap_out,
        std::ptr::from_mut(&mut dev).cast(),
        null_mut(),
        std::ptr::from_mut(&mut ctx).cast(),
    )
    .ok()?;
    Ok((dev.ok_or(E_POINTER)?, ctx.ok_or(E_POINTER)?, swap))
}
pub(super) fn check_capture() -> Outcome<()> {
    if !crate::compat::PUBLISH.picture
        || !GraphicsCaptureSession::IsSupported().unwrap_or(false)
        || windows_core::factory::<Direct3D11CaptureFramePool, IDirect3D11CaptureFramePoolStatics2>(
        )
        .is_err()
    {
        return Err("系统不支持采集，可观看共享".into());
    }
    if api().is_ok_and(|loaded| {
        loaded.capture.is_some()
            && loaded.device.is_some()
            && loaded.manager.is_some()
            && loaded.enumerate.is_some()
            && loaded.surface.is_some()
    }) {
        Ok(())
    } else {
        Err("系统缺少 D3D11 采集接口".into())
    }
}
pub(super) unsafe fn capture(device: &IDXGIDevice) -> Result<IDirect3DDevice> {
    let f = api()?.capture.ok_or(E_NOTIMPL)?;
    let inspectable: IInspectable = create(|out| f(device.as_raw(), out))?;
    inspectable.cast()
}

// Run on Windows with the media feature installed. No capture or GPU required.
#[test]
#[ignore = "requires Media Foundation"]
fn media_factories_roundtrip() {
    check().unwrap();
    unsafe {
        startup().unwrap();
        {
            let attrs = attributes(1).unwrap();
            attrs.SetUINT32(&MF_MT_AVG_BITRATE, 12345).unwrap();
            assert_eq!(attrs.GetUINT32(&MF_MT_AVG_BITRATE).unwrap(), 12345);
            let ty = media_type().unwrap();
            ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).unwrap();
            let frame = sample().unwrap();
            frame.AddBuffer(&buffer(128).unwrap()).unwrap();
            frame.AddBuffer(&aligned(256, 15).unwrap()).unwrap();
            assert_eq!(frame.GetBufferCount().unwrap(), 2);
            assert!(frame.GetBufferByIndex(1).unwrap().GetMaxLength().unwrap() >= 256);
        }
        shutdown().unwrap();
    }
}
