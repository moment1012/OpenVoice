//! An invite pins the TLS signing key. Manual trust is confirmed before any HTTP bytes.
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, ServerName, UnixTime},
    DigitallySignedStruct, Error, SignatureScheme,
};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    net::{TcpStream, ToSocketAddrs},
    time::Duration,
};
use tungstenite::{client::IntoClientRequest, WebSocket};
type Result<T> = std::result::Result<T, String>;
pub type Tls = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;
pub type Ws = WebSocket<Tls>;
#[derive(Debug)]
struct Identity {
    pin: Option<String>,
}
fn fingerprint(cert: &CertificateDer<'_>) -> std::result::Result<String, Error> {
    let spki = rustls::server::ParsedCertificate::try_from(cert)?.subject_public_key_info();
    Ok(format!("{:x}", Sha256::digest(spki.as_ref())))
}
impl ServerCertVerifier for Identity {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> std::result::Result<ServerCertVerified, Error> {
        let received = fingerprint(cert)?;
        if self.pin.as_ref().is_some_and(|p| p != &received) {
            return Err(Error::General("SPKI mismatch".into()));
        }
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, Error> {
        Err(Error::General("TLS 1.3 required".into()))
    }
    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(
            msg,
            cert,
            sig,
            &rustls_rustcrypto::provider().signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}
#[derive(Clone, Debug)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    pub pin: Option<String>,
}
impl Endpoint {
    pub fn parse(input: &str) -> Result<(Self, Option<String>)> {
        if input.trim().starts_with("VOICE-") {
            let (addr, pin, token) =
                voice_server::invitation::decode(input.trim()).ok_or("邀请码格式无效")?;
            let (mut ep, _) = Self::parse(&addr)?;
            ep.pin = Some(pin);
            return Ok((ep, Some(token)));
        }
        let s = input
            .trim()
            .strip_prefix("openvoice://")
            .unwrap_or(input.trim());
        let (addr, part) = s.split_once('#').map_or((s, None), |(a, b)| (a, Some(b)));
        let (host, port) = addr.split_once(':').unwrap_or((addr, "47443"));
        if host.is_empty()
            || host.len() > 253
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        {
            return Err("请填写域名、IPv4 地址或邀请链接".into());
        }
        let port = port
            .parse::<u16>()
            .ok()
            .filter(|p| *p != 0)
            .ok_or("端口无效")?;
        let mut pin = None;
        let mut invite = None;
        if let Some(part) = part {
            let (fp, code) = part
                .split_once('/')
                .map_or((part, None), |(a, b)| (a, Some(b)));
            if crate::key(fp).is_none() {
                return Err("邀请链接指纹无效".into());
            }
            pin = Some(fp.to_ascii_lowercase());
            if let Some(c) = code {
                if c.len() != 6 || !c.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    return Err("邀请码无效".into());
                }
                invite = Some(c.to_string());
            }
        }
        Ok((
            Self {
                host: host.to_ascii_lowercase(),
                port,
                pin,
            },
            invite,
        ))
    }
    pub fn addr(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
    pub fn scope(&self) -> String {
        format!(
            "{}#{}",
            self.addr(),
            self.pin.as_deref().unwrap_or_default()
        )
    }
    pub fn establish(&mut self, confirm: impl FnOnce(&str, &str) -> bool) -> Result<Tls> {
        let name = ServerName::try_from(self.host.clone()).map_err(|_| "服务器地址无效")?;
        let cfg = rustls::ClientConfig::builder_with_provider(rustls_rustcrypto::provider().into())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|_| "TLS 配置错误")?
            .dangerous()
            .with_custom_certificate_verifier(std::sync::Arc::new(Identity {
                pin: self.pin.clone(),
            }))
            .with_no_client_auth();
        let timeout = Duration::from_secs(5);
        let tcp = (self.host.as_str(), self.port)
            .to_socket_addrs()
            .map_err(|_| "域名解析失败")?
            .filter(|x| x.is_ipv4())
            .take(4)
            .find_map(|a| TcpStream::connect_timeout(&a, timeout).ok())
            .ok_or("无法连接服务器")?;
        tcp.set_read_timeout(Some(timeout))
            .map_err(|_| "超时设置失败")?;
        tcp.set_write_timeout(Some(timeout))
            .map_err(|_| "超时设置失败")?;
        let _ = tcp.set_nodelay(true);
        let mut stream = Tls::new(
            rustls::ClientConnection::new(cfg.into(), name).map_err(|_| "TLS 初始化失败")?,
            tcp,
        );
        while stream.conn.is_handshaking() {
            stream.conn.complete_io(&mut stream.sock).map_err(|e| {
                if e.to_string().contains("SPKI mismatch") {
                    "服务器公钥已变化，已阻止登录，请核实新指纹"
                } else {
                    "TLS 握手失败"
                }
            })?;
        }
        if self.pin.is_none() {
            let cert = stream
                .conn
                .peer_certificates()
                .and_then(|x| x.first())
                .ok_or("缺少证书")?;
            let hash = fingerprint(cert).map_err(|_| "证书无效")?;
            if !confirm(&self.addr(), &hash) {
                return Err("未确认服务器指纹，未发送凭据".into());
            }
            self.pin = Some(hash);
        }
        Ok(stream)
    }
    fn connect(&self) -> Result<Tls> {
        if self.pin.is_none() {
            return Err("缺少信任记录".into());
        }
        self.clone().establish(|_, _| false)
    }
    pub fn websocket(&self, path: &str, token: &str, channel: usize) -> Result<Ws> {
        let stream = self.connect()?;
        let mut req = format!("wss://{}/v1/{path}", self.addr())
            .into_client_request()
            .map_err(|_| "无效连接")?;
        req.headers_mut().insert(
            "Authorization",
            format!("Bearer {token}").parse().map_err(|_| "无效令牌")?,
        );
        req.headers_mut().insert("X-Channel", channel.into());
        let config = tungstenite::protocol::WebSocketConfig::default()
            .max_message_size(Some(2048))
            .max_frame_size(Some(2048))
            .read_buffer_size(4096)
            .write_buffer_size(0);
        tungstenite::client::client_with_config(req, stream, Some(config))
            .map(|v| v.0)
            .map_err(|_| "无法建立 WSS 连接".into())
    }
    pub fn request(
        &self,
        path: &str,
        token: &str,
        channel: usize,
        data: &str,
    ) -> Result<serde_json::Value> {
        self.send(self.connect()?, path, token, channel, data)
    }
    pub fn send(
        &self,
        mut stream: Tls,
        path: &str,
        token: &str,
        channel: usize,
        data: &str,
    ) -> Result<serde_json::Value> {
        if !matches!(
            path,
            "check"
                | "owner"
                | "login"
                | "register"
                | "logout"
                | "me"
                | "users"
                | "voice"
                | "channels"
        ) || (!token.is_empty() && crate::key(token).is_none())
        {
            return Err("无效请求".into());
        }
        let method = if data.is_empty() && matches!(path, "me" | "users" | "channels") {
            "GET"
        } else {
            "POST"
        };
        write!(stream,"{method} /v1/{path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nAuthorization: Bearer {token}\r\nX-Channel: {channel}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{data}",self.addr(),data.len()).map_err(|_|"发送失败")?;
        let mut bytes = Vec::new();
        stream
            .take(65537)
            .read_to_end(&mut bytes)
            .map_err(|_| "账号连接中断")?;
        let mut headers = [httparse::EMPTY_HEADER; 32];
        let mut response = httparse::Response::new(&mut headers);
        let end = match response.parse(&bytes) {
            Ok(httparse::Status::Complete(n)) => n,
            _ => return Err("无效响应".into()),
        };
        match response.code {
            Some(200) => serde_json::from_slice(&bytes[end..]).map_err(|_| "响应内容无效".into()),
            Some(401) if path == "login" => Err("用户名或密码错误".into()),
            Some(401) => Err(EXPIRED.into()),
            Some(403) if path == "owner" => Err("仅服主可以管理服务器".into()),
            Some(403) => Err("邀请码无效、过期或已撤销".into()),
            Some(409) if path == "me" => Err("展示 ID 已被使用".into()),
            Some(422) if path == "me" => {
                Err("展示 ID 限 1–16 个字母、汉字、数字、横线或下划线".into())
            }
            Some(409) if path == "owner" => {
                Err("当前操作不可用，请检查在线人数、频道占用或用户状态".into())
            }
            Some(422) if path == "owner" => Err("请检查名称、资源参数或频道设置".into()),
            Some(423) if path == "voice" => Err(TAKEN_OVER.into()),
            Some(409) if path == "voice" => Err("频道已满".into()),
            Some(409) => Err("用户名已被使用".into()),
            Some(422) => Err("用户名或密码不符合要求".into()),
            Some(503) => Err("服务器在线人数已满".into()),
            Some(509) => Err("服务器资源不足，暂时无法加入频道".into()),
            Some(507) => Err("账号已满".into()),
            Some(429) => Err("尝试过多，请稍后再试".into()),
            _ => Err("账号请求失败".into()),
        }
    }
}
pub const TAKEN_OVER: &str = "语音已转到另一台设备，仍保持登录";
pub const EXPIRED: &str = "登录已过期，请重新登录";

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn address_and_invite() {
        let pin = "12".repeat(32);
        let (ep, code) =
            Endpoint::parse(&format!("openvoice://LOCALHOST:4443#{pin}/aBc123")).unwrap();
        assert_eq!(ep.addr(), "localhost:4443");
        assert_eq!(code.as_deref(), Some("aBc123"));
        assert!(!ep.scope().contains("aBc123"));
        assert_eq!(Endpoint::parse("192.0.2.1").unwrap().0.port, 47443);
        for addr in [
            "foo:0",
            "foo:65536",
            "foo#abc",
            "foo:43/path",
            "user@example.org",
            "",
        ] {
            assert!(Endpoint::parse(addr).is_err());
        }
    }
}
