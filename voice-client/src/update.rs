//! Only version, size and digest are signed. The origin and file names are fixed.
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Seek, Write},
    path::Path,
};

const LIMIT: usize = 64 * 1024 * 1024;
const PUBLIC: &[u8; 32] = include_bytes!("release.pub");
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
fn version(s: &str) -> Option<[u32; 3]> {
    let mut fields = s.split('.');
    let mut result = [0; 3];
    for x in &mut result {
        let t = fields.next()?;
        *x = t.parse().ok()?;
        if x.to_string() != t {
            return None;
        }
    }
    fields.next().is_none().then_some(result)
}
struct Release {
    name: String,
    size: usize,
    digest: [u8; 32],
}
impl Release {
    fn parse(data: &[u8], key: &[u8; 32]) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_slice(data).ok()?;
        let name = v["version"].as_str()?;
        version(name)?;
        let size = usize::try_from(v["size"].as_u64()?).ok()?;
        if !(1..=LIMIT).contains(&size) {
            return None;
        }
        let hex = v["sha256"].as_str()?;
        let digest = voice_client::key(hex)?;
        let sig = v["signature"].as_str()?;
        if sig.len() != 128 || !sig.is_ascii() {
            return None;
        }
        let bytes = [
            voice_client::key(&sig[..64])?,
            voice_client::key(&sig[64..])?,
        ]
        .concat();
        let message = format!("open-voice/windows-x64/v1\n{name}\n{size}\n{hex}\n");
        VerifyingKey::from_bytes(key)
            .ok()?
            .verify_strict(message.as_bytes(), &Signature::from_slice(&bytes).ok()?)
            .ok()?;
        Some(Self {
            name: name.into(),
            size,
            digest,
        })
    }
    fn newer(&self) -> bool {
        version(&self.name) > version(VERSION)
    }
    #[cfg(test)]
    fn valid(&self, data: &[u8]) -> bool {
        data.len() == self.size && self.digest == hash(data)
    }
}
#[cfg(test)]
fn hash(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}
fn transfer(
    mut input: impl Read,
    mut output: impl Write,
    limit: usize,
) -> io::Result<(usize, [u8; 32])> {
    let mut buf = [0u8; 16384];
    let mut total = 0;
    let mut hash = Sha256::new();
    loop {
        let n = match input.read(&mut buf) {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if n == 0 {
            break;
        }
        if n > limit - total {
            return Err(io::Error::other("oversized file"));
        }
        output.write_all(&buf[..n])?;
        hash.update(&buf[..n]);
        total += n;
    }
    Ok((total, hash.finalize().into()))
}
fn file_hash(path: &Path) -> io::Result<[u8; 32]> {
    Ok(transfer(fs::File::open(path)?, io::sink(), LIMIT)?.1)
}
fn write_new(path: &Path, input: impl Read) -> io::Result<[u8; 32]> {
    let mut file = fs::File::create_new(path)?;
    let result = transfer(input, &mut file, LIMIT).and_then(|(_, hash)| {
        file.sync_all()?;
        Ok(hash)
    });
    drop(file);
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}
// The OS removes the partial file when the last handle closes, including on exit.
fn stage(dir: &Path, release: &Release, body: impl Read) -> io::Result<fs::File> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let path = dir.join(format!(
        "voice-client-{}-{}.part",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;
        options
            .share_mode(0)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
    }
    let mut file = options.open(&path)?;
    #[cfg(unix)]
    fs::remove_file(path)?;
    if transfer(body, &mut file, release.size)? != (release.size, release.digest) {
        return Err(io::Error::other("invalid download"));
    }
    file.sync_all()?;
    file.rewind()?;
    Ok(file)
}
// Keep the working program in place until the final same-directory rename.
fn replace(
    target: &Path,
    previous: [u8; 32],
    data: impl Read,
    probe: impl FnOnce(&Path) -> bool,
) -> io::Result<()> {
    if file_hash(target)? != previous {
        return Err(io::Error::other("version changed"));
    }
    let temp = target.with_extension(format!("{}.new", std::process::id()));
    let backup = target.with_extension(format!("{}.bak", std::process::id()));
    let digest = write_new(&temp, data)?;
    let mut backed_up = false;
    let result = (|| {
        let saved = write_new(&backup, fs::File::open(target)?)?;
        backed_up = true;
        if saved != previous || file_hash(&temp)? != digest || file_hash(&backup)? != previous {
            return Err(io::Error::other("disk verification failed"));
        }
        fs::rename(&temp, target)?;
        if !probe(target) {
            fs::rename(&backup, target)?;
            return Err(io::Error::other("startup check failed"));
        }
        Ok(())
    })();
    let _ = fs::remove_file(temp);
    if backed_up && (result.is_ok() || file_hash(target).is_ok_and(|v| v == previous)) {
        let _ = fs::remove_file(backup);
    }
    result
}

// The server emits one compact JSON line per event. Ignore keepalive comments.
#[derive(Default)]
struct Events {
    line: Vec<u8>,
    data: Option<Vec<u8>>,
}
impl Events {
    fn feed(
        &mut self,
        bytes: &[u8],
        mut event: impl FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<(), String> {
        for &byte in bytes {
            if byte != b'\n' {
                if self.line.len() >= 4110 {
                    return Err("推送消息过长".into());
                }
                self.line.push(byte);
                continue;
            }
            let line = self.line.strip_suffix(b"\r").unwrap_or(&self.line);
            if line.is_empty() {
                if let Some(data) = self.data.take() {
                    event(&data)?
                }
            } else if let Some(data) = line.strip_prefix(b"data: ") {
                if self.data.is_some() || data.len() > 4096 {
                    return Err("推送格式错误".into());
                }
                self.data = Some(data.to_vec());
            } else if !line.starts_with(b":") {
                return Err("推送格式错误".into());
            }
            self.line.clear();
        }
        Ok(())
    }
}
#[cfg(windows)]
pub mod windows {
    use super::*;
    use crate::api::Account;
    use std::{
        env,
        process::Command,
        sync::mpsc::{self, Receiver},
        thread,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING};
    const HELPER: &str = "voice-client.update.exe";
    const CLIENT: &str = "voice-client.exe";
    fn allowed(name: &str) -> bool {
        name.eq_ignore_ascii_case(CLIENT) || voice_client::dedicated::parse(name).is_some()
    }
    struct Download(Release, fs::File);

    enum Event {
        Status(&'static str),
        Ready(Download),
    }
    pub struct Updates {
        rx: Receiver<Event>,
        restart: bool,
        ready: Option<Download>,
        pub status: String,
    }
    fn subscribe(tx: mpsc::SyncSender<Event>) {
        #[cfg(not(feature = "memory-diag"))]
        if let Ok(path) = env::current_exe() {
            let helper = path.with_file_name(HELPER);
            if helper.metadata().is_ok_and(|m| m.len() <= LIMIT as u64) {
                if let (Ok(a), Ok(b)) = (file_hash(&helper), file_hash(&path)) {
                    if a == b {
                        let _ = fs::remove_file(helper);
                    }
                }
            }
        }

        let mut delay = 3;
        let mut pending = None;
        loop {
            let mut events = Events::default();
            let started = Instant::now();
            let _ = Account::listen_updates(|bytes| {
                events.feed(bytes, |data| {
                    let release = Release::parse(data, PUBLIC).ok_or("清单签名无效")?;
                    if cfg!(feature = "memory-diag") {
                        let _ = tx.send(Event::Status("内存诊断 · 不安装更新"));
                    } else if !release.newer() {
                        let _ = tx.send(Event::Status("推送已连接 · 已是最新版本"));
                    } else if version(&release.name) > pending {
                        let _ = tx.send(Event::Status("正在下载更新"));
                        let body = Account::download(&format!(
                            "updates/voice-client-{}.exe",
                            release.name
                        ))?;
                        let data =
                            stage(&env::temp_dir(), &release, body).map_err(|e| e.to_string())?;
                        pending = version(&release.name);
                        tx.send(Event::Ready(Download(release, data)))
                            .map_err(|_| "客户端已关闭")?;
                    }
                    Ok(())
                })
            });
            if tx.send(Event::Status("推送或下载中断，稍后重连")).is_err() {
                return;
            }
            if started.elapsed().as_secs() >= 60 {
                delay = 3
            }
            thread::sleep(Duration::from_secs(delay));
            delay = (delay * 2).min(300);
        }
    }
    impl Updates {
        pub fn start(local: bool) -> Self {
            let (tx, rx) = mpsc::sync_channel(4);
            let status = if std::env::var_os("OPEN_VOICE_UPDATES").is_none() || *PUBLIC == [0; 32] {
                "自动更新已关闭"
            } else if local {
                "本机测试 · 未订阅更新"
            } else if cfg!(feature = "memory-diag")
                || env::current_exe()
                    .is_ok_and(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(allowed))
            {
                thread::spawn(move || subscribe(tx));
                "正在连接更新推送"
            } else {
                "请保留原始客户端文件名以启用更新"
            };
            Self {
                rx,
                restart: false,
                ready: None,
                status: status.into(),
            }
        }
        pub fn ready(&self) -> bool {
            self.ready.is_some()
        }
        pub fn request_restart(&mut self) {
            self.restart = self.ready()
        }
        pub fn poll(&mut self) -> bool {
            let mut changed = false;
            while let Ok(event) = self.rx.try_recv() {
                match event {
                    Event::Status(status) => {
                        if !self.ready() {
                            self.status = status.into()
                        }
                    }
                    Event::Ready(download) => {
                        self.status = format!("v{} 已就绪", download.0.name);
                        self.ready = Some(download);
                        changed = true;
                    }
                }
            }
            changed
        }
        pub fn finish(&mut self) {
            self.poll();
            if let Some(Download(release, data)) = self.ready.take() {
                if launch(release, data, self.restart).is_err() {
                    warn();
                }
            }
        }
    }
    fn warn() {
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                crate::wide("更新未完成，请检查安装目录是否可写并重新启动客户端。").as_ptr(),
                crate::wide("OpenVoice").as_ptr(),
                MB_ICONWARNING,
            );
        }
    }
    fn launch(release: Release, data: fs::File, restart: bool) -> io::Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        let target = env::current_exe()?;
        let helper = target.with_file_name(HELPER);
        let temp = target.with_extension(format!("{}.download", std::process::id()));
        if write_new(&temp, data)? != release.digest {
            let _ = fs::remove_file(&temp);
            return Err(io::Error::other("modified update"));
        }
        if let Err(err) = fs::rename(&temp, &helper) {
            let _ = fs::remove_file(&temp);
            return Err(err);
        }
        // Deny modification and replacement between verification and CreateProcess.
        let mut locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&helper)?;
        if transfer(&mut locked, io::sink(), release.size)? != (release.size, release.digest) {
            return Err(io::Error::other("invalid download"));
        }
        let previous = file_hash(&target)?
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let name = target
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| allowed(n))
            .ok_or_else(|| io::Error::other("invalid client name"))?;
        Command::new(helper)
            .env("OPEN_VOICE_INSTALL_NAME", name)
            .arg("--install")
            .arg(previous)
            .arg(std::process::id().to_string())
            .arg(if restart { "--restart" } else { "--exit" })
            .spawn()?;
        Ok(())
    }
    fn probe(path: &Path) -> bool {
        let Ok(mut child) = Command::new(path).arg("--check-startup").spawn() else {
            return false;
        };
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(12) {
            if let Ok(Some(status)) = child.try_wait() {
                return status.success();
            }
            thread::sleep(Duration::from_millis(100));
        }
        let _ = child.kill();
        let _ = child.wait();
        false
    }
    fn install() -> io::Result<()> {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, WAIT_OBJECT_0},
            System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE},
        };
        let helper = env::current_exe()?;
        let bad = || io::Error::other("invalid installer arguments");
        if helper.file_name().is_none_or(|n| n != HELPER) {
            return Err(bad());
        }
        let previous = env::args()
            .nth(2)
            .and_then(|s| voice_client::key(&s))
            .ok_or_else(bad)?;
        let parent = env::args()
            .nth(3)
            .and_then(|s| s.parse().ok())
            .ok_or_else(bad)?;
        unsafe {
            let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, parent);
            if !process.is_null() {
                let status = WaitForSingleObject(process, 15000);
                CloseHandle(process);
                if status != WAIT_OBJECT_0 {
                    return Err(bad());
                }
            }
        }
        let name = match env::var("OPEN_VOICE_INSTALL_NAME") {
            Ok(s) if allowed(&s) => s,
            Err(env::VarError::NotPresent) => CLIENT.into(),
            _ => return Err(bad()),
        };
        let target = helper.with_file_name(name);
        let data = fs::File::open(&helper)?;
        replace(&target, previous, data, probe)?;
        // Older clients do not pass a mode and expect a normal exit.
        if env::args().nth(4).as_deref() == Some("--restart") {
            Command::new(target)
                .env_remove("OPEN_VOICE_INSTALL_NAME")
                .spawn()?;
        }
        Ok(())
    }
    pub fn installer() -> bool {
        if env::args().nth(1).as_deref() != Some("--install") {
            return false;
        }
        if install().is_err() {
            warn();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    #[test]
    fn fragmented_events() {
        let bytes = b": keepalive\n\ndata: first\r\n\r\ndata: second\n\ndata: incomplete\n";
        for size in 1..=bytes.len() {
            let mut events = Events::default();
            let mut seen = Vec::new();
            for chunk in bytes.chunks(size) {
                events
                    .feed(chunk, |d| {
                        seen.push(d.to_vec());
                        Ok(())
                    })
                    .unwrap();
            }
            assert_eq!(seen, [b"first".to_vec(), b"second".to_vec()]);
        }
    }
    #[test]
    fn malformed_events() {
        for bytes in [
            vec![1; 4111],
            b"data: first\ndata: second\n\n".to_vec(),
            b"html\n".to_vec(),
        ] {
            assert!(Events::default().feed(&bytes, |_| panic!()).is_err());
        }
    }
    #[test]
    fn signed_manifest() {
        let key = SigningKey::from_bytes(&[42; 32]);
        let digest = format!("{:x}", Sha256::digest(b"abc"));
        let sig = key.sign(format!("open-voice/windows-x64/v1\n9.2.1\n3\n{digest}\n").as_bytes());
        let mut json = serde_json::json!({"version":"9.2.1","size":3,"sha256":digest,"signature":format!("{sig:x}")});
        let public = key.verifying_key().to_bytes();
        let parsed = Release::parse(json.to_string().as_bytes(), &public).unwrap();
        assert!(parsed.newer() && parsed.valid(b"abc"));
        assert!(!parsed.valid(b"abd") && !parsed.valid(b"ab"));
        assert!(Release::parse(json.to_string().as_bytes(), PUBLIC).is_none());
        json["version"] = "9.2.2".into();
        assert!(Release::parse(json.to_string().as_bytes(), &public).is_none());
        assert!(version("1.10.0") > version("1.9.9"));
        assert!(version("../1.0.0").is_none());
        assert!(version("1.0.0.1").is_none());
    }
    #[test]
    fn released_package() {
        let Some(dir) = std::env::var_os("VOICE_RELEASE_CHECK") else {
            return;
        };
        let dir = Path::new(&dir);
        let release = Release::parse(&fs::read(dir.join("latest.json")).unwrap(), PUBLIC).unwrap();
        assert_eq!(release.name, VERSION);
        assert!(!release.newer());
        let exe = fs::File::open(dir.join(format!("voice-client-{VERSION}.exe"))).unwrap();
        let staged = stage(&std::env::temp_dir(), &release, exe).unwrap();
        assert_eq!(
            transfer(staged, io::sink(), LIMIT).unwrap(),
            (release.size, release.digest)
        );
    }
    #[test]
    fn staged_download_is_bounded_verified_and_removed() {
        let dir = std::env::temp_dir().join(format!("voice-stage-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let bytes = vec![42u8; 65539];
        let release = Release {
            name: "1.0.0".into(),
            size: bytes.len(),
            digest: hash(&bytes),
        };
        let file = stage(&dir, &release, bytes.as_slice()).unwrap();
        assert_eq!(
            transfer(file, io::sink(), LIMIT).unwrap(),
            (bytes.len(), hash(&bytes))
        );
        assert!(stage(&dir, &release, &bytes[..100]).is_err());
        assert!(stage(&dir, &release, io::repeat(42)).is_err());
        assert!(stage(&dir, &release, io::repeat(1).take(bytes.len() as u64)).is_err());
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::ConnectionReset.into())
            }
        }
        let interrupted = (&bytes[..100]).chain(Broken);
        assert!(stage(&dir, &release, interrupted).is_err());
        fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn dedicated_update_preserves_invitation() {
        let (ep, _) =
            voice_client::wire::Endpoint::parse(&format!("127.0.0.1:47443#{}", "ab".repeat(32)))
                .unwrap();
        let name = voice_client::dedicated::filename(&ep, &"12".repeat(32))
            .unwrap()
            .replace(".exe", " (1).exe");
        let dir =
            std::env::temp_dir().join(format!("voice-dedicated-update-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join(&name);
        if let Some(source) = std::env::var_os("OPEN_VOICE_TEST_EXE") {
            voice_client::dedicated::export(Path::new(&source), &dir, &name).unwrap();
            assert_eq!(fs::read(&path).unwrap(), fs::read(source).unwrap());
        } else {
            fs::write(&path, b"sample").unwrap();
        }
        let before = file_hash(&path).unwrap();
        assert!(replace(&path, before, &b"new"[..], |_| false).is_err());
        assert_eq!(file_hash(&path).unwrap(), before);
        replace(&path, before, &b"new"[..], |p| {
            voice_client::dedicated::parse(p.file_name().unwrap().to_str().unwrap())
                .unwrap()
                .endpoint
                .scope()
                == ep.scope()
        })
        .unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn install_and_rollback() {
        let dir = std::env::temp_dir().join(format!("voice-update-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.exe");
        fs::write(&path, b"old").unwrap();
        assert!(replace(&path, hash(b"unknown"), &b"new"[..], |_| true).is_err());
        assert!(replace(&path, hash(b"old"), &b"new"[..], |_| false).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        replace(&path, hash(b"old"), &b"new"[..], |_| true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
