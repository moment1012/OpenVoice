use crate::{accounts::*, share::Hub, Result};
use std::{
    io::{self, Cursor, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::Arc,
    thread,
    time::Duration,
};
pub struct Meter(pub TcpStream, Arc<crate::resources::Policy>);
impl Read for Meter {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.0.read(b)
    }
}
impl Write for Meter {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self.0.write(b)?;
        self.1
            .other
            .fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
pub type Stream = rustls::StreamOwned<rustls::ServerConnection, Meter>;
pub struct Upgrade(pub Stream, Cursor<Vec<u8>>);
impl Read for Upgrade {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = self.1.read(b)?;
        if n == 0 {
            self.0.read(b)
        } else {
            Ok(n)
        }
    }
}
impl Write for Upgrade {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
struct Gateway {
    dir: PathBuf,
    tls: Arc<rustls::ServerConfig>,
    api: u16,
    voice: u16,
    hub: Hub,
}
impl Gateway {
    fn request(&self, tcp: TcpStream) -> Result<()> {
        tcp.set_nodelay(true)?;
        tcp.set_read_timeout(Some(Duration::from_secs(6)))?;
        tcp.set_write_timeout(Some(Duration::from_secs(3)))?;
        let mut s = Stream::new(
            rustls::ServerConnection::new(self.tls.clone())?,
            Meter(tcp, self.hub.directory.policy.clone()),
        );
        let mut bytes = Vec::new();
        let mut buf = [0; 2048];
        let start = std::time::Instant::now();
        while !bytes.windows(4).any(|w| w == b"\r\n\r\n") {
            if bytes.len() > 8192 || start.elapsed() > Duration::from_secs(8) {
                return Err("header timeout".into());
            }
            let n = s.read(&mut buf)?;
            if n == 0 {
                return Ok(());
            }
            bytes.extend(&buf[..n]);
        }
        let mut headers = [httparse::EMPTY_HEADER; 48];
        let mut req = httparse::Request::new(&mut headers);
        let httparse::Status::Complete(end) = req.parse(&bytes)? else {
            return Err("invalid header".into());
        };
        let path = req.path.ok_or("path")?;
        let method = req.method.ok_or("method")?;
        let get = |name: &str| {
            req.headers
                .iter()
                .find(|h| h.name.eq_ignore_ascii_case(name))
                .and_then(|h| std::str::from_utf8(h.value).ok())
        };
        if method == "GET" && self.dir.join("updates/latest.json").is_file() {
            if let Some(name) = path.strip_prefix("/v1/updates/") {
                return crate::updates::publish(&self.dir.join("updates"), name, s);
            }
        }
        let token = get("Authorization")
            .and_then(|s| s.strip_prefix("Bearer "))
            .unwrap_or("");
        if matches!(path, "/v1/channel" | "/v1/screen") && method == "GET" {
            if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("unauthorized".into());
            }
            let key = digest(token);
            let (id, name) = Db::open(&self.dir)?
                .users
                .iter()
                .find(|u| u.valid(&key, now()))
                .map(|u| (u.id, u.display().to_owned()))
                .ok_or("unauthorized")?;
            let screen = path == "/v1/screen";
            let channel = get("X-Channel").unwrap_or("0").parse()?;
            let stream = Upgrade(s, Cursor::new(bytes));
            return if screen {
                self.hub.serve(stream, id, channel, key, name)
            } else {
                crate::bridge::bridge(stream, self.voice, id)
            };
        }
        // Reconstruct one bounded request, forwarding only the fields used by accounts.
        if !matches!(method, "GET" | "POST")
            || !matches!(
                path,
                "/v1/owner"
                    | "/v1/check"
                    | "/v1/login"
                    | "/v1/register"
                    | "/v1/logout"
                    | "/v1/voice"
                    | "/v1/channels"
                    | "/v1/me"
                    | "/v1/users"
            )
            || get("Transfer-Encoding").is_some()
        {
            s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")?;
            return Ok(());
        }
        let len: usize = get("Content-Length").unwrap_or("0").parse()?;
        if len > 2048
            || (len > 0
                && !get("Content-Type")
                    .unwrap_or("")
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("application/json"))
        {
            return Err("invalid body".into());
        }
        let channel = get("X-Channel").unwrap_or("0").parse::<usize>()?;
        let mut body = vec![0; len];
        (&bytes[end..]).chain(&mut s).read_exact(&mut body)?;
        let mut peer = TcpStream::connect(("127.0.0.1", self.api))?;
        peer.set_read_timeout(Some(Duration::from_secs(6)))?;
        write!(peer,"{method} {path} HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\nAuthorization: Bearer {token}\r\nX-Channel: {channel}\r\nContent-Type: application/json\r\nContent-Length: {len}\r\n\r\n")?;
        peer.write_all(&body)?;
        io::copy(&mut peer.take(65536), &mut s)?;
        s.conn.send_close_notify();
        s.flush()?;
        Ok(())
    }
}
pub fn start(dir: PathBuf, listener: TcpListener, api: u16, voice: u16, hub: Hub) -> Result<()> {
    let (tls, pin) = crate::identity::load(&dir)?;
    println!("TLS {} SPKI {pin}", listener.local_addr()?);
    let app = Arc::new(Gateway {
        dir,
        tls: Arc::new(tls),
        api,
        voice,
        hub,
    });
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if Arc::strong_count(&app) > 192 {
                continue;
            }
            let app = app.clone();
            let _ = thread::Builder::new().spawn(move || {
                let _ = app.request(stream);
            });
        }
    });
    Ok(())
}
