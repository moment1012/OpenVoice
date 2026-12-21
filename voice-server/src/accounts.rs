//! Local administration and persistent per-device login sessions.
use crate::Result;
use argon2::{password_hash::SaltString, Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use voice_server::{random, Key};

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_secs()
}
pub fn hex(data: &Key) -> String {
    data.iter().map(|v| format!("{v:02x}")).collect()
}
pub fn digest(token: &str) -> Key {
    Sha256::digest(token.as_bytes()).into()
}
pub fn hash(password: &str) -> Result<String> {
    let salt = SaltString::encode_b64(&random::<16>()).map_err(|_| "salt error")?;
    Ok(Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|_| "hash error")?
        .to_string())
}
pub fn verify(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| {
        Argon2::default()
            .verify_password(password.as_bytes(), &h)
            .is_ok()
    })
}
#[derive(Serialize, Deserialize)]
pub struct User {
    #[serde(default)]
    pub owner: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<Key>,
    pub id: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display: Option<String>,
    pub password_hash: String,
    pub enabled: bool,
    // Read previous databases without invalidating saved logins.
    #[serde(default, skip_serializing)]
    session: Option<Key>,
    #[serde(default)]
    expires: u64,
    #[serde(default)]
    pub sessions: Vec<LoginSession>,
}
#[derive(Serialize, Deserialize)]
pub struct LoginSession {
    pub token: Key,
    pub expires: u64,
    pub voice: Voice,
}
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
pub enum Voice {
    Idle,
    Current,
    Displaced,
}
impl User {
    pub fn display(&self) -> &str {
        self.display.as_deref().unwrap_or(&self.name)
    }

    pub fn valid(&self, key: &Key, time: u64) -> bool {
        self.login(key, time).is_some()
    }
    pub fn login(&self, key: &Key, time: u64) -> Option<&LoginSession> {
        self.sessions
            .iter()
            .find(|s| self.enabled && s.expires > time && bool::from(s.token.ct_eq(key)))
    }
    pub fn add_login(&mut self, token: Key, expires: u64, voice: Voice) {
        let time = now();
        self.sessions.retain(|s| s.expires > time);
        // Bound stale credentials without evicting the device in voice.
        if self.sessions.len() >= 8 {
            let oldest = self
                .sessions
                .iter()
                .position(|s| s.voice != Voice::Current)
                .unwrap_or(0);
            self.sessions.remove(oldest);
        }
        self.sessions.push(LoginSession {
            token,
            expires,
            voice,
        });
    }
    pub fn revoke(&mut self) {
        self.sessions.clear();
    }
}
// Lock a separate inode so atomic rename cannot invalidate the lock.
pub struct Db {
    pub(crate) dir: PathBuf,
    _lock: File,
    pub users: Vec<User>,
}
pub(crate) fn private() -> OpenOptions {
    let mut o = OpenOptions::new();
    o.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o
}
pub fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.chars().count())
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
}
pub fn valid_password(password: &str) -> bool {
    (6..=12).contains(&password.chars().count()) && !password.chars().any(char::is_control)
}
const INVITE_LEN: usize = 6;
const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
impl Db {
    pub fn managed(&self) -> bool {
        self.dir.join("identity.key").exists() || self.dir.join("config.toml").exists()
    }
    pub fn rotate(&self, bootstrap: bool) -> Result<String> {
        if bootstrap == self.users.iter().any(|u| u.owner) {
            return Err("invalid invitation role".into());
        }
        let token = hex(&random());
        let until = if bootstrap { now() + 1800 } else { u64::MAX };
        let tmp = self.dir.join("access.tmp");
        let mut file = private().create(true).truncate(true).open(&tmp)?;
        serde_json::to_writer(&mut file, &(bootstrap, until, digest(&token)))?;
        file.sync_all()?;
        fs::rename(tmp, self.dir.join("access.json"))?;
        Ok(token)
    }
    pub fn invalidate(&self) -> Result<()> {
        match fs::remove_file(self.dir.join("access.json")) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
    pub fn role(&self, code: &str) -> Result<Option<bool>> {
        if !self.managed() {
            return Ok(self.accepts(code)?.then_some(false));
        }
        if code.len() == 65 && code.starts_with('D') {
            return Ok(self.package_valid(code)?.then_some(false));
        }
        if code.len() != 64 {
            return Ok(None);
        }
        let Ok(bytes) = fs::read(self.dir.join("access.json")) else {
            return Ok(None);
        };
        let (owner, until, key): (bool, u64, Key) = serde_json::from_slice(&bytes)?;
        Ok((owner != self.users.iter().any(|u| u.owner)
            && now() < until
            && bool::from(key.ct_eq(&digest(code))))
        .then_some(owner))
    }
    // Db holds the directory lock across creation, rotation and registration.
    pub fn invite(&self, rotate: bool) -> Result<String> {
        let path = self.dir.join("invite");
        let previous = match fs::read_to_string(&path) {
            Ok(code)
                if code.len() == INVITE_LEN && code.bytes().all(|b| b.is_ascii_alphanumeric()) =>
            {
                let code = code.to_ascii_uppercase();
                if !rotate {
                    return Ok(code);
                }
                Some(code)
            }
            // Migrate the old 16-character format once, without reusing any prefix.
            Ok(code) if code.len() == 16 && code.bytes().all(|b| ALPHABET.contains(&b)) => None,
            Ok(_) if rotate => None,
            Ok(_) => return Err("invalid invitation file".into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let code = loop {
            let candidate: String = random::<INVITE_LEN>()
                .iter()
                .map(|v| ALPHABET[(v & 31) as usize] as char)
                .collect();
            if previous.as_ref() != Some(&candidate) {
                break candidate;
            }
        };
        let tmp = self.dir.join("invite.tmp");
        let mut f = private().create(true).truncate(true).open(&tmp)?;
        f.write_all(code.as_bytes())?;
        f.sync_all()?;
        fs::rename(tmp, path)?;
        #[cfg(unix)]
        File::open(&self.dir)?.sync_all()?;
        Ok(code)
    }
    pub fn accepts(&self, input: &str) -> Result<bool> {
        let code = input.trim();
        if code.len() != INVITE_LEN || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Ok(false);
        }
        let code = code.to_ascii_uppercase();
        Ok(bool::from(
            digest(&self.invite(false)?).ct_eq(&digest(&code)),
        ))
    }
    pub fn display_taken(&self, id: u32, name: &str) -> bool {
        let folded = name.to_lowercase();
        self.users
            .iter()
            .any(|u| u.id != id && u.display().to_lowercase() == folded)
    }
    pub fn rename(&mut self, id: u32, display: &str) -> Result<bool> {
        if self.display_taken(id, display) {
            return Ok(false);
        }
        let u = self
            .users
            .iter_mut()
            .find(|u| u.id == id)
            .ok_or("unknown user")?;
        u.display = Some(display.to_owned());
        self.save()?;
        Ok(true)
    }
    pub fn insert(&mut self, name: String, password_hash: String) -> &mut User {
        let id = self.users.len() as u32 + 1;
        self.users.push(User {
            owner: false,
            package: None,
            id,
            name,
            password_hash,
            display: None,
            enabled: true,
            sessions: Vec::new(),
            session: None,
            expires: 0,
        });
        self.users.last_mut().unwrap()
    }

    pub fn open(dir: &Path) -> Result<Self> {
        let lock = private().create(true).open(dir.join("lock"))?;
        lock.lock()?;
        let mut users: Vec<User> = serde_json::from_reader(File::open(dir.join("users.json"))?)?;
        for user in &mut users {
            if let Some(token) = user.session.take() {
                user.add_login(token, user.expires, Voice::Current);
                user.expires = 0;
            }
        }
        if users.iter().filter(|u| u.owner).count() > 1
            || users.len() > 256
            || users
                .iter()
                .enumerate()
                .any(|(i, u)| u.id != i as u32 + 1 || users[..i].iter().any(|v| v.name == u.name))
        {
            return Err("invalid user database".into());
        }
        Ok(Self {
            dir: dir.to_owned(),
            _lock: lock,
            users,
        })
    }
    pub fn save(&self) -> Result<()> {
        let tmp = self.dir.join("users.tmp");
        let mut f = private().create(true).truncate(true).open(&tmp)?;
        serde_json::to_writer(&mut f, &self.users)?;
        f.sync_all()?;
        fs::rename(tmp, self.dir.join("users.json"))?;
        #[cfg(unix)]
        File::open(&self.dir)?.sync_all()?;
        Ok(())
    }
}
pub fn admin(dir: &Path, args: &[String]) -> Result<()> {
    let action = args.first().ok_or("missing action")?.as_str();
    if action == "init" && args.len() == 1 {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dir)?;
        private()
            .create_new(true)
            .open(dir.join("users.json"))?
            .write_all(b"[]")?;
        return Ok(());
    }
    if args.len() == 1 && matches!(action, "invite" | "rotate-invite") {
        let db = Db::open(dir)?;
        if db.managed() {
            return Err("use the owner's shield menu or voice-server invite DIR HOST:PORT".into());
        }
        let code = db.invite(action == "rotate-invite")?;
        println!("{code}");
        return Ok(());
    }
    if action == "list" && args.len() == 1 {
        for u in Db::open(dir)?.users {
            println!(
                "{} {} {}",
                u.id,
                u.name,
                if u.enabled { "enabled" } else { "disabled" }
            );
        }
        return Ok(());
    }
    let [_, name] = args else {
        return Err("expected add|passwd|disable|enable|revoke NAME".into());
    };
    if !valid_name(name) {
        return Err("name must be 1..32 letters, numbers, '_' or '-'".into());
    }
    let password = if matches!(action, "add" | "passwd") {
        use std::io::IsTerminal;
        if io::stdin().is_terminal() {
            return Err("pipe a password via stdin, see README".into());
        }
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        let password = line.trim_end_matches(['\r', '\n']);
        if !valid_password(password) {
            return Err("password must contain 6..=12 characters".into());
        }
        hash(password)?
    } else {
        String::new()
    };
    let mut db = Db::open(dir)?;
    if action == "owner" {
        if !db.users.iter().any(|u| u.name == *name && u.enabled) {
            return Err("unknown or disabled user".into());
        }
        db.invalidate()?;
        db.revoke_package(None)?;
        for u in &mut db.users {
            if u.owner || u.name == *name {
                u.revoke()
            }
            u.owner = u.name == *name
        }
        return db.save();
    }
    let id = db.users.len() as u32 + 1;
    if action == "add" && db.display_taken(0, name) {
        return Err("duplicate display ID".into());
    }
    let existing = db.users.iter_mut().find(|u| u.name == *name);
    if action == "add" {
        if existing.is_some() || id > 256 {
            return Err("duplicate name or room full".into());
        }
        db.insert(name.clone(), password);
    } else {
        let u = existing.ok_or("unknown user")?;
        match action {
            "disable" if u.owner => return Err("transfer ownership first".into()),
            "disable" => u.enabled = false,
            "enable" => u.enabled = true,
            "passwd" => u.password_hash = password,
            "revoke" => (),
            _ => return Err("unknown admin action".into()),
        }
        u.revoke();
    }
    db.save()
}

#[cfg(test)]
mod ownership_tests {
    use super::*;
    #[test]
    fn renewal_expiry_and_console_recovery() -> Result<()> {
        let path = std::env::temp_dir().join(hex(&random()));
        admin(&path, &["init".into()])?;
        fs::write(path.join("config.toml"), crate::resources::setup(&[])?)?;
        {
            let mut db = Db::open(&path)?;
            let a = db.rotate(true)?;
            let b = db.rotate(true)?;
            assert_eq!(db.role(&a)?, None);
            assert_eq!(db.role(&b)?, Some(true));
            let file = path.join("access.json");
            let (role, until, hash): (bool, u64, Key) = serde_json::from_slice(&fs::read(&file)?)?;
            assert!((now() + 1790..=now() + 1800).contains(&until));
            fs::write(&file, serde_json::to_vec(&(role, now(), hash))?)?;
            assert_eq!(db.role(&b)?, None);
            db.insert("alice".into(), "".into()).owner = true;
            db.insert("bob".into(), "".into());
            db.save()?;
            assert!(db.rotate(true).is_err());
        }
        admin(&path, &["owner".into(), "bob".into()])?;
        {
            let db = Db::open(&path)?;
            assert!(!db.users[0].owner && db.users[1].owner);
        }
        assert!(admin(&path, &["disable".into(), "bob".into()]).is_err());
        fs::remove_dir_all(path)?;
        Ok(())
    }
}
