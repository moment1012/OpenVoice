// One authenticated broadcaster. Only IDs from its current voice roster can subscribe.
use crate::channels::Directory;
use std::{
    collections::HashMap,
    net::{SocketAddr, UdpSocket},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use tungstenite::{accept_with_config, protocol::WebSocketConfig, Message};
use voice_server::{screen::Link, Session};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const SECOND: Duration = Duration::from_secs(1);

struct Peer {
    _seat: crate::resources::Seat,
    session: Session,
    compressed: bool,
    link: Link,
    addr: Option<SocketAddr>,
    seen: Instant,
    heartbeat: Instant,
    quality: u8,
    sampled: Instant,
}
impl Peer {
    fn live(&self) -> bool {
        self.seen.elapsed() < SECOND * 4
            && self.heartbeat.elapsed() < SECOND * 5
            && self.addr.is_some()
    }
}
#[derive(Default)]
struct Room {
    target: crate::resources::Target,
    credit: f64,
    refill: Option<Instant>,
    ended: Arc<std::sync::atomic::AtomicBool>,
    host: Option<u32>,
    quality: [u8; 2],
    peers: HashMap<u32, Peer>,
}
impl Room {
    fn prune(&mut self, d: &Directory, ch: usize) {
        self.peers
            .retain(|id, p| d.get(*id) == Some((ch, p.session)));
        if self.host.is_some_and(|h| !self.peers.contains_key(&h)) {
            *self = Self::default();
        }
    }
    fn visible(&self) -> u32 {
        self.host
            .filter(|h| self.peers.get(h).is_some_and(Peer::live))
            .unwrap_or_default()
    }
    fn packet(
        &mut self,
        policy: &crate::resources::Policy,
        s: &UdpSocket,
        b: &[u8],
        from: SocketAddr,
    ) {
        if b.len() < 49 || b.len() > 1200 {
            return;
        }
        let id = u32::from_le_bytes(b[4..8].try_into().unwrap());
        let Some(p) = self.peers.get_mut(&id) else {
            return;
        };
        let Some(body) = p.link.open(b) else { return };
        if body == b"H" {
            p.seen = Instant::now();
            p.addr = Some(from);

            if let Ok(n) = s.send_to(&p.link.seal(b"H"), from) {
                policy
                    .shared
                    .fetch_add(n as u64 + 28, std::sync::atomic::Ordering::Relaxed);
            }
            return;
        }
        if self.host != Some(id) || !p.live() || p.addr != Some(from) || body.first() != Some(&b'D')
        {
            return;
        }
        // Charge once per stream at its per-viewer rate, allowing IDR bursts.
        let now = Instant::now();
        let rate = policy.allowance() as f64 * 125.;
        let elapsed = self
            .refill
            .replace(now)
            .map_or(1., |t| now.duration_since(t).as_secs_f64());
        self.credit = (self.credit + elapsed * rate).min(rate);
        if self.credit < (b.len() + 28) as f64 {
            return;
        }
        self.credit -= (b.len() + 28) as f64;
        for (&other, dest) in &mut self.peers {
            if id != other && dest.live() {
                if let Ok(n) = s.send_to(&dest.link.seal(&body), dest.addr.unwrap()) {
                    policy
                        .shared
                        .fetch_add(n as u64 + 28, std::sync::atomic::Ordering::Relaxed);
                }
            }
        }
    }
}
#[derive(Clone)]
pub struct Hub {
    pub directory: Directory,
    rooms: Arc<Vec<(Mutex<Room>, std::sync::Condvar)>>,
}
impl Hub {
    pub fn start(directory: Directory, s: UdpSocket) -> Self {
        let hub = Self {
            rooms: Arc::new((0..32).map(|_| Default::default()).collect()),
            directory,
        };
        let h = hub.clone();
        thread::spawn(move || {
            let mut buf = [0; 1201];
            let mut count = vec![0usize; h.rooms.len()];
            let mut start = Instant::now();
            loop {
                let Ok((n, addr)) = s.recv_from(&mut buf) else {
                    continue;
                };
                if n < 49 {
                    continue;
                }
                let id = u32::from_le_bytes(buf[4..8].try_into().unwrap());
                let Some((ch, _)) = h.directory.get(id) else {
                    continue;
                };
                if start.elapsed() >= SECOND {
                    count.fill(0);
                    start = Instant::now();
                }
                count[ch] += 1;
                if count[ch] > 8000 {
                    continue;
                }
                let (lock, changed) = &h.rooms[ch];
                let mut room = lock.lock().unwrap();
                room.prune(&h.directory, ch);
                let before = room.visible();
                room.packet(&h.directory.policy, &s, &buf[..n], addr);
                if before != room.visible() {
                    changed.notify_all();
                }
            }
        });
        hub
    }
    pub fn serve(&self, tcp: crate::gateway::Upgrade, id: u32, requested: usize) -> Result<()> {
        let (ch, session) = self.directory.get(id).ok_or("not joined")?;
        if requested != ch {
            return Err("wrong channel".into());
        }
        let (room, changed) = &self.rooms[ch];
        let valid = || self.directory.get(id) == Some((ch, session));
        let cap = self
            .directory
            .config
            .read()
            .unwrap()
            .get(ch)
            .ok_or("removed")?
            .clone();
        let config = WebSocketConfig::default()
            .write_buffer_size(0)
            .max_message_size(Some(256))
            .max_frame_size(Some(256));
        let mut ws = accept_with_config(tcp, Some(config)).map_err(|_| "upgrade failed")?;
        let Message::Binary(mode) = ws.read()? else {
            return Ok(());
        };
        // Presence is read-only. Never allocate a media ticket or count as a viewer.
        let push = mode.as_ref() == b"LIVE";
        if push || mode.as_ref() == b"INFO" {
            let mut last = None;
            loop {
                let host = {
                    let mut r = room.lock().unwrap();
                    r.prune(&self.directory, ch);
                    if push && last == Some(r.visible()) {
                        r = changed
                            .wait_timeout_while(r, SECOND * 3, |r| last == Some(r.visible()))
                            .unwrap()
                            .0;
                    }
                    r.visible()
                };
                if !valid() {
                    return Ok(());
                }
                // A repeated id doubles as a liveness signal for idle WinHTTP connections.
                ws.send(Message::binary(host.to_le_bytes().to_vec()))?;
                last = Some(host);
                if !push && !matches!(ws.read()?,Message::Binary(b) if b.as_ref()==b"INFO") {
                    return Ok(());
                }
            }
        }
        let expected = mode
            .strip_prefix(b"SUB3")
            .or_else(|| mode.strip_prefix(b"SUB4"))
            .and_then(|v| v.try_into().ok())
            .map(u32::from_le_bytes);
        let mut profile = [108, 60];
        let publish = match mode.as_ref() {
            [b'P', b'U', b'B', height @ (72 | 108), fps @ (30 | 60)]
                if u16::from(*height) * 10 <= cap.height && u16::from(*fps) <= cap.fps =>
            {
                profile = [*height, *fps];
                true
            }
            b"PUB" if cap.height == 1080 && cap.fps == 60 => true,
            b"SUB" => false,
            _ if expected.is_some() => false,
            _ => return Err("bad role".into()),
        };
        let link = Link::new(id);
        let sid = link.sid;
        let mut ticket = link.ticket();
        let ended;
        {
            let mut r = room.lock().unwrap();
            r.prune(&self.directory, ch);
            if !valid()
                || r.peers.contains_key(&id)
                || if publish {
                    r.host.is_some()
                } else {
                    r.host.is_none() || expected.is_some_and(|h| Some(h) != r.host)
                }
            {
                drop(r);
                ws.send(Message::binary(if publish {
                    b"BUSY".as_slice()
                } else {
                    b"NONE".as_slice()
                }))?;
                return Ok(());
            }
            let Some(seat) = self.directory.policy.admit(publish) else {
                drop(r);
                ws.send(Message::binary(b"LIMIT".to_vec()))?;
                return Ok(());
            };
            if publish {
                r.quality = profile;
                r.host = Some(id)
            }
            if mode.len() == 5 || mode.starts_with(b"SUB4") {
                ticket.extend(r.quality);
            }
            ended = r.ended.clone();
            r.peers.insert(
                id,
                Peer {
                    _seat: seat,
                    session,
                    compressed: expected.is_some(),
                    link,
                    addr: None,
                    seen: Instant::now(),
                    heartbeat: Instant::now(),
                    quality: 0,
                    sampled: Instant::now(),
                },
            );
        }
        let result = (|| -> Result<()> {
            ws.send(Message::binary(ticket))?;

            loop {
                let Message::Binary(b) = ws.read()? else {
                    return Ok(());
                };
                if !valid() {
                    return Ok(());
                }
                if publish && b.as_ref() == b"END" {
                    ended.store(true, std::sync::atomic::Ordering::Release);
                    return Ok(());
                }
                if !publish && ended.load(std::sync::atomic::Ordering::Acquire) {
                    ws.send(Message::binary(b"END".to_vec()))?;
                    return Ok(());
                }
                let mut reply = vec![b'K', 0];
                {
                    let mut r = room.lock().unwrap();
                    r.prune(&self.directory, ch);
                    let peer = r
                        .peers
                        .get_mut(&id)
                        .filter(|p| p.link.sid == sid)
                        .ok_or("removed")?;
                    peer.heartbeat = Instant::now();
                    if publish {
                        if !matches!(b.first(), Some(b'R' | b'r' | b's' | b't')) {
                            return Err("bad roster".into());
                        }
                        // The voice relay owns membership, never accept client-provided IDs.
                        changed.notify_all();
                    } else {
                        match b.as_ref() {
                            b"W" => (),
                            [b'W', q @ 0..=3] => {
                                peer.quality = *q;
                                peer.sampled = Instant::now();
                            }
                            _ => return Err("bad request".into()),
                        }
                    }
                    let mut compressed = true;
                    let mut worst = 0;
                    for (k, p) in &r.peers {
                        if Some(*k) != r.host && p.live() {
                            compressed &= p.compressed;
                            reply[1] += 1;
                            if p.sampled.elapsed() < SECOND * 3 {
                                worst = worst.max(p.quality)
                            }
                        }
                    }
                    if publish && matches!(b[0], b'r' | b's' | b't') {
                        reply.push(worst);
                        if b[0] != b'r' {
                            reply.push(compressed as u8);
                            if b[0] == b't' {
                                let want = r.quality;
                                let (rate, profile) = r.target.choose(
                                    want,
                                    self.directory.policy.allowance(),
                                    Instant::now(),
                                );
                                reply.extend(rate.to_le_bytes());
                                reply.extend(profile);
                            }
                        }
                    }
                }
                ws.send(Message::binary(reply))?;
            }
        })();
        let mut r = room.lock().unwrap();
        r.prune(&self.directory, ch);
        if r.peers.get(&id).is_some_and(|p| p.link.sid == sid) {
            if publish {
                *r = Room::default();
                changed.notify_all();
            } else {
                r.peers.remove(&id);
            }
        }
        result
    }
}
