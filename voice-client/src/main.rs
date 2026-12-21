#![cfg_attr(windows, windows_subsystem = "windows")]
#[cfg(windows)]
mod api;
#[cfg(windows)]
mod audio;
#[cfg(any(windows, test))]
mod capture;
#[cfg(windows)]
mod close_dialog;
#[cfg(any(windows, test))]
mod compat;
#[cfg(any(windows, test))]
mod echo;
#[cfg(any(windows, test))]
mod health;
#[cfg(windows)]
mod image;
#[cfg(windows)]
mod loopback;
#[cfg(all(feature = "memory-diag", any(windows, test)))]
mod memory;
#[cfg(any(windows, test))]
mod nv12;
#[cfg(any(windows, test))]
mod playback;
#[cfg(any(windows, test))]
mod rate;
#[cfg(windows)]
mod screen;
#[cfg(any(windows, test))]
mod screen_ipc;
#[cfg(any(windows, test))]
mod settings;
#[cfg(any(windows, test))]
mod share_audio;
#[cfg(any(windows, test))]
mod stream_buffer;
#[cfg(windows)]
mod ui;
#[cfg(any(windows, test))]
mod update;
#[cfg(any(windows, test))]
mod upload;
#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
#[cfg(windows)]
fn main() {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--chat-editor")) {
        ui::run_editor();
        return;
    }
    // First-run health dialogs and media workers do not need text services.
    unsafe {
        use windows_sys::Win32::{
            System::Threading::GetCurrentThreadId, UI::Input::Ime::ImmDisableIME,
        };
        ImmDisableIME(GetCurrentThreadId());
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--screen-worker")) {
        screen::run_worker();
        return;
    }
    if health::dispatch() {
        return;
    }
    if !update::windows::installer() {
        #[cfg(feature = "memory-diag")]
        let worker = match memory::start() {
            Ok(worker) => worker,
            Err(_) => {
                diagnostic_warning("无法创建报告，请将诊断版解压到桌面可写目录后再运行。");
                return;
            }
        };
        ui::run();
        #[cfg(feature = "memory-diag")]
        if memory::finish(worker).is_err() {
            diagnostic_warning("报告写入中断，请检查目录权限和磁盘空间。");
        }
    }
}
#[cfg(all(feature = "memory-diag", windows))]
fn diagnostic_warning(msg: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            wide(msg).as_ptr(),
            wide("OpenVoice · 内存诊断").as_ptr(),
            MB_ICONWARNING,
        );
    }
}
#[cfg(not(windows))]
fn main() {
    eprintln!("Windows 10/11 x64 required");
}

#[cfg(any(windows, test))]
use std::time::{Duration, Instant};
#[cfg(any(windows, test))]
#[derive(Default)]
struct Latency(Option<(Instant, Duration)>);
#[cfg(any(windows, test))]
impl Latency {
    fn update(&mut self, d: Option<Duration>, now: Instant) {
        self.0 = d.map(|rtt| (now, rtt));
    }
    fn expire(&mut self, now: Instant) -> bool {
        if self
            .0
            .is_some_and(|(t, _)| now.duration_since(t) >= Duration::from_secs(7))
        {
            self.0 = None;
            return true;
        }
        false
    }
    fn label(&self) -> String {
        self.0
            .map_or_else(String::new, |(_, d)| format!("{} ms", d.as_millis()))
    }
}
#[test]
fn latency_expires_without_new_reply() {
    let mut value = Latency::default();
    let start = Instant::now();
    value.update(Some(Duration::from_millis(32)), start);
    assert!(!value.expire(start + Duration::from_secs(6)));
    assert_eq!(value.label(), "32 ms");
    assert!(value.expire(start + Duration::from_secs(7)));
    assert_eq!(value.label(), "");
}

#[test]
fn latency_is_blank_before_join_and_after_leave() {
    let mut value = Latency::default();
    assert!(value.label().is_empty());
    let now = Instant::now();
    value.update(Some(Duration::from_millis(42)), now);
    assert_eq!(value.label(), "42 ms");
    value.update(None, now);
    assert!(value.label().is_empty());
}

#[cfg(all(test, not(windows)))]
#[path = "screen/fit.rs"]
mod fit;
#[cfg(all(test, not(windows)))]
#[path = "screen/timing.rs"]
mod timing;
