//! One broadcaster per room. Only explicit PUB5 broadcasts can cross voice channels.
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Condvar,
};
mod transcode;

use voice_server::chat_wire::{Broadcast, Feed, Query};
#[derive(Default)]
struct Signal(Mutex<u64>, Condvar);
impl Signal {
    fn wake(&self) {
        let mut n = self.0.lock().unwrap();
        *n = n.wrapping_add(1);
        self.1.notify_all();
    }
    fn generation(&self) -> u64 {
        *self.0.lock().unwrap()
    }
    fn wait(&self, last: u64, remaining: Duration) {
        drop(
            self.1
                .wait_timeout_while(self.0.lock().unwrap(), remaining, |v| *v == last),
        );
    }
}
struct Route {
    room: usize,
    session: Session,
    sid: Session,
    active: Arc<AtomicBool>,
    publish: bool,
}

use crate::channels::Directory;
use std::{
    collections::{BTreeMap, HashMap},
    net::{SocketAddr, UdpSocket},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use tungstenite::{accept_with_config, protocol::WebSocketConfig, Message};
use voice_server::{
    screen::{layer, layer_rate, Link, CAPS, MAX_VIDEO_KBPS},
    Session,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const SECOND: Duration = Duration::from_secs(1);

struct Peer {
    _seat: crate::resources::Seat,
    session: Session,
    joined: usize,
    active: Arc<AtomicBool>,
    compressed: bool,
    link: Link,
    addr: Option<SocketAddr>,
    seen: Instant,
    heartbeat: Instant,
    quality: u8,
    sampled: Instant,
    tier: usize,
}
impl Peer {
    fn live(&self) -> bool {
        self.seen.elapsed() < SECOND * 4
            && self.heartbeat.elapsed() < SECOND * 5
            && self.addr.is_some()
    }
}
struct Renditions {
    pool: transcode::Pool,
    codec: transcode::Codec,
    wanted: u8,
    failed: u8,
    input: voice_server::screen::Join,
    pending: BTreeMap<u32, (Instant, Vec<u8>)>,
    expected: u32,
    encoder: Option<transcode::Encoder>,
    sequence: [u32; CAPS.len()],
    profile: [u8; 2],
}
impl Renditions {
    fn new(pool: transcode::Pool, profile: [u8; 2], codec: transcode::Codec) -> Self {
        Self {
            pool,
            codec,
            wanted: 0,
            failed: 0,
            input: Default::default(),
            pending: Default::default(),
            expected: 0,
            encoder: None,
            sequence: [1; CAPS.len()],
            profile,
        }
    }

    fn demand(&mut self, counts: [u64; CAPS.len()]) {
        let wanted = counts.iter().enumerate().fold(0, |mask, (tier, count)| {
            mask | if *count > 0 { 1 << tier } else { 0 }
        }) & transcode::VIDEO_MASK;
        if wanted != self.wanted {
            self.wanted = wanted;
            self.failed = 0;
            if wanted == 0 {
                self.encoder = None;
                self.pending.clear();
                self.input = Default::default();
                self.expected = 0;
            }
        }
    }

    fn emit(&mut self, i: usize, frame: &[u8], send: &mut impl FnMut(usize, &[u8])) {
        let seq = self.sequence[i];
        self.sequence[i] = seq.wrapping_add(1).max(1);
        let _ = voice_server::screen::split(seq, frame, |packet| {
            send(i, packet);
            Ok(())
        });
    }

    fn fragment(&mut self, packet: &[u8], send: &mut impl FnMut(usize, &[u8])) {
        if self.wanted == 0 {
            return;
        }
        for _ in 0..24 {
            let Some(encoder) = self.encoder.as_ref() else {
                break;
            };
            if encoder.failed.load(Ordering::Acquire) {
                self.failed |= encoder.mask;
                self.encoder = None;
                break;
            }
            match encoder.output.try_recv() {
                Ok((tier, frame)) if self.wanted & (1 << tier) != 0 => {
                    self.emit(tier, &frame, send)
                }
                Ok(_) => (),
                Err(_) => break,
            }
        }
        if let Some((sequence, frame)) = self.input.push(packet) {
            if sequence >= self.expected {
                if self.expected == 0 {
                    self.expected = sequence;
                }
                self.pending.insert(sequence, (Instant::now(), frame));
            }
        }
        while let Some((&sequence, (received, _))) = self.pending.first_key_value() {
            if sequence != self.expected
                && self.pending.len() < 8
                && received.elapsed() < Duration::from_millis(45)
            {
                break;
            }
            let (_, (_, frame)) = self.pending.pop_first().unwrap();
            self.expected = sequence.saturating_add(1);
            self.frame(&frame, send);
        }
    }

    fn frame(&mut self, frame: &[u8], send: &mut impl FnMut(usize, &[u8])) {
        if matches!(frame.first(), Some(b'A' | b'C')) {
            for i in 2..CAPS.len() {
                if (self.wanted & !self.failed) & (1 << i) != 0 {
                    self.emit(i, frame, send);
                }
            }
            return;
        }
        let key = matches!(frame.first(), Some(b'I' | b'J'));
        if key
            && self.wanted != self.failed
            && self.encoder.as_ref().map(|worker| worker.mask) != Some(self.wanted & !self.failed)
        {
            self.encoder = None;
            let mask = self.wanted & !self.failed;
            match self.pool.start(mask, self.profile, self.codec) {
                Ok(worker) => self.encoder = Some(worker),
                Err(err) => {
                    eprintln!("screen transcode unavailable: {err}");
                    self.failed |= mask;
                }
            }
        }
        if let Some(encoder) = self.encoder.as_mut() {
            if !encoder.push(frame) {
                self.failed |= encoder.mask;
                self.encoder = None;
            }
        }
    }
}

#[derive(Default)]
struct Room {
    target: crate::resources::Target,
    renditions: Option<Renditions>,
    credit: [f64; CAPS.len()],
    refill: [Option<Instant>; CAPS.len()],
    ceiling: u32,
    failed: u8,
    budget: u64,
    ended: Arc<std::sync::atomic::AtomicBool>,
    host: Option<u32>,
    global: bool,
    name: String,
    quality: [u8; 2],
    peers: HashMap<u32, Peer>,
}
impl Room {
    fn prune(&mut self, d: &Directory, _ch: usize) {
        self.peers.retain(|id, p| {
            p.active.load(Ordering::Relaxed) && d.get(*id) == Some((p.joined, p.session))
        });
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
        let Some(mut body) = p.link.open(b) else {
            return;
        };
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
        if self.host != Some(id) || !p.live() || p.addr != Some(from) {
            return;
        }
        // Only the authenticated publisher can tag an uplink fragment. Downstream
        // is the original D wire format with one contiguous sequence per tier.
        let tier = match body.first() {
            Some(b'D') => 0,
            Some(tag @ 0x81..=0x84) if self.ceiling != 0 => usize::from(tag & 7),
            _ => return,
        };
        body[0] = b'D';
        if let Some(mut renditions) = self.renditions.take() {
            if tier == 0 {
                self.forward(policy, s, 0, &body);
                renditions.fragment(&body, &mut |i, packet| self.forward(policy, s, i, packet));
            }
            self.renditions = Some(renditions);
        } else {
            self.forward(policy, s, tier, &body);
        }
    }

    fn forward(
        &mut self,
        policy: &crate::resources::Policy,
        s: &UdpSocket,
        tier: usize,
        body: &[u8],
    ) {
        let now = Instant::now();
        let allowed = policy.allowance();
        let extra = self.budget.saturating_sub(allowed);
        let allowance = if self.ceiling == 0 {
            allowed.min(u64::from(MAX_VIDEO_KBPS) * 4 / 3 + 240)
        } else {
            (allowed + extra).min(u64::from(layer_rate(tier, self.ceiling)) * 4 / 3 + 240)
        };
        let rate = allowance as f64 * 125.;
        let elapsed = self.refill[tier]
            .replace(now)
            .map_or(1., |t| now.duration_since(t).as_secs_f64());
        let credit = &mut self.credit[tier];
        *credit = (*credit + elapsed * rate).min(rate);
        let bytes = (body.len() + 48 + 28) as f64;
        if *credit < bytes {
            return;
        }
        *credit -= bytes;
        for (&other, dest) in &mut self.peers {
            if self.host != Some(other) && dest.tier == tier && dest.live() {
                if let Ok(n) = s.send_to(&dest.link.seal(body), dest.addr.unwrap()) {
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
    transcode: Option<transcode::Pool>,
    grants: crate::api::Grants,
    routes: Arc<Mutex<HashMap<u32, Route>>>,
    signal: Arc<Signal>,
    rooms: Arc<Vec<(Mutex<Room>, std::sync::Condvar)>>,
}
// One UDP socket receives all screen streams. Allow bursts from large keyframes
// without changing the voice socket or the system-wide receive default.
#[cfg(target_os = "linux")]
mod screen_queue {
    use std::{io, net::UdpSocket, os::fd::AsRawFd};

    // Linux reports twice the requested SO_RCVBUF, including kernel accounting.
    const TARGET: i32 = 4 * 1024 * 1024;

    fn size(socket: &UdpSocket) -> io::Result<i32> {
        let mut bytes = 0i32;
        let mut len = size_of::<i32>() as libc::socklen_t;
        // SAFETY: the socket is borrowed and both output pointers are valid for this call.
        let result = unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                (&raw mut bytes).cast(),
                &mut len,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(bytes)
    }

    pub(super) fn tune(socket: &UdpSocket) -> io::Result<i32> {
        let current = size(socket)?;
        if current >= TARGET {
            return Ok(current);
        }
        let request = TARGET / 2;
        // SAFETY: SO_RCVBUF consumes a single int synchronously on this live socket.
        let result = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                (&raw const request).cast(),
                size_of::<i32>() as libc::socklen_t,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        size(socket)
    }

    #[test]
    fn only_the_screen_socket_changes() {
        let voice = UdpSocket::bind("127.0.0.1:0").unwrap();
        let screen = UdpSocket::bind("127.0.0.1:0").unwrap();
        let original = size(&voice).unwrap();
        let max: i32 = std::fs::read_to_string("/proc/sys/net/core/rmem_max")
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let expected = original.max(TARGET.min(max.saturating_mul(2)));
        assert_eq!(tune(&screen).unwrap(), expected);
        assert_eq!(size(&screen).unwrap(), expected);
        assert_eq!(size(&voice).unwrap(), original);
    }
}

impl Hub {
    pub fn start(directory: Directory, grants: crate::api::Grants, s: UdpSocket) -> Self {
        #[cfg(target_os = "linux")]
        match screen_queue::tune(&s) {
            Ok(bytes) => eprintln!("screen UDP receive buffer: {bytes} bytes"),
            Err(e) => eprintln!("cannot resize screen UDP receive buffer: {e}"),
        }
        let hub = Self {
            rooms: Arc::new((0..32).map(|_| Default::default()).collect()),
            directory,
            transcode: transcode::Pool::from_env(),
            grants,
            routes: Default::default(),
            signal: Default::default(),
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
                let Some(ch) = h
                    .routes
                    .lock()
                    .unwrap()
                    .get(&id)
                    .filter(|route| route.sid == buf[8..24])
                    .map(|r| r.room)
                else {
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
                    h.signal.wake();
                }
            }
        });
        hub
    }
    fn feed(&self, joined: usize) -> Result<Feed> {
        let mut streams = Vec::new();
        let changed = self.directory.renamed.read().unwrap();
        let aliases = changed
            .iter()
            .filter(|(id, _)| self.directory.get(**id).is_some_and(|(ch, _)| ch == joined))
            .map(|(&id, n)| (id, n.clone()))
            .collect();
        let rooms = self.directory.config.read().unwrap();
        for (channel, c) in rooms.iter().enumerate() {
            let mut room = self.rooms[channel].0.lock().unwrap();
            room.prune(&self.directory, channel);
            let host = room.visible();
            if host != 0 && (joined == channel || room.global) {
                streams.push(Broadcast {
                    host,
                    channel,
                    room: c.name.clone(),
                    name: changed.get(&host).unwrap_or(&room.name).clone(),
                });
            }
        }
        drop(rooms);
        Ok(Feed {
            aliases,
            streams,
            head: self.directory.chat.head(joined)?,
        })
    }
    pub fn serve(
        &self,
        tcp: crate::gateway::Upgrade,
        id: u32,
        requested: usize,
        key: voice_server::Key,
        name: String,
    ) -> Result<()> {
        let (joined, session) = self.directory.get(id).ok_or("not joined")?;
        let valid = || {
            self.directory.get(id) == Some((joined, session))
                && self.grants.owns(id, joined, session, &key)
        };
        if requested != joined || !valid() {
            return Err("wrong channel".into());
        }
        let config = WebSocketConfig::default()
            .write_buffer_size(0)
            .read_buffer_size(4096)
            .max_message_size(Some(4096))
            .max_frame_size(Some(4096));
        let mut ws = accept_with_config(tcp, Some(config)).map_err(|_| "upgrade failed")?;
        let Message::Binary(mode) = ws.read()? else {
            return Ok(());
        };
        if !valid() {
            return Ok(());
        }
        if mode.as_ref() == b"FEED5" {
            let mut previous = None;
            let mut sent = Instant::now();
            while valid() {
                let generation = self.signal.generation();
                let next = self.feed(joined)?;
                if !valid() {
                    break;
                }
                if previous.as_ref() != Some(&next) || sent.elapsed() >= SECOND * 3 {
                    ws.send(Message::binary(serde_json::to_vec(&next)?))?;
                    previous = Some(next);
                    sent = Instant::now();
                }
                self.signal
                    .wait(generation, (SECOND * 3).saturating_sub(sent.elapsed()));
            }
            return Ok(());
        }
        if let Some(body) = mode.strip_prefix(b"CHAT5") {
            let query: Query = serde_json::from_slice(body)?;
            let post = matches!(query, Query::Say(_));
            if !valid() {
                return Ok(());
            }
            let result = self.directory.chat.query(joined, id, &name, query);
            if post && result.is_ok() {
                self.signal.wake()
            }
            if valid() {
                ws.send(Message::binary(serde_json::to_vec(&result)?))?;
            }
            return Ok(());
        }
        let (mode, cap_mbps) =
            if mode.len() == 9 && (mode.starts_with(b"SUB5") || mode.starts_with(b"SUB6")) {
                (&mode[..8], mode[8])
            } else {
                (&mode[..], 0)
            };
        let cross = mode
            .strip_prefix(b"SUB5")
            .or_else(|| mode.strip_prefix(b"SUB6"))
            .and_then(|b| b.try_into().ok())
            .map(u32::from_le_bytes);
        let ch = if let Some(host) = cross {
            let Some((ch, _)) = self.directory.get(host) else {
                ws.send(Message::binary(b"NONE".to_vec()))?;
                return Ok(());
            };
            ch
        } else {
            joined
        };
        let (room, changed) = &self.rooms[ch];
        let cap = self
            .directory
            .config
            .read()
            .unwrap()
            .get(ch)
            .ok_or("removed")?
            .clone();
        // Presence is read-only. Never allocate a media ticket or count as a viewer.
        let push = mode == b"LIVE";
        if push || mode == b"INFO" {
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
            .or_else(|| mode.strip_prefix(b"SUB5"))
            .or_else(|| mode.strip_prefix(b"SUB6"))
            .and_then(|v| v.try_into().ok())
            .map(u32::from_le_bytes);
        let mut profile = [108, 60];
        let hevc = mode.starts_with(b"PUB6");
        let both_codecs = mode.starts_with(b"SUB6");
        let global = mode.len() == 6 && (mode.starts_with(b"PUB5") || hevc);
        if hevc && self.transcode.is_none() {
            ws.send(Message::binary(b"CODEC".to_vec()))?;
            return Ok(());
        }
        let publish = match mode {
            [b'P', b'U', b'B', b'5' | b'6', height @ (72 | 108), fps @ (30 | 60)]
                if u16::from(*height) * 10 <= cap.height && u16::from(*fps) <= cap.fps =>
            {
                profile = [*height, *fps];
                true
            }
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
        let active = Arc::new(AtomicBool::new(true));
        {
            let mut r = room.lock().unwrap();
            r.prune(&self.directory, ch);
            if !valid()
                || (ch != joined && !r.global)
                || r.host == Some(id)
                || (r.peers.contains_key(&id) && cross.is_none())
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
            let codec = if publish && hevc {
                transcode::Codec::Hevc
            } else {
                r.renditions
                    .as_ref()
                    .map_or(transcode::Codec::H264, |r| r.codec)
            };
            if !publish && codec == transcode::Codec::Hevc && !both_codecs {
                drop(r);
                ws.send(Message::binary(b"CODEC".to_vec()))?;
                return Ok(());
            }
            if cap_mbps != 0 && r.ceiling == 0 {
                drop(r);
                ws.send(Message::binary(b"OLD".to_vec()))?;
                return Ok(());
            }
            let tier = layer(cap_mbps, r.ceiling).ok_or("invalid stream cap")?;
            let Some(seat) = self.directory.policy.admit(publish) else {
                drop(r);
                ws.send(Message::binary(b"LIMIT".to_vec()))?;
                return Ok(());
            };
            {
                let mut routes = self.routes.lock().unwrap();
                if let Some(prev) = routes.get(&id) {
                    if prev.publish && prev.session == session && prev.room != ch {
                        return Err("already publishing".into());
                    }
                    prev.active.store(false, Ordering::Relaxed);
                }
                routes.insert(
                    id,
                    Route {
                        room: ch,
                        session,
                        sid,
                        active: active.clone(),
                        publish,
                    },
                );
            }
            if publish {
                r.global = global;
                r.name = name;
                r.quality = profile;
                r.host = Some(id);
                if global {
                    if let Some(pool) = self.transcode.clone() {
                        r.ceiling = MAX_VIDEO_KBPS;
                        r.renditions = Some(Renditions::new(pool, profile, codec));
                    }
                }
            }
            if global || cross.is_some() || mode.len() == 5 || mode.starts_with(b"SUB4") {
                ticket.extend(r.quality);
            }
            if both_codecs {
                ticket.push(if codec == transcode::Codec::Hevc {
                    2
                } else {
                    1
                });
            }
            ended = r.ended.clone();
            r.peers.insert(
                id,
                Peer {
                    tier,
                    _seat: seat,
                    session,
                    joined,
                    active: active.clone(),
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
                if !valid() || !active.load(Ordering::Relaxed) {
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
                    let tier = peer.tier;
                    let failure = r.renditions.as_ref().map_or(r.failed, |r| r.failed);
                    if !publish && failure & (1 << tier) != 0 {
                        drop(r);
                        ws.send(Message::binary(b"FULL".to_vec()))?;
                        return Ok(());
                    }
                    let mut demand = [0u64; CAPS.len()];
                    let mut compressed = true;
                    let mut worst = 0;
                    for (k, p) in &r.peers {
                        if Some(*k) != r.host && p.live() {
                            demand[p.tier] += 1;
                            compressed &= p.compressed;
                            reply[1] = u8::saturating_add(reply[1], 1);
                            if p.sampled.elapsed() < SECOND * 3 {
                                worst = worst.max(p.quality)
                            }
                        }
                    }
                    if let Some(renditions) = r.renditions.as_mut() {
                        renditions.demand(demand);
                    }
                    if publish && matches!(b[0], b'r' | b's' | b't') {
                        reply.push(worst);
                        if b[0] != b'r' {
                            reply.push(compressed as u8);
                            if b[0] == b't' {
                                let want = r.quality;
                                // Distinct lengths from legacy t + 4*N roster bytes.
                                let layers = matches!(b.as_ref(), [b't', b'L', _]);
                                let ceiling = MAX_VIDEO_KBPS;
                                if r.renditions.is_some() {
                                    r.budget = stream_budget(
                                        self.directory.policy.allowance(),
                                        demand,
                                        ceiling,
                                    );
                                    reply[2] = 0;
                                    reply.extend((ceiling as u16).to_le_bytes());
                                    reply.extend(want);
                                    if layers {
                                        reply.push(u8::from(reply[1] > 0));
                                    }
                                    drop(r);
                                    ws.send(Message::binary(reply))?;
                                    continue;
                                }
                                r.ceiling = if layers { ceiling } else { 0 };
                                r.failed = if layers { b[b.len() - 1] & 31 } else { 0 };
                                let allowance = self.directory.policy.allowance();
                                r.budget = if layers {
                                    stream_budget(allowance, demand, ceiling)
                                } else {
                                    allowance
                                };
                                let budget = r.budget;
                                let (rate, profile) = r.target.choose(want, budget, Instant::now());
                                // Older publishers interpret rate as a per-layer limit.
                                // Bound their sum without counting same-tier viewers twice.
                                let rate = if layers {
                                    rate.min(source_limit(demand))
                                } else {
                                    rate
                                };
                                reply.extend(rate.to_le_bytes());
                                reply.extend(profile);
                                if layers {
                                    reply[2] = 0; // A viewer's loss must not throttle another stream.
                                    let mut mask = 0u8;
                                    for (i, &n) in demand.iter().enumerate() {
                                        if n > 0 {
                                            mask |= 1 << i;
                                        }
                                    }
                                    reply.push(mask);
                                }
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
        let mut routes = self.routes.lock().unwrap();
        if routes.get(&id).is_some_and(|route| route.sid == sid) {
            routes.remove(&id);
        }
        drop(routes);
        if publish {
            self.signal.wake()
        }
        result
    }
}

// Split the sender budget equally among active encoders, redistributing
// unused capacity from smaller tiers first. CAPS is in descending order.
fn source_limit(demand: [u64; CAPS.len()]) -> u16 {
    let mut remaining = MAX_VIDEO_KBPS;
    let mut n = demand.iter().filter(|&&v| v != 0).count() as u32;
    for i in (0..CAPS.len()).rev() {
        if demand[i] == 0 {
            continue;
        }
        let share = remaining / n;
        let cap = layer_rate(i, MAX_VIDEO_KBPS);
        if cap >= share {
            return share as u16;
        }
        remaining -= cap;
        n -= 1;
    }
    MAX_VIDEO_KBPS as u16
}

#[test]
fn combined_source_budget() {
    for mask in 0..32u8 {
        let demand = std::array::from_fn(|i| if mask & (1 << i) == 0 { 0 } else { 9 });
        let rate = u32::from(source_limit(demand));
        let sum: u32 = (0..CAPS.len())
            .filter(|&i| demand[i] != 0)
            .map(|i| layer_rate(i, rate))
            .sum();
        assert!(sum <= MAX_VIDEO_KBPS);
    }
    assert_eq!(source_limit([12, 0, 0, 0, 0]), 20_000);
    assert_eq!(source_limit([2, 0, 0, 0, 8]), 16_000);
    assert_eq!(source_limit([1, 0, 1, 1, 1]), 5333);
}

// Redistribute only this room's budget. A 4 Mbps receiver cannot reserve
// the same egress as an original-quality receiver while the latter is starved.
fn stream_budget(per_viewer: u64, demand: [u64; CAPS.len()], ceiling: u32) -> u64 {
    let mut count = demand.iter().sum::<u64>();
    let mut budget = count * per_viewer;
    for tier in (1..CAPS.len()).rev() {
        if count == 0 {
            break;
        }
        let cost = u64::from(layer_rate(tier, ceiling)) * 4 / 3 + 240;
        if cost >= budget / count {
            break;
        }
        budget -= cost * demand[tier];
        count -= demand[tier];
    }
    if count == 0 {
        per_viewer
    } else {
        budget / count
    }
}

#[test]
fn limited_subscriptions_only_use_their_own_budget() {
    assert!(stream_budget(35_000, [1; 5], 50_000) > 67_000);
    assert_eq!(stream_budget(3000, [1; 5], 50_000), 3000);
    assert_eq!(stream_budget(16000, [2, 0, 0, 0, 0], 12000), 16000);
}

#[cfg(test)]
mod hardware_test;
