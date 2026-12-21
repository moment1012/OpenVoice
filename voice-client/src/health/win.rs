use super::*;
use crate::{compat::BUILD, wide};
use sha2::{Digest, Sha256};
use std::{
    env, fs, io,
    path::PathBuf,
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{Registry::*, Services::*, SystemInformation::GetSystemDirectoryW, Threading::*},
    UI::{Shell::*, WindowsAndMessaging::*},
};
mod dialog;

const WINDOWS: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
const MIC_POLICY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";
fn string(key: HKEY, path: &str, value: &str) -> String {
    let mut buffer = [0u16; 256];
    let mut bytes = 512;
    if unsafe {
        RegGetValueW(
            key,
            wide(path).as_ptr(),
            wide(value).as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    } != 0
    {
        return String::new();
    }
    String::from_utf16_lossy(&buffer[..(bytes as usize / 2).saturating_sub(1)])
}
fn denied() -> bool {
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].iter().any(|&key| {
        [MIC_POLICY, &format!(r"{MIC_POLICY}\NonPackaged")]
            .iter()
            .any(|path| string(key, path, "Value").eq_ignore_ascii_case("Deny"))
    })
}
fn service() -> u32 {
    unsafe {
        let manager = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return SERVICE;
        }
        let mut flags = 0;
        for name in ["AudioEndpointBuilder", "Audiosrv"] {
            let svc = OpenServiceW(manager, wide(name).as_ptr(), SERVICE_QUERY_STATUS);
            if svc.is_null() {
                flags |= SERVICE;
                continue;
            }
            let mut status = SERVICE_STATUS::default();
            let ok = QueryServiceStatus(svc, &mut status);
            CloseServiceHandle(svc);
            flags |= match (ok, status.dwCurrentState) {
                (0, _) => SERVICE,
                (_, SERVICE_RUNNING) => 0,
                (_, SERVICE_STOPPED) => STOPPED,
                _ => SERVICE,
            };
        }
        CloseServiceHandle(manager);
        flags
    }
}
fn stamp() -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"capabilities-v1");
    h.update(BUILD.to_le_bytes());
    h.update(string(HKEY_LOCAL_MACHINE, WINDOWS, "BuildLabEx"));
    h.update(string(HKEY_LOCAL_MACHINE, WINDOWS, "EditionID"));
    h.update(service().to_le_bytes());
    h.update([denied() as u8]);
    unsafe {
        let mut revision = 0u32;
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(WINDOWS).as_ptr(),
            wide("UBR").as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            std::ptr::from_mut(&mut revision).cast(),
            &mut 4,
        );
        h.update(revision.to_le_bytes());
        // Display, media and endpoint driver registrations. Only their digest is cached.
        for class in [
            "4d36e968-e325-11ce-bfc1-08002be10318",
            "4d36e96c-e325-11ce-bfc1-08002be10318",
            "c166523c-fe0c-4a94-a586-f1a80cfbbf3e",
        ] {
            let path = format!(r"SYSTEM\CurrentControlSet\Control\Class\{{{class}}}");
            let mut key = null_mut();
            if RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                wide(&path).as_ptr(),
                0,
                KEY_ENUMERATE_SUB_KEYS,
                &mut key,
            ) != 0
            {
                continue;
            }
            for i in 0..1024 {
                let mut name = [0u16; 256];
                let mut n = 256;
                let mut time = FILETIME::default();
                if RegEnumKeyExW(
                    key,
                    i,
                    name.as_mut_ptr(),
                    &mut n,
                    null(),
                    null_mut(),
                    null_mut(),
                    &mut time,
                ) != 0
                {
                    break;
                }
                if n != 4 {
                    continue;
                }
                h.update(time.dwLowDateTime.to_le_bytes());
                h.update(time.dwHighDateTime.to_le_bytes());
            }
            RegCloseKey(key);
        }
    }
    h.finalize().into()
}
fn probe() -> u32 {
    let mut flags = service();
    if flags & STOPPED == 0 {
        flags |= crate::audio::check_endpoints();
    }
    if denied() {
        flags = flags & !MIC | PRIVACY;
    }
    flags |= crate::screen::media_issues();
    if flags & STOPPED != 0 {
        flags &= !LOOPBACK
    }
    flags
}
fn inspect() -> u32 {
    let Ok(mut child) = crate::image::spawn("--probe-environment", |_| {}) else {
        return UNKNOWN;
    };
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(9) {
        match child.try_wait() {
            Ok(Some(status)) => return unpack(status.code()),
            Err(_) => break,
            _ => thread::sleep(Duration::from_millis(40)),
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    UNKNOWN
}

fn system_dir() -> io::Result<String> {
    let mut dir = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(dir.as_mut_ptr(), 260) } as usize;
    if len == 0 || len >= 260 {
        return Err(io::Error::last_os_error());
    }
    Ok(String::from_utf16_lossy(&dir[..len]))
}

// Only built-in tools in the system directory and fixed arguments. No elevated client,
// scripts, user-provided commands, package paths, or automatic reboot.
fn elevated(tool: &str, args: &str) -> io::Result<u32> {
    unsafe {
        let base = system_dir()?;
        let dir = wide(&base);
        let file = wide(&format!(r"{base}\{tool}"));
        let params = wide(args);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as _,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: windows_sys::w!("runas"),
            lpFile: file.as_ptr(),
            lpParameters: params.as_ptr(),
            lpDirectory: dir.as_ptr(),
            nShow: SW_SHOWNORMAL,
            ..Default::default()
        };
        if ShellExecuteExW(&mut info) == 0 || info.hProcess.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut code = 0;
        let done = WaitForSingleObject(info.hProcess, INFINITE) == WAIT_OBJECT_0
            && GetExitCodeProcess(info.hProcess, &mut code) != 0;
        CloseHandle(info.hProcess);
        if done {
            Ok(code)
        } else {
            Err(io::Error::other("无法读取修复结果"))
        }
    }
}
fn repair(plan: u32) -> String {
    let mut out = String::new();
    if plan & STOPPED != 0 && service() & STOPPED != 0 {
        match elevated("sc.exe", "start Audiosrv") {
            Ok(0 | 1056) => {
                for _ in 0..20 {
                    if service() == 0 {
                        break;
                    }
                    thread::sleep(Duration::from_millis(200));
                }
                if service() != 0 {
                    out.push_str("服务仍未运行，请检查 services.msc 中的依赖项。\n")
                }
            }
            Ok(code) => out += &format!("音频服务启动失败（{code}），请检查是否已禁用。\n"),
            Err(e) => out += &format!("未启动音频服务（{e}）。\n"),
        }
    }
    if plan & MEDIA != 0 {
        match elevated("Dism.exe","/Online /Add-Capability /CapabilityName:Media.MediaFeaturePack~~~~0.0.1.0 /NoRestart"){
            Ok(0|3010|1641)=>out.push_str("媒体功能包命令已完成，请重启 Windows 后复检。\n"),
            Ok(code)=>out+=&format!("媒体功能包安装失败（0x{code:08X}）。离线时请联网后重试，并检查 Windows 更新和可选功能。\n"),
            Err(e)=>out+=&format!("未安装媒体功能包（{e}）。\n")
        }
    }
    out
}

fn run(manual: bool) {
    let cache = env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("OpenVoice").join("system-check.bin"));
    let fingerprint = stamp();
    if !manual
        && cache
            .as_ref()
            .and_then(|p| fs::read(p).ok())
            .is_some_and(|v| v == fingerprint)
    {
        return;
    }
    let mut flags = inspect();
    // Require a missing OS component as well as an applicable N edition.
    // A transient MFStartup failure is not grounds for installing a capability.
    let n = string(HKEY_LOCAL_MACHINE, WINDOWS, "EditionID").ends_with('N')
        && system_dir().is_ok_and(|base| {
            matches!(
                PathBuf::from(base).join("mfplat.dll").try_exists(),
                Ok(false)
            )
        });
    let plan = repairable(flags, *BUILD, n);
    if flags != 0 || manual {
        crate::compat::init_dpi();
        if dialog::show(flags, plan, "", false) {
            let result = repair(plan);
            flags = inspect();
            dialog::show(flags, 0, &result, true);
        }
    }
    if flags & UNKNOWN == 0 {
        if let Some(path) = cache {
            if let Some(dir) = path.parent() {
                let _ = fs::create_dir_all(dir);
            }
            let _ = fs::write(path, stamp());
        }
    }
}
pub fn manual() -> io::Result<std::process::Child> {
    crate::image::spawn("--system-check", |_| {})
}
pub fn dispatch() -> bool {
    match env::args_os().nth(1).as_deref().and_then(|s| s.to_str()) {
        Some("--probe-environment") => std::process::exit((PROBED | probe()) as i32),
        Some("--system-check") => {
            run(true);
            true
        }
        Some(
            "--screen-worker" | "--check-startup" | "--install" | "--after-update"
            | "--local-speaker" | "--local-listener",
        ) => false,
        _ => {
            if !cfg!(feature = "memory-diag") {
                run(false)
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    #[test]
    #[ignore]
    fn renamed_probe() {
        let Some(expected) = env::var_os("OV_TEST_RENAMED") else {
            return;
        };
        assert_eq!(
            env::current_exe().unwrap().canonicalize().unwrap(),
            PathBuf::from(expected).canonicalize().unwrap()
        );
        crate::api::check_renamed_export();
        assert_ne!(probe(), UNKNOWN);
    }
    #[test]
    fn manual_probe_and_skip_without_repair() {
        let Some(source) = env::var_os("VOICE_TEST_EXE") else {
            return;
        };
        let dir = env::temp_dir().join(format!(
            "health-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let cmd = || {
            let mut c = Command::new(&source);
            c.env("LOCALAPPDATA", &dir);
            c
        };
        let status = cmd().arg("--probe-environment").status().unwrap();
        let flags = unpack(status.code());
        println!("probe flags {flags:#x} / {}", report(flags));
        assert_ne!(flags, UNKNOWN);
        if env::var_os("VOICE_TEST_MISSING_MF").is_some() {
            assert_ne!(flags & MEDIA, 0);
        }
        let mut child = cmd().arg("--system-check").spawn().unwrap();
        let start = Instant::now();
        let mut skipped = false;
        while start.elapsed() < Duration::from_secs(14) {
            unsafe {
                let win = FindWindowW(null(), wide("系统环境自检").as_ptr());
                let mut pid = 0;
                if !win.is_null()
                    && GetWindowThreadProcessId(win, &mut pid) != 0
                    && pid == child.id()
                    && IsWindowVisible(win) != 0
                    && !skipped
                {
                    // The window title is set before the controls exist in WM_INITDIALOG.
                    let button = GetDlgItem(win, IDCANCEL);
                    if !button.is_null() {
                        skipped = PostMessageW(button, BM_CLICK, 0, 0) != 0;
                    }
                }
            }
            if child.try_wait().unwrap().is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        if child.try_wait().unwrap().is_none() {
            let _ = child.kill();
        }
        assert!(child.wait().unwrap().success() && skipped);
        fs::remove_dir_all(dir).unwrap();
    }
}
