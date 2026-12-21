//! Portable VSR1 client, transport and bounded playback queues.
pub mod microphone;
pub mod monitor;
mod opus;
mod returned;
pub mod volume;
use std::{
    collections::{BTreeMap, VecDeque},
    io,
    net::{SocketAddr, UdpSocket},
    time::{Duration, Instant},
};
use voice_server::*;
pub type Frame = [f32; 480];
pub type Members = BTreeMap<u32, bool>;
pub type Names = BTreeMap<u32, String>;
pub fn key(hex: &str) -> Option<Key> {
    if hex.len() != 64 || !hex.bytes().all(|x| x.is_ascii_hexdigit()) {
        return None;
    }
    Some(std::array::from_fn(|i| {
        u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()
    }))
}
pub fn users(data: &serde_json::Value) -> Names {
    data.as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| {
            Some((
                u["id"].as_u64()?.try_into().ok()?,
                u["name"].as_str()?.to_owned(),
            ))
        })
        .collect()
}
#[cfg(not(target_os = "ios"))]
mod b4;
#[cfg(all(feature = "memory-diag", windows))]
pub use b4::model_mapping;
#[cfg(not(target_os = "ios"))]
pub use b4::{Denoiser, LOOKAHEAD_FRAMES};

#[derive(Default)]
struct Track {
    returned: returned::Detector,
    opus: Option<Box<opus::Stream>>,
    gain: Option<volume::Gain>,
    frames: VecDeque<(u32, Frame)>,
    last: Option<(u32, Instant)>,
}
impl Track {
    fn push(&mut self, num: u32, f: Frame) {
        if let Some((n, t)) = self.last {
            if t.elapsed() < Duration::from_millis(300) && num.wrapping_sub(n) as i32 <= 0 {
                return;
            }
        }
        if self.frames.len() >= 4 {
            self.frames.pop_front();
        }
        self.frames.push_back((num, f));
        self.last = Some((num, Instant::now()));
    }
}
#[derive(Default)]
struct Window {
    top: u64,
    bits: u128,
}
impl Window {
    fn accept(&mut self, n: u64) -> bool {
        if n == 0 {
            return false;
        }
        if n > self.top {
            let gap = n - self.top;
            self.bits = if gap >= 128 { 0 } else { self.bits << gap };
            self.top = n;
        }
        let age = self.top - n;
        if age >= 128 || self.bits & (1 << age) != 0 {
            return false;
        }
        self.bits |= 1 << age;
        true
    }
}
pub trait Transport: Send {
    fn send(&self, packet: &[u8]) -> io::Result<()>;
    fn recv(&self, buf: &mut [u8]) -> io::Result<usize>;
    fn connected(&self) -> io::Result<()>;
}
impl Transport for UdpSocket {
    fn send(&self, p: &[u8]) -> io::Result<()> {
        self.send(p).map(|_| ())
    }
    fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.recv(buf)
    }
    fn connected(&self) -> io::Result<()> {
        self.set_nonblocking(true)
    }
}
pub struct Link {
    socket: Box<dyn Transport>,
    id: u32,
    key: Key,
    sid: Session,
    seq: u64,
    frame: u32,
    seen: Window,
    compressed: bool,
    encoder: Option<Box<opus::Sender>>,
    roster_seq: u64,
    audio_floor: u64,
    last: Instant,
    control: Instant,
    ping: Option<Instant>,
    rtt: Option<Duration>,
    desired: bool,
    pub members: Members,
    tracks: BTreeMap<u32, Track>,
    history: Option<returned::History>,
}
fn timeout() -> io::Error {
    io::ErrorKind::TimedOut.into()
}
impl Link {
    pub fn connect(addr: SocketAddr, id: u32, key: Key, mute: bool) -> io::Result<Self> {
        let s = UdpSocket::bind(if addr.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        })?;
        s.connect(addr)?;
        s.set_read_timeout(Some(Duration::from_millis(900)))?;
        Self::handshake(Box::new(s), id, key, mute)
    }
    pub fn handshake(s: Box<dyn Transport>, id: u32, key: Key, mute: bool) -> io::Result<Self> {
        let now = Instant::now();
        let mut x = Self {
            socket: s,
            id,
            key,
            sid: random(),
            seq: 0,
            frame: 0,
            seen: Window::default(),
            compressed: false,
            encoder: None,
            roster_seq: 0,
            audio_floor: 0,
            last: now,
            control: now,
            ping: None,
            rtt: None,
            desired: mute,
            members: Members::new(),
            tracks: BTreeMap::new(),
            history: None,
        };
        x.send(vec![HELLO])?;
        let mut buf = [0; MAX_PACKET + 1];
        let len = x.socket.recv(&mut buf)?;
        let p = Packet::open(&buf[..len], &key, true).ok_or_else(timeout)?;
        if p.id != id || p.seq != 0 || p.body.first() != Some(&CHALLENGE) || p.body[1..] != x.sid {
            return Err(timeout());
        }
        x.rtt = Some(now.elapsed());
        x.sid = p.session;
        x.send(vec![JOIN, mute as u8])?;
        let len = x.socket.recv(&mut buf)?;
        if !x.consume(&buf[..len]) {
            return Err(timeout());
        }
        x.socket.connected()?;
        x.send(vec![CAP_OPUS])?;
        Ok(x)
    }
    fn send(&mut self, body: Vec<u8>) -> io::Result<()> {
        let pkt = Packet {
            id: self.id,
            session: self.sid,
            seq: self.seq,
            body,
        };
        self.seq += 1;
        let wire = if pkt.body[0] == OPUS_PAIR {
            pkt.seal_audio(&self.key, false)
        } else {
            pkt.seal(&self.key, false)
        };
        self.socket.send(&wire)?;
        Ok(())
    }
    fn consume(&mut self, data: &[u8]) -> bool {
        let Some(p) = Packet::open_audio(data, &self.key, true, self.sid)
            .or_else(|| Packet::open(data, &self.key, true))
        else {
            return false;
        };
        if p.id != self.id || p.session != self.sid || !self.seen.accept(p.seq) {
            return false;
        }
        match p.body.as_slice() {
            [ROSTER | OPUS_ROSTER, rows @ ..] if rows.len() % 5 == 0 && p.seq > self.roster_seq => {
                let members: Members = rows
                    .as_chunks::<5>()
                    .0
                    .iter()
                    .map(|r| (u32::from_le_bytes(r[..4].try_into().unwrap()), r[4] != 0))
                    .collect();
                if !members.contains_key(&self.id) {
                    return false;
                }
                self.last = Instant::now();
                self.roster_seq = p.seq;
                let compressed = p.body[0] == OPUS_ROSTER;
                if compressed != self.compressed || self.members != members {
                    self.audio_floor = p.seq;
                }
                if compressed != self.compressed {
                    self.compressed = compressed;
                    self.encoder = None;
                    self.tracks.clear();
                }
                self.tracks.retain(|id, _| members.get(id) == Some(&false));
                let changed = members != self.members;
                // PING elicits a roster, without a nonce. Ignore unsolicited changes.
                if let Some(sent) = self.ping.take().filter(|_| !changed) {
                    self.rtt = Some(sent.elapsed());
                }
                self.members = members;
                changed
            }
            [BUNDLE, rows @ ..]
                if self.compressed
                    && p.seq > self.audio_floor
                    && rows.len().is_multiple_of(ENTRY_SIZE) =>
            {
                for row in rows.as_chunks::<ENTRY_SIZE>().0 {
                    let src = u32::from_le_bytes(row[..4].try_into().unwrap());
                    if src == self.id || self.members.get(&src) != Some(&false) {
                        continue;
                    }
                    let num = u32::from_le_bytes(row[4..8].try_into().unwrap());
                    let t = self.tracks.entry(src).or_default();
                    let stream = t.opus.get_or_insert_with(Default::default);
                    for (i, f) in row[8..].as_chunks::<OPUS_BYTES>().0.iter().enumerate() {
                        stream.insert(num.wrapping_add(i as u32), *f);
                    }
                }
                false
            }
            [VOICE, bytes @ ..]
                if !self.compressed && p.seq > self.audio_floor && bytes.len() == 8 + PCM =>
            {
                let src = u32::from_le_bytes(bytes[..4].try_into().unwrap());
                if src != self.id && self.members.get(&src) == Some(&false) {
                    let num = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
                    let frame = std::array::from_fn(|i| {
                        i16::from_le_bytes([bytes[8 + i * 2], bytes[9 + i * 2]]) as f32 / 32768.
                    });
                    self.tracks.entry(src).or_default().push(num, frame);
                }
                false
            }
            _ => false,
        }
    }
    pub fn take_rtt(&mut self) -> Option<Duration> {
        self.rtt.take()
    }
    pub fn poll(&mut self, mute: bool) -> io::Result<bool> {
        let mut changed = false;
        let mut buf = [0; MAX_PACKET + 1];
        for _ in 0..128 {
            match self.socket.recv(&mut buf) {
                Ok(n) => changed |= self.consume(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        if self.last.elapsed() > Duration::from_secs(7) {
            return Err(timeout());
        }
        let mismatch = self.members.get(&self.id) != Some(&mute);
        if self.desired != mute
            || (mismatch && self.control.elapsed() >= Duration::from_millis(300))
        {
            self.ping = None;
            self.encoder = None;
            self.desired = mute;
            self.send(vec![MUTE, mute as u8])?;
            self.control = Instant::now();
        } else if self.control.elapsed() >= Duration::from_secs(2) {
            self.ping = Some(Instant::now());
            self.send(vec![PING])?;
            if !self.compressed {
                self.send(vec![CAP_OPUS])?;
            }
            self.control = Instant::now();
        }
        Ok(changed)
    }
    pub fn transmit(&mut self, f: &Frame) -> io::Result<()> {
        if self.desired || self.members.get(&self.id) != Some(&false) {
            return Ok(());
        }
        let n = self.frame;
        self.frame = self.frame.wrapping_add(1);
        if self.compressed {
            if let Some(body) = self
                .encoder
                .get_or_insert_with(Default::default)
                .pair(n, f)?
            {
                self.send(body)?;
            }
        } else {
            let mut body = Vec::with_capacity(5 + PCM);
            body.push(AUDIO);
            body.extend(n.to_le_bytes());
            for v in f {
                body.extend(((v * 32768.).round() as i16).to_le_bytes());
            }
            self.send(body)?;
        }
        if let Some(history) = &mut self.history {
            history.push(f)
        }
        Ok(())
    }
    pub fn uses_opus(&self) -> bool {
        self.compressed
    }
    pub fn reset_capture(&mut self) {
        self.encoder = None;
    }
    fn prepare(&mut self) {
        for t in self.tracks.values_mut() {
            if let Some(stream) = &mut t.opus {
                if let Some(frame) = stream.play() {
                    t.frames.push_back(frame);
                }
            }
        }
    }
    pub fn mix(&mut self) -> Frame {
        self.prepare();
        mix_tracks(&mut self.tracks, None)
    }
    pub fn mix_with(&mut self, levels: &volume::Volumes) -> Frame {
        self.prepare();
        if levels.echo.load(std::sync::atomic::Ordering::Relaxed) {
            let history = self.history.get_or_insert_with(Default::default);
            for t in self.tracks.values_mut() {
                if let Some((_, f)) = t.frames.front_mut() {
                    t.returned.apply(history, f);
                } else {
                    t.returned = Default::default();
                }
            }
        } else if self.history.take().is_some() {
            for t in self.tracks.values_mut() {
                t.returned = Default::default();
            }
        }
        mix_tracks(&mut self.tracks, Some(levels))
    }
}
fn mix_tracks(tracks: &mut BTreeMap<u32, Track>, levels: Option<&volume::Volumes>) -> Frame {
    let mut out = [0f32; 480];
    for (&id, t) in tracks {
        if let Some((_, f)) = t.frames.pop_front() {
            if let Some(level) = levels.and_then(|v| v.peer(id)) {
                let gain = t.gain.get_or_insert_with(|| volume::Gain::new(level));
                gain.update(level);
                for (x, s) in out.iter_mut().zip(f) {
                    *x += gain.unlimited(s);
                }
            } else {
                for (x, s) in out.iter_mut().zip(f) {
                    *x += s;
                }
            }
        }
    }
    out.map(|x| x.clamp(-1., 1.))
}
impl Drop for Link {
    fn drop(&mut self) {
        if self.seq >= 2 {
            let _ = self.send(vec![LEAVE]);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn individual_volume_before_mixing() {
        let mut tracks = BTreeMap::from([(2, Track::default()), (7, Track::default())]);
        let v = volume::Volumes::new([100, 100, 0]);
        v.peer(7).unwrap().set(50);
        for n in 0..3 {
            tracks.get_mut(&2).unwrap().push(n, [0.25; 480]);
            tracks.get_mut(&7).unwrap().push(n, [0.5; 480]);
        }
        assert_eq!(mix_tracks(&mut tracks, Some(&v)), [0.5; 480]);
        v.peer(7).unwrap().set(0);
        assert_eq!(mix_tracks(&mut tracks, Some(&v)), [0.25; 480]);
        v.peer(2).unwrap().set(200);
        assert_eq!(mix_tracks(&mut tracks, Some(&v))[479], 0.5);
    }
    #[test]
    fn replay_window() {
        let mut w = Window::default();
        for n in [1, 3, 2, 140, 139] {
            assert!(w.accept(n));
            assert!(!w.accept(n));
        }
        assert!(!w.accept(4));
    }
    #[test]
    fn bounded_track() {
        let mut t = Track::default();
        for n in 0..8 {
            t.push(n, [0.; 480]);
        }
        t.push(5, [1.; 480]);
        assert_eq!(t.frames.len(), 4);
        assert_eq!(t.frames[0].0, 4);
    }
}
pub mod dedicated;
pub mod wire;
