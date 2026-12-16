use std::{
    io,
    net::UdpSocket,
    time::{Duration, Instant},
};
use tungstenite::{accept_with_config, protocol::WebSocketConfig, Error, Message};
use voice_server::MAX_PACKET;
pub fn bridge(
    tcp: crate::gateway::Upgrade,
    port: u16,
    id: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    let config = WebSocketConfig::default()
        .read_buffer_size(4096)
        .write_buffer_size(0)
        .max_message_size(Some(MAX_PACKET))
        .max_frame_size(Some(MAX_PACKET));
    let mut ws = accept_with_config(tcp, Some(config))?;
    ws.get_ref()
        .0
        .sock
        .0
        .set_read_timeout(Some(Duration::from_millis(1)))?;
    let udp = UdpSocket::bind("127.0.0.1:0")?;
    udp.connect(("127.0.0.1", port))?;
    udp.set_nonblocking(true)?;
    let mut buf = [0; MAX_PACKET];
    let mut last = Instant::now();
    while last.elapsed() < Duration::from_secs(12) {
        match ws.read() {
            Ok(Message::Binary(b)) if voice_server::recipient(&b) == Some(id) => {
                udp.send(&b)?;
            }
            Ok(Message::Ping(_) | Message::Pong(_)) => ws.flush()?,
            Err(Error::Io(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            _ => break,
        }
        for _ in 0..128 {
            match udp.recv(&mut buf) {
                Ok(n) => {
                    last = Instant::now();
                    ws.send(Message::binary(buf[..n].to_vec()))?;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e.into()),
            }
        }
    }
    let _ = ws.close(None);
    Ok(())
}
