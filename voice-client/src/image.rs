//! Resolve at the point of use. The PEB path may be stale after a rename.
//! No path, mapping or handle survives a launch, copy or identity check.
use std::{
    env,
    ffi::{c_void, OsString},
    fs::{self, File, OpenOptions},
    io,
    os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    process::{Child, Command},
    ptr::null,
};
use windows_sys::Win32::{
    Foundation::CloseHandle,
    Storage::FileSystem::*,
    System::{
        LibraryLoader::{GetModuleHandleW, GetProcAddress},
        Memory::*,
        ProcessStatus::K32GetMappedFileNameW,
        Threading::GetCurrentProcess,
    },
};

pub struct Image {
    pub path: PathBuf,
    pub file: File,
}
type Same = unsafe extern "system" fn(*const c_void, *const c_void) -> i32;
fn invalid() -> io::Error {
    io::Error::other("无法确认正在运行的 EXE，请检查文件名和所在目录")
}
impl Image {
    pub fn open() -> io::Result<Self> {
        let base = unsafe { GetModuleHandleW(null()) };
        if base.is_null() {
            return Err(invalid());
        }
        let same: Same = unsafe {
            let module = GetModuleHandleW(windows_sys::w!("ntdll.dll"));
            if module.is_null() {
                return Err(invalid());
            }
            let addr = GetProcAddress(module, windows_sys::s!("NtAreMappedFilesTheSame"))
                .ok_or_else(invalid)?;
            std::mem::transmute::<unsafe extern "system" fn() -> isize, Same>(addr)
        };
        let check = |path: PathBuf| -> Option<Self> {
            if !path.is_absolute() || !path.extension()?.eq_ignore_ascii_case("exe") {
                return None;
            }
            // Prevent renaming/writing the candidate until CreateProcess or export returns.
            let file = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&path)
                .ok()?;
            let m = file.metadata().ok()?;
            if !m.is_file()
                || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
                || m.len() == 0
            {
                return None;
            }
            let ok = unsafe {
                let map =
                    CreateFileMappingW(file.as_raw_handle(), null(), PAGE_READONLY, 0, 0, null());
                if map.is_null() {
                    return None;
                }
                let view = MapViewOfFile(map, FILE_MAP_READ, 0, 0, 1);
                CloseHandle(map);
                if view.Value.is_null() {
                    return None;
                }
                let matches = same(base.cast(), view.Value) == 0;
                UnmapViewOfFile(view);
                matches
            };
            ok.then_some(Self { path, file })
        };
        let hint = env::current_exe().ok();
        if let Some(image) = hint.clone().and_then(&check) {
            return Ok(image);
        }
        let mut buf = vec![0u16; 32768];
        let n = unsafe {
            K32GetMappedFileNameW(
                GetCurrentProcess(),
                base.cast(),
                buf.as_mut_ptr(),
                buf.len() as u32,
            )
        } as usize;
        if n > 0 && n < buf.len() {
            let nt = PathBuf::from(OsString::from_wide(&buf[..n]));
            if let (Some(old), Some(name)) = (&hint, nt.file_name()) {
                if let Some(image) = check(old.with_file_name(name)) {
                    return Ok(image);
                }
            }
            // A same-volume move can change the directory too. Resolve the
            // kernel name to a DOS path, then recheck the file at that path.
            if nt.starts_with(r"\Device") {
                let mut raw = OsString::from(r"\\?\GLOBALROOT");
                raw.push(nt);
                if let Some(candidate) = check(raw.into()) {
                    let len = unsafe {
                        GetFinalPathNameByHandleW(
                            candidate.file.as_raw_handle(),
                            buf.as_mut_ptr(),
                            buf.len() as u32,
                            0,
                        )
                    } as usize;
                    if len > 0 && len < buf.len() {
                        if let Some(image) = check(OsString::from_wide(&buf[..len]).into()) {
                            return Ok(image);
                        }
                    }
                }
            }
        }
        // Some filesystems also cache the section name. Inspect only sibling
        // executables and require the same kernel file, never a name/hash match.
        let dir = hint.as_deref().and_then(Path::parent).ok_or_else(invalid)?;
        for entry in fs::read_dir(dir)?.flatten() {
            if let Some(image) = check(entry.path()) {
                return Ok(image);
            }
        }
        Err(invalid())
    }
}

pub fn spawn(arg: &str, configure: impl FnOnce(&mut Command)) -> io::Result<Child> {
    let image = Image::open()?;
    let mut cmd = Command::new(&image.path);
    cmd.arg(arg);
    configure(&mut cmd);
    cmd.spawn()
}

// The Rust test runner owns argv in this binary. Invoke the real media loop
// and probe through ignored test entries in the renamed test process.
#[test]
#[ignore]
fn renamed_media() {
    let Some(expected) = env::var_os("OV_TEST_RENAMED") else {
        return;
    };
    assert_eq!(
        env::current_exe().unwrap().canonicalize().unwrap(),
        PathBuf::from(expected).canonicalize().unwrap()
    );
    println!();
    crate::screen::run_worker();
}
#[cfg(test)]
pub fn test_services(expected: &Path) {
    use crate::screen_ipc::{receive, send, Command as Msg, Reply};
    use std::process::Stdio;
    for role in ["publish", "view", "probe"] {
        let mut child = spawn("--ignored", |cmd| {
            let entry = if role == "probe" {
                "health::win::tests::renamed_probe"
            } else {
                "image::renamed_media"
            };
            cmd.args(["--nocapture", "--exact", entry])
                .env("OV_TEST_RENAMED", expected)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped());
        })
        .unwrap();
        if role != "probe" {
            let mut pipe = child.stdin.take().unwrap();
            send(&mut pipe, &Msg::Init(std::process::id())).unwrap();
            send(&mut pipe, &Msg::Quit).unwrap();
            let mut out = io::BufReader::new(child.stdout.take().unwrap());
            let event = receive::<Reply>(&mut out).unwrap();
            assert!(matches!(event, Reply::Done(Ok(()))));
            assert!(child.wait().unwrap().success());
        } else {
            let result = child.wait_with_output().unwrap();
            assert!(
                result.status.success()
                    && String::from_utf8_lossy(&result.stdout).contains("1 passed")
            );
        }
        println!("runtime rename {role} OK");
    }
}
