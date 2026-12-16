//! The running client performs the swap itself. No path comes from the network or command line.
use super::*;
use std::{
    env,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::PathBuf,
    sync::OnceLock,
};
use windows_sys::Win32::Storage::FileSystem::*;

type Id = (u32, u32, u32);
static IMAGE: OnceLock<Id> = OnceLock::new();
fn invalid() -> io::Error {
    io::Error::other("client file changed")
}
fn identity(f: &fs::File) -> io::Result<Id> {
    let mut meta = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut meta) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((
        meta.dwVolumeSerialNumber,
        meta.nFileIndexHigh,
        meta.nFileIndexLow,
    ))
}
fn lock(path: &Path, movable: bool) -> io::Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | if movable { FILE_SHARE_DELETE } else { 0 })
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let m = file.metadata()?;
    if !m.is_file()
        || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || m.len() > LIMIT as u64
    {
        return Err(invalid());
    }
    Ok(file)
}
fn mv(src: &Path, dst: &Path) -> io::Result<()> {
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    // No REPLACE_EXISTING. A collision, even during rollback, must not overwrite a stranger.
    if unsafe {
        MoveFileExW(
            wide(src).as_ptr(),
            wide(dst).as_ptr(),
            MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct Paths {
    target: PathBuf,
    old: PathBuf,
    new: PathBuf,
    receipt: PathBuf,
}
impl Paths {
    fn new(target: PathBuf) -> io::Result<Self> {
        let name = target.file_name().ok_or_else(invalid)?;
        if !target
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        {
            return Err(invalid());
        }
        let digest = Sha256::digest(name.as_encoded_bytes());
        let prefix = format!(".ov-{:x}", digest);
        let side = |s: &str| target.with_file_name(format!("{}.{s}", &prefix[..28]));
        Ok(Self {
            old: side("bak"),
            new: side("new"),
            receipt: side("ok"),
            target,
        })
    }
    // Only a successfully probed install leaves a receipt. Never glob for backups.
    fn clean(&self) -> io::Result<()> {
        if !self.receipt.try_exists()? {
            return Ok(());
        }
        let mut receipt = lock(&self.receipt, true)?;
        let mut hashes = [0; 64];
        if receipt.metadata()?.len() != 64 {
            return Err(invalid());
        }
        receipt.read_exact(&mut hashes)?;
        let target = lock(&self.target, false)?;
        if transfer(&target, io::sink(), LIMIT)?.1 != hashes[32..] {
            return Err(invalid());
        }
        if self.old.try_exists()? {
            let old = lock(&self.old, true)?;
            if transfer(&old, io::sink(), LIMIT)?.1 != hashes[..32] {
                return Err(invalid());
            }
            fs::remove_file(&self.old)?;
        }
        fs::remove_file(&self.receipt)
    }
    fn apply(
        &self,
        id: Id,
        release: &Release,
        data: impl Read,
        probe: impl FnOnce(&Path) -> bool,
        start: impl FnOnce(&Path) -> io::Result<()>,
    ) -> io::Result<()> {
        self.clean()?;
        let original = lock(&self.target, true)?;
        if identity(&original)? != id {
            return Err(invalid());
        }
        let before = transfer(&original, io::sink(), LIMIT)?.1;
        if write_new(&self.new, data)? != release.digest {
            let _ = fs::remove_file(&self.new);
            return Err(invalid());
        }
        let result = (|| {
            let staged = lock(&self.new, true)?;
            let next = identity(&staged)?;
            if identity(&lock(&self.target, true)?)? != id {
                return Err(invalid());
            }
            mv(&self.target, &self.old)?;
            let mut moved = false;
            let installed = (|| {
                if identity(&lock(&self.old, true)?)? != id {
                    return Err(invalid());
                }
                mv(&self.new, &self.target)?;
                moved = true;
                drop(staged);
                let verified = lock(&self.target, false)?;
                if identity(&verified)? != next
                    || transfer(&verified, io::sink(), release.size)?
                        != (release.size, release.digest)
                    || !probe(&self.target)
                {
                    return Err(invalid());
                }
                let receipt = [before, release.digest].concat();
                write_new(&self.receipt, receipt.as_slice())?;
                if let Err(e) = start(&self.target) {
                    let _ = fs::remove_file(&self.receipt);
                    return Err(e);
                }
                Ok(())
            })();
            if let Err(e) = installed {
                if moved {
                    if identity(&lock(&self.target, true)?)? != next {
                        return Err(invalid());
                    }
                    mv(&self.target, &self.new)?;
                }
                mv(&self.old, &self.target)?;
                return Err(e);
            }
            Ok(())
        })();
        if result.is_err() && file_hash(&self.new).ok() == Some(release.digest) {
            let _ = fs::remove_file(&self.new);
        }
        drop(original);
        if result.is_ok() {
            let _ = self.clean();
        }
        result
    }
}

// One-time migration: older clients already created this temporary copy.
// Associate it with the exact successfully installed image before cleanup.
pub(super) fn retire_legacy(helper: &Path, target: &Path) -> io::Result<()> {
    let paths = Paths::new(target.to_owned())?;
    let digest = file_hash(helper)?;
    if file_hash(target)? != digest {
        return Err(invalid());
    }
    if fs::remove_file(helper).is_ok() {
        return Ok(());
    }
    let receipt = [digest, digest].concat();
    write_new(&paths.receipt, receipt.as_slice())?;
    if let Err(e) = mv(helper, &paths.old) {
        let _ = fs::remove_file(&paths.receipt);
        return Err(e);
    }
    Ok(())
}

pub(super) fn init() -> io::Result<()> {
    let paths = Paths::new(env::current_exe()?)?;
    let _ = IMAGE.set(identity(&lock(&paths.target, true)?)?);
    if paths.receipt.exists() && paths.clean().is_err() {
        std::thread::spawn(move || {
            for _ in 0..3 {
                std::thread::sleep(std::time::Duration::from_secs(2));
                if paths.clean().is_ok() {
                    break;
                }
            }
        });
    }
    Ok(())
}

pub(super) fn install(
    release: &Release,
    data: &mut fs::File,
    start: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    data.rewind()?;
    Paths::new(env::current_exe()?)?.apply(
        *IMAGE.get().ok_or_else(invalid)?,
        release,
        data,
        super::windows::probe,
        start,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    fn dir(name: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("swap-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        dir
    }
    #[test]
    fn rollback_and_no_clobber() {
        let root = dir("rollback");
        let p = Paths::new(root.join("语音 (2).exe")).unwrap();
        fs::write(&p.target, b"old").unwrap();
        let id = identity(&lock(&p.target, true).unwrap()).unwrap();
        let release = Release {
            name: "9.9.9".into(),
            size: 3,
            digest: hash(b"new"),
        };
        let run = |data: &[u8], ok: bool, start: bool| {
            p.apply(
                id,
                &release,
                data,
                |_| ok,
                |_| if start { Ok(()) } else { Err(invalid()) },
            )
        };
        assert!(run(b"bad", true, true).is_err());
        assert!(run(b"new", false, true).is_err());
        assert!(run(b"new", true, false).is_err());
        assert_eq!(fs::read(&p.target).unwrap(), b"old");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        for f in [&p.old, &p.new, &p.receipt] {
            fs::write(f, b"unrelated").unwrap();
            assert!(run(b"new", true, true).is_err());
            assert_eq!(fs::read(f).unwrap(), b"unrelated");
            fs::remove_file(f).unwrap();
        }
        mv(&p.target, &root.join("moved")).unwrap();
        fs::write(&p.target, b"foreign").unwrap();
        assert!(run(b"new", true, true).is_err());
        assert_eq!(fs::read(&p.target).unwrap(), b"foreign");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn delayed_cleanup_checks_both_digests() {
        let root = dir("cleanup");
        let p = Paths::new(root.join("renamed.exe")).unwrap();
        fs::write(&p.receipt, [hash(b"old"), hash(b"new")].concat()).unwrap();
        fs::write(&p.old, b"foreign").unwrap();
        fs::write(&p.target, b"new").unwrap();
        assert!(p.clean().is_err());
        assert!(p.old.exists());
        fs::write(&p.old, b"old").unwrap();
        fs::write(&p.target, b"foreign").unwrap();
        assert!(p.clean().is_err());
        assert!(p.old.exists());
        fs::write(&p.target, b"new").unwrap();
        let busy = lock(&p.old, false).unwrap();
        assert!(p.clean().is_err());
        drop(busy);
        p.clean().unwrap();
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }
    // A child runs this test from a throwaway copy. The production probe is executed
    // against an actual release binary. Never swap the cargo test executable in place.
    #[test]
    fn running_image() {
        let Some(source) = env::var_os("VOICE_TEST_EXE") else {
            return;
        };
        let root = dir("image");
        let p = Paths::new(root.join("语音测试 (1).exe")).unwrap();
        fs::copy(env::current_exe().unwrap(), &p.target).unwrap();
        let result = Command::new(&p.target)
            .args([
                "--exact",
                "update::swap::tests::image_child",
                "--ignored",
                "--nocapture",
            ])
            .env("TEST_SWAP_ROOT", &root)
            .status()
            .unwrap();
        assert!(result.success());
        p.clean().unwrap();
        assert_eq!(
            file_hash(&p.target).unwrap(),
            file_hash(Path::new(&source)).unwrap()
        );
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    #[ignore]
    fn image_child() {
        let root = PathBuf::from(env::var_os("TEST_SWAP_ROOT").unwrap());
        assert_eq!(
            env::current_exe().unwrap().canonicalize().unwrap(),
            root.join("语音测试 (1).exe").canonicalize().unwrap()
        );
        init().unwrap();
        let mut data = fs::File::open(env::var_os("VOICE_TEST_EXE").unwrap()).unwrap();
        let (size, digest) = transfer(&data, io::sink(), LIMIT).unwrap();
        let release = Release {
            name: "9.9.9".into(),
            size,
            digest,
        };
        install(&release, &mut data, |_| Ok(())).unwrap();
    }
}
