use crate::wide;
use serde_json::{json, Value};
use std::{
    io::{self, Read, Write},
    ptr::null_mut,
    sync::{
        mpsc::{self, Receiver, SyncSender},
        Mutex,
    },
    time::Duration,
};
pub use voice_client::wire::EXPIRED;
use voice_client::{
    key, users,
    wire::{Endpoint, Ws},
    Names,
};
use voice_server::Key;
use windows_sys::Win32::{Security::Credentials::*, UI::WindowsAndMessaging::*};
pub fn dedicated() -> Option<voice_client::dedicated::Dedicated> {
    let path = crate::image::Image::open().ok()?.path;
    voice_client::dedicated::parse(path.file_name()?.to_str()?)
}
fn last_server() -> Option<std::path::PathBuf> {
    use sha2::{Digest, Sha256};
    let root = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("OpenVoice");
    let path = crate::image::Image::open().ok()?.path;
    let name = path.file_name()?.to_str()?;
    if name.eq_ignore_ascii_case("voice-client.exe") {
        return Some(root.join("last-server"));
    }
    let scope = voice_client::dedicated::parse(name)
        .map(|p| p.endpoint.scope())
        .unwrap_or_else(|| name.to_owned());
    Some(root.join(format!("last-{:x}", Sha256::digest(scope))))
}
fn target(scope: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("OpenVoice/v1/{:x}", Sha256::digest(scope.as_bytes()))
}
const BAD: &str = "账号服务返回了无效数据";
#[derive(Clone)]
pub struct Account {
    pub host: String,
    pub endpoint: Endpoint,
    pub id: u32,
    pub name: String,
    token: String,
    pub channel: usize,
    pub channels: Vec<Value>,
    pub system_sound: bool,
    pub upload_mbps: u8,
    pub quality: [u8; 2],
}
fn trust_path(addr: &str) -> Option<std::path::PathBuf> {
    use sha2::{Digest, Sha256};
    Some(
        std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
            .join("OpenVoice")
            .join(format!("{:x}.pin", Sha256::digest(addr.as_bytes()))),
    )
}
impl Account {
    pub fn screen_login(&self) -> crate::screen_ipc::Login {
        crate::screen_ipc::Login {
            host: self.endpoint.scope(),
            id: self.id,
            token: self.token.clone(),
            channel: self.channel,
            quality: self.quality,
            sound: self.system_sound,
            upload_mbps: self.upload_mbps,
        }
    }
    pub fn for_screen(login: crate::screen_ipc::Login) -> Result<Self, String> {
        let (endpoint, invitation) = Endpoint::parse(&login.host)?;
        if invitation.is_some()
            || endpoint.pin.is_none()
            || endpoint.scope() != login.host
            || key(&login.token).is_none()
        {
            return Err(BAD.into());
        }
        Ok(Self {
            host: endpoint.addr(),
            endpoint,
            id: login.id,
            name: String::new(),
            token: login.token,
            channel: login.channel,
            channels: vec![],
            system_sound: login.sound,
            upload_mbps: login.upload_mbps,
            quality: login.quality,
        })
    }

    pub fn owner(&self) -> bool {
        self.channels.first().is_some_and(|c| c["owner"] == true)
    }
    pub fn title(&self) -> &str {
        self.channels
            .first()
            .and_then(|c| c["server_name"].as_str())
            .unwrap_or("")
    }
    pub fn request(&self, path: &str, data: &str) -> Result<Value, String> {
        self.endpoint.request(path, &self.token, self.channel, data)
    }
    pub fn screen(&self) -> Result<ScreenSocket, String> {
        Ok(ScreenSocket(Mutex::new(self.endpoint.websocket(
            "screen",
            &self.token,
            self.channel,
        )?)))
    }
    pub fn websocket(&self) -> Result<Box<dyn voice_client::Transport>, String> {
        Ok(Box::new(Socket::new(self.endpoint.websocket(
            "channel",
            &self.token,
            self.channel,
        )?)))
    }
    pub fn authenticate(
        host: String,
        name: String,
        password: String,
        invite: Option<String>,
    ) -> Result<Self, String> {
        let (mut endpoint, code) = Endpoint::parse(&host)?;
        let host = endpoint.addr();
        let path = trust_path(&host);
        let saved = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok());
        if endpoint.pin.is_none() {
            endpoint.pin = saved.clone();
        } else if saved.is_some() && saved != endpoint.pin {
            let msg = format!(
                "{} 的公钥已变化。请向管理员核实新指纹后再继续。\n\n{}\n\n确认替换原信任记录？",
                host,
                endpoint.pin.as_deref().unwrap()
            );
            if unsafe {
                MessageBoxW(
                    null_mut(),
                    wide(&msg).as_ptr(),
                    wide("服务器身份变化").as_ptr(),
                    MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
                )
            } != IDYES
            {
                return Err("未替换服务器身份".into());
            }
        }
        let stream = endpoint.establish(|addr, pin| {
            let msg = format!(
                "请与管理员核对 {} 的 SHA-256 公钥指纹。\n\n{}\n{}\n\n确认一致后再发送登录信息。",
                addr,
                &pin[..32],
                &pin[32..]
            );
            unsafe {
                MessageBoxW(
                    null_mut(),
                    wide(&msg).as_ptr(),
                    wide("首次连接 · 核对服务器").as_ptr(),
                    MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
                ) == IDYES
            }
        })?;
        let mut body = json!({"name":name,"password":password});
        let route = if let Some(i) = invite {
            body["invite"] = json!(if i.is_empty() {
                code.ok_or("请填写邀请码")?
            } else {
                i
            });
            "register"
        } else {
            "login"
        };
        let v = endpoint.send(stream, route, "", 0, &body.to_string())?;
        let token = v["token"]
            .as_str()
            .filter(|t| key(t).is_some())
            .ok_or(BAD)?
            .to_owned();
        if let Some(path) = path {
            let _ = std::fs::create_dir_all(path.parent().unwrap());
            let _ = std::fs::write(path, endpoint.pin.as_ref().unwrap());
        }
        let mut a = Self {
            host,
            endpoint,
            name,
            id: 0,
            token,
            channel: 0,
            channels: vec![],
            system_sound: true,
            upload_mbps: 0,
            quality: [72, 30],
        };
        a.identity(&v)?;
        Ok(a)
    }
    pub fn fetch_channels(&self) -> Result<Vec<Value>, String> {
        self.request("channels", "")?
            .as_array()
            .filter(|v| !v.is_empty() && v.len() <= 32)
            .cloned()
            .ok_or(BAD.into())
    }
    pub fn names(&self) -> Result<Names, String> {
        Ok(users(&self.request("users", "")?))
    }
    fn identity(&mut self, v: &Value) -> Result<(), String> {
        self.id = v["id"]
            .as_u64()
            .and_then(|x| u32::try_from(x).ok())
            .ok_or(BAD)?;
        self.name = v["name"].as_str().ok_or(BAD)?.to_owned();
        self.channels = self.fetch_channels()?;
        Ok(())
    }
    pub fn grant(&self, resume: bool) -> Result<(Key, Names), String> {
        let v = self.request("voice", &json!({"resume":resume}).to_string())?;
        if v["id"] != self.id || v["protocol"] != "VSR1" {
            return Err(BAD.into());
        }
        Ok((
            v["key"].as_str().and_then(key).ok_or(BAD)?,
            users(&v["names"]),
        ))
    }
    pub fn logout(&self) -> bool {
        self.request("logout", "").is_ok()
    }
    pub fn save(&self) -> bool {
        let Some(last) = last_server() else {
            return false;
        };
        let scope = self.endpoint.scope();
        let mut target = wide(&target(&scope));
        let mut username = wide(&self.name);
        let mut blob = json!([self.endpoint.scope(), self.token])
            .to_string()
            .into_bytes();
        let c = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_mut_ptr(),
            UserName: username.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            CredentialBlob: blob.as_mut_ptr(),
            CredentialBlobSize: blob.len() as u32,
            ..Default::default()
        };
        (unsafe { CredWriteW(&c, 0) != 0 }) && std::fs::write(last, scope).is_ok()
    }
    pub fn forget() {
        if let Some(path) = last_server() {
            if let Ok(scope) = std::fs::read_to_string(&path) {
                unsafe {
                    CredDeleteW(wide(&target(&scope)).as_ptr(), CRED_TYPE_GENERIC, 0);
                }
                let _ = std::fs::remove_file(path);
            }
        }
    }
    pub fn saved() -> Option<Self> {
        let selected = std::fs::read_to_string(last_server()?).ok()?;
        let mut c = null_mut();
        let result = unsafe {
            if CredReadW(
                wide(&target(&selected)).as_ptr(),
                CRED_TYPE_GENERIC,
                0,
                &mut c,
            ) == 0
            {
                return None;
            }
            let v = if (*c).CredentialBlob.is_null() {
                None
            } else {
                serde_json::from_slice::<[String; 2]>(std::slice::from_raw_parts(
                    (*c).CredentialBlob,
                    (*c).CredentialBlobSize as usize,
                ))
                .ok()
            };
            CredFree(c.cast());
            v
        };
        let [scope, token] = result?;
        if scope != selected || dedicated().is_some_and(|v| v.endpoint.scope() != scope) {
            return None;
        }
        let (endpoint, _) = Endpoint::parse(&scope).ok()?;
        let host = endpoint.addr();
        if std::fs::read_to_string(trust_path(&host)?).ok()?.as_str() != endpoint.pin.as_deref()? {
            return None;
        }
        key(&token)?;
        Some(Self {
            endpoint,
            channel: 0,
            channels: vec![],
            system_sound: true,
            upload_mbps: 0,
            quality: [72, 30],
            host,
            token,
            name: String::new(),
            id: 0,
        })
    }

    pub fn restore(mut self) -> Result<Self, String> {
        let v = self.request("me", "")?;
        self.identity(&v)?;
        Ok(self)
    }
    pub fn listen_updates(
        mut receive: impl FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut r = Self::download("updates/events")?;
        let mut b = [0; 4096];
        loop {
            let n = r.read(&mut b).map_err(|_| "更新连接失败")?;
            if n == 0 {
                return Err("更新连接断开".into());
            }
            receive(&b[..n])?;
        }
    }
    pub fn download(path: &str) -> Result<impl Read, String> {
        use io::BufRead;
        let (mut ep, _) =
            Endpoint::parse(&std::env::var("OPEN_VOICE_UPDATES").map_err(|_| "更新已关闭")?)?;
        if ep.pin.is_none() {
            return Err("未指定更新服务器指纹".into());
        }
        let mut s = ep.establish(|_, _| false)?;
        s.sock
            .set_read_timeout(Some(Duration::from_secs(60)))
            .map_err(|_| BAD)?;
        write!(
            s,
            "GET /v1/{path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            ep.addr()
        )
        .map_err(|_| BAD)?;
        let mut r = io::BufReader::new(s);
        let mut total = 0;
        loop {
            let mut line = String::new();
            let n = (&mut r).take(4097).read_line(&mut line).map_err(|_| BAD)?;
            if n == 0 || total + n > 8192 || (total == 0 && !line.starts_with("HTTP/1.1 200 ")) {
                return Err(BAD.into());
            }
            total += n;
            if line == "\r\n" {
                return Ok(r);
            }
        }
    }
}
struct Socket {
    incoming: Receiver<Vec<u8>>,
    outgoing: SyncSender<Vec<u8>>,
    ready: std::sync::atomic::AtomicBool,
}
impl Socket {
    fn new(mut ws: Ws) -> Self {
        let (tx, incoming) = mpsc::sync_channel(128);
        let (outgoing, rx) = mpsc::sync_channel::<Vec<u8>>(8);
        std::thread::spawn(move || {
            let _ = ws
                .get_mut()
                .sock
                .set_read_timeout(Some(Duration::from_millis(2)));
            loop {
                match rx.try_recv() {
                    Ok(p) => {
                        if ws.send(tungstenite::Message::binary(p)).is_err() {
                            break;
                        }
                    }
                    Err(mpsc::TryRecvError::Disconnected) => break,
                    _ => (),
                }
                match ws.read() {
                    Ok(tungstenite::Message::Binary(b)) => {
                        if tx.send(b.to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(tungstenite::Error::Io(e))
                        if matches!(
                            e.kind(),
                            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                        ) => {}
                    _ => break,
                }
            }
        });
        Self {
            incoming,
            outgoing,
            ready: false.into(),
        }
    }
}
impl voice_client::Transport for Socket {
    fn connected(&self) -> io::Result<()> {
        self.ready.store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
    fn send(&self, p: &[u8]) -> io::Result<()> {
        self.outgoing
            .try_send(p.to_vec())
            .map_err(|_| io::ErrorKind::BrokenPipe.into())
    }
    fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        let packet = if self.ready.load(std::sync::atomic::Ordering::Relaxed) {
            self.incoming.try_recv().map_err(|e| match e {
                mpsc::TryRecvError::Empty => io::ErrorKind::WouldBlock,
                _ => io::ErrorKind::ConnectionReset,
            })?
        } else {
            self.incoming
                .recv_timeout(Duration::from_secs(3))
                .map_err(|_| io::ErrorKind::TimedOut)?
        };
        buf.get_mut(..packet.len())
            .ok_or(io::ErrorKind::InvalidData)?
            .copy_from_slice(&packet);
        Ok(packet.len())
    }
}

pub struct ScreenSocket(Mutex<Ws>);
impl ScreenSocket {
    pub fn send(&self, p: &[u8]) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .send(tungstenite::Message::binary(p.to_vec()))
            .map_err(|_| "共享连接断开".into())
    }
    pub fn receive(&self) -> Result<Vec<u8>, String> {
        match self.0.lock().unwrap().read() {
            Ok(tungstenite::Message::Binary(b)) => Ok(b.to_vec()),
            _ => Err("共享连接已关闭".into()),
        }
    }
    pub fn shutdown(&self) {
        let _ = self.0.lock().unwrap().close(None);
    }
}

#[cfg(test)]
pub(crate) fn check_renamed_export() {
    use voice_client::dedicated::{export, filename};
    let (ep, _) = Endpoint::parse(&format!("192.168.10.20:47443#{}", "12".repeat(32))).unwrap();
    let name = filename(&ep, &"af".repeat(32)).unwrap();
    let source = crate::image::Image::open().unwrap();
    let dir = source.path.parent().unwrap();
    export(&source.path, dir, &name).unwrap();
    let out = dir.join(name);
    assert_eq!(
        std::fs::read(&out).unwrap(),
        std::fs::read(source.path).unwrap()
    );
    std::fs::remove_file(out).unwrap();
}
