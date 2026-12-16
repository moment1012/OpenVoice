//! Optional, read-only distribution of independently signed releases.
use crate::Result;
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    time::Duration,
};
pub fn publish(dir: &Path, name: &str, mut s: crate::gateway::Stream) -> Result<()> {
    if name == "events" {
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n")?;
        let mut last = Vec::new();
        for i in 0.. {
            let mut body = Vec::new();
            fs::File::open(dir.join("latest.json"))?
                .take(4097)
                .read_to_end(&mut body)?;
            if body.len() > 4096 {
                return Err("manifest too large".into());
            }
            if body != last {
                let value: serde_json::Value = serde_json::from_slice(&body)?;
                write!(s, "data: {value}\n\n")?;
                last = body;
            } else if i % 15 == 0 {
                s.write_all(b": heartbeat\n\n")?;
            }
            s.flush()?;
            std::thread::sleep(Duration::from_secs(2));
        }
    }
    if name != "latest.json"
        && !name
            .strip_prefix("voice-client-")
            .and_then(|n| n.strip_suffix(".exe"))
            .is_some_and(|n| {
                n.split('.').count() == 3 && n.split('.').all(|v| v.parse::<u32>().is_ok())
            })
    {
        return Err("invalid release".into());
    }
    let mut file = fs::File::open(dir.join(name))?;
    let len = file.metadata()?.len();
    if len > 64 * 1024 * 1024 {
        return Err("package too large".into());
    }
    write!(
        s,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {len}\r\n\r\n"
    )?;
    std::io::copy(&mut file, &mut s)?;
    s.conn.send_close_notify();
    s.flush()?;
    Ok(())
}
