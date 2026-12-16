//! Minimum builds for the publishing APIs. Receiving has no capture requirement.
#[derive(Debug, PartialEq, Eq)]
pub struct Publishing {
    pub picture: bool,
    pub sound: bool,
}
fn publishing(build: u32) -> Publishing {
    Publishing {
        picture: build >= 17763, // Direct3D11CaptureFramePool.CreateFreeThreaded
        sound: build >= 20348,   // AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK
    }
}

#[cfg(windows)]
pub use win::*;

#[cfg(windows)]
mod win {
    use super::*;
    use std::{ptr::null_mut, sync::LazyLock};
    use windows_sys::Win32::{
        Foundation::HWND,
        Graphics::Gdi::{GetDC, GetDeviceCaps, ReleaseDC, LOGPIXELSX},
        System::{
            LibraryLoader::{GetModuleHandleW, GetProcAddress},
            SystemInformation::OSVERSIONINFOW,
        },
        UI::WindowsAndMessaging::SetProcessDPIAware,
    };

    pub static PUBLISH: LazyLock<Publishing> = LazyLock::new(|| publishing(*BUILD));
    pub static BUILD: LazyLock<u32> = LazyLock::new(|| unsafe {
        // A build check avoids waking WinRT or the graphics driver in the
        // voice process. The worker also checks the real capture factories.
        type Version = unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32;
        let mut info = OSVERSIONINFOW {
            dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        let module = GetModuleHandleW(windows_sys::w!("ntdll.dll"));
        if let Some(proc) = GetProcAddress(module, c"RtlGetVersion".as_ptr().cast()) {
            let version =
                std::mem::transmute::<unsafe extern "system" fn() -> isize, Version>(proc);
            if version(&mut info) == 0 {
                return info.dwBuildNumber;
            }
        }
        0
    });

    // System-aware on all versions. This is equivalent to setting the
    // SYSTEM_AWARE context, and is available well before Windows 10.
    pub fn init_dpi() {
        unsafe {
            SetProcessDPIAware();
        }
    }

    type Dpi = unsafe extern "system" fn(HWND) -> u32;
    static WINDOW_DPI: LazyLock<Option<Dpi>> = LazyLock::new(|| unsafe {
        let user = GetModuleHandleW(windows_sys::w!("user32.dll"));
        GetProcAddress(user, c"GetDpiForWindow".as_ptr().cast())
            .map(|proc| std::mem::transmute::<unsafe extern "system" fn() -> isize, Dpi>(proc))
    });

    pub fn system_dpi() -> i32 {
        static DPI: LazyLock<i32> = LazyLock::new(|| unsafe {
            let dc = GetDC(null_mut());
            if dc.is_null() {
                return 96;
            }
            let dpi = GetDeviceCaps(dc, LOGPIXELSX as i32);
            ReleaseDC(null_mut(), dc);
            if dpi > 0 {
                dpi
            } else {
                96
            }
        });
        *DPI
    }
    pub unsafe fn dpi(window: HWND) -> i32 {
        match WINDOW_DPI.map(|get| get(window)) {
            Some(value) if value > 0 => value as i32,
            _ => system_dpi(),
        }
    }
}

#[test]
fn capture_build_boundaries() {
    for build in [10240, 10586, 14393, 15063, 17134] {
        assert_eq!(
            publishing(build),
            Publishing {
                picture: false,
                sound: false
            }
        );
    }
    for build in [17763, 19044, 19045, 20347] {
        assert_eq!(
            publishing(build),
            Publishing {
                picture: true,
                sound: false
            }
        );
    }
    for build in [20348, 22000, 26100] {
        assert_eq!(
            publishing(build),
            Publishing {
                picture: true,
                sound: true
            }
        );
    }
}
