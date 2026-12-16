//! The filename carries an ordinary registration grant. Never append data to the signed PE.
use crate::wire::Endpoint;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::Path,
};
use voice_server::invitation;
pub struct Dedicated {
    pub endpoint: Endpoint,
    pub grant: String,
}
fn checksum(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))[..10].to_string()
}
pub fn filename(ep: &Endpoint, token: &str) -> Option<String> {
    let packed = invitation::encode(&ep.addr(), ep.pin.as_deref()?, token)?;
    let payload = packed.strip_prefix("VOICE-")?;
    let id = checksum(&format!("D{token}"));
    let name = format!("OpenVoice-{id}.{payload}.{}.exe", checksum(payload));
    (name.len() <= 230).then_some(name)
}
fn clean_stem(mut stem: &str) -> &str {
    // Windows browsers and messaging apps commonly add a duplicate number.
    for (open, close) in [('(', ')'), ('（', '）'), ('[', ']')] {
        if let Some((s, n)) = stem.strip_suffix(close).and_then(|t| t.rsplit_once(open)) {
            if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) {
                stem = s.trim_end();
                break;
            }
        }
    }
    stem
}
pub fn parse(name: &str) -> Option<Dedicated> {
    if name.encode_utf16().count() > 255 {
        return None;
    }
    let (stem, ext) = name.rsplit_once('.')?;
    if !ext.eq_ignore_ascii_case("exe") {
        return None;
    }
    let mut fields = clean_stem(stem).split('.');
    let id = fields.next()?.strip_prefix("OpenVoice-")?;
    let payload = fields.next()?;
    if fields.next()? != checksum(payload) || fields.next().is_some() {
        return None;
    }
    let (ep, token) = Endpoint::parse(&format!("VOICE-{payload}")).ok()?;
    let grant = format!("D{}", token?);
    if checksum(&grant) != id {
        return None;
    }
    Some(Dedicated {
        endpoint: ep,
        grant,
    })
}
pub fn export(source: &Path, dir: &Path, name: &str) -> io::Result<()> {
    if parse(name).is_none() {
        return Err(io::Error::other("invalid package"));
    }
    let path = dir.join(name);
    let mut input = fs::File::open(source)?;
    let mut output = fs::File::create_new(&path)?;
    let result = (|| {
        let n = io::copy(&mut input, &mut output)?;
        if n == 0 || n != input.metadata()?.len() {
            return Err(io::Error::other("incomplete export"));
        }
        output.flush()?;
        output.sync_all()
    })();
    drop(output);
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> String {
        let (ep, _) = Endpoint::parse(&format!("192.168.10.20:47443#{}", "12".repeat(32))).unwrap();
        filename(&ep, &"af".repeat(32)).unwrap()
    }
    #[test]
    fn duplicates_and_damage() {
        let s = sample();
        for suffix in [".exe", " (1).exe", "(12).EXE", "（2）.exe", " [3].exe"] {
            let v = parse(&s.replace(".exe", suffix)).unwrap();
            assert_eq!(v.endpoint.addr(), "192.168.10.20:47443");
            assert_eq!(v.endpoint.pin.unwrap(), "12".repeat(32));
            assert_eq!(v.grant, format!("D{}", "af".repeat(32)));
        }
        for bad in [
            "OpenVoice.exe",
            "friend.exe",
            "../x.exe",
            "OpenVoice-123.exe",
            &s.to_lowercase(),
            &s.replace(".exe", ".exe.exe"),
            &s.replacen('.', ".x", 1),
            &format!("../{s}"),
            &format!("{}.exe", &s[..84]),
        ] {
            assert!(parse(bad).is_none())
        }
    }
    #[test]
    fn copy_only_binary() {
        let dir = std::env::temp_dir().join(format!("ov-copy-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let exe = dir.join("voice-client.exe");
        fs::write(&exe, b"executable").unwrap();
        fs::write(dir.join("settings"), b"local only").unwrap();
        let name = sample();
        export(&exe, &dir, &name).unwrap();
        assert_eq!(fs::read(dir.join(&name)).unwrap(), b"executable");
        assert!(export(&exe, &dir, &name).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
        fs::remove_dir_all(dir).unwrap();
    }
}
