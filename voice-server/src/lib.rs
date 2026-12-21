//! Single-room relay. One owner drives Room with monotonic time.
use chacha20poly1305::{
    aead::{Aead, Payload},
    KeyInit, XChaCha20Poly1305, XNonce,
};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    time::{Duration, Instant},
};

pub mod chat_wire;
mod opus_wire;
pub use opus_wire::*;
pub type Key = [u8; 32];
pub type Session = [u8; 16];
pub const HELLO: u8 = 1;
pub const JOIN: u8 = 2;
pub const PING: u8 = 3;
pub const MUTE: u8 = 4;
pub const LEAVE: u8 = 5;
pub const AUDIO: u8 = 6;
pub const CHALLENGE: u8 = 7;
pub const ROSTER: u8 = 8;
pub const VOICE: u8 = 9;
pub const PCM: usize = 960;
pub const MAX_PACKET: usize = 1200;
const HEADER: usize = 32;
const SERVER: u64 = 1 << 63;
const TIMEOUT: Duration = Duration::from_secs(10);
const HANDSHAKE: Duration = Duration::from_secs(3);

pub fn random<const N: usize>() -> [u8; N] {
    let mut data = [0; N];
    getrandom::fill(&mut data).expect("system randomness unavailable");
    data
}

pub struct Packet {
    pub id: u32,
    pub session: Session,
    pub seq: u64,
    pub body: Vec<u8>,
}
impl Packet {
    /// Caller must never reuse a session/sequence in the same direction.
    pub fn seal(&self, key: &Key, server: bool) -> Vec<u8> {
        assert!(self.seq < SERVER);
        let mut wire = Vec::with_capacity(HEADER + self.body.len() + 16);
        wire.extend(b"VSR1");
        wire.extend(self.id.to_le_bytes());
        wire.extend(self.session);
        wire.extend((self.seq | if server { SERVER } else { 0 }).to_le_bytes());
        let encrypted = XChaCha20Poly1305::new(key.into())
            .encrypt(
                XNonce::from_slice(&wire[8..]),
                Payload {
                    msg: &self.body,
                    aad: &wire,
                },
            )
            .unwrap();
        wire.extend(encrypted);
        wire
    }
    pub fn open(wire: &[u8], key: &Key, server: bool) -> Option<Self> {
        let id = recipient(wire)?;
        let seq = u64::from_le_bytes(wire[24..32].try_into().ok()?);
        if (seq & SERVER != 0) != server {
            return None;
        }
        let body = XChaCha20Poly1305::new(key.into())
            .decrypt(
                XNonce::from_slice(&wire[8..HEADER]),
                Payload {
                    msg: &wire[HEADER..],
                    aad: &wire[..HEADER],
                },
            )
            .ok()?;
        Some(Self {
            id,
            session: wire[8..24].try_into().ok()?,
            seq: seq & !SERVER,
            body,
        })
    }
}
pub fn recipient(wire: &[u8]) -> Option<u32> {
    if !(HEADER + 17..=MAX_PACKET).contains(&wire.len()) || &wire[..4] != b"VSR1" {
        return None;
    }
    Some(u32::from_le_bytes(wire[4..8].try_into().ok()?))
}

struct Pending {
    addr: SocketAddr,
    sid: Session,
    created: Instant,
}
struct Peer {
    addr: SocketAddr,
    sid: Session,
    last: Instant,
    muted: bool,
    control: u64,
    audio: u64,
    opus: bool,
    seen: u128,
    sent: u64,
    budget: f64,
    refill: Instant,
}
pub type Output = Vec<(SocketAddr, Vec<u8>)>;
pub struct Room {
    keys: BTreeMap<u32, Key>,
    pending: BTreeMap<u32, Pending>,
    peers: BTreeMap<u32, Peer>,
    capacity: usize,
    batch: PendingAudio,
}
impl Room {
    pub fn new(keys: BTreeMap<u32, Key>) -> Result<Self, &'static str> {
        if keys.is_empty() || keys.len() > 32 || keys.contains_key(&0) {
            return Err("expected 1..32 nonzero user IDs");
        }
        let mut seen = std::collections::HashSet::new();
        if !keys.values().all(|k| seen.insert(k)) {
            return Err("duplicate key");
        }
        Ok(Self {
            keys,
            pending: BTreeMap::new(),
            peers: BTreeMap::new(),
            capacity: 32,
            batch: PendingAudio::default(),
        })
    }
    fn send(&mut self, id: u32, body: Vec<u8>, out: &mut Output) {
        let peer = self.peers.get_mut(&id).unwrap();
        peer.sent += 1;
        let pkt = Packet {
            id,
            session: peer.sid,
            seq: peer.sent,
            body,
        };
        out.push((peer.addr, pkt.seal(&self.keys[&id], true)));
    }
    fn roster(&mut self, only: Option<u32>, out: &mut Output) {
        if only.is_none() {
            self.discard_batch();
        }
        let mut body = vec![if self.opus_ready() {
            OPUS_ROSTER
        } else {
            ROSTER
        }];
        for (&id, p) in &self.peers {
            body.extend(id.to_le_bytes());
            body.push(p.muted as u8);
        }
        let ids: Vec<_> = self
            .peers
            .keys()
            .copied()
            .filter(|id| only.is_none() || Some(*id) == only)
            .collect();
        for id in ids {
            self.send(id, body.clone(), out);
        }
    }
    pub fn expire(&mut self, now: Instant) -> Output {
        self.pending
            .retain(|_, p| now.duration_since(p.created) < HANDSHAKE);
        let count = self.peers.len();
        self.peers
            .retain(|_, p| now.duration_since(p.last) < TIMEOUT);
        let mut out = vec![];
        if count != self.peers.len() {
            self.roster(None, &mut out);
        }
        self.drain_due(now, &mut out);
        out
    }
    pub fn receive(&mut self, addr: SocketAddr, wire: &[u8], now: Instant) -> Output {
        let mut out = self.expire(now);
        if let Some(packet) = recipient(wire).and_then(|id| {
            let key = self.keys.get(&id)?;
            if let Some(peer) = self.peers.get(&id).filter(|p| p.opus && p.addr == addr) {
                if let Some(p) = Packet::open_audio(wire, key, false, peer.sid) {
                    return Some(p);
                }
            }
            Packet::open(wire, key, false)
        }) {
            self.handle(addr, packet, now, &mut out);
        }
        out
    }
    fn handle(&mut self, addr: SocketAddr, p: Packet, now: Instant, out: &mut Output) {
        let id = p.id;
        if p.seq == 0 && p.body == [HELLO] {
            if self
                .pending
                .get(&id)
                .is_some_and(|x| now.duration_since(x.created) < Duration::from_millis(250))
            {
                return;
            }
            let sid = random();
            self.pending.insert(
                id,
                Pending {
                    addr,
                    sid,
                    created: now,
                },
            );
            let mut body = vec![CHALLENGE];
            body.extend(p.session);
            out.push((
                addr,
                Packet {
                    id,
                    session: sid,
                    seq: 0,
                    body,
                }
                .seal(&self.keys[&id], true),
            ));
            return;
        }
        if p.seq == 1 && matches!(p.body.as_slice(), [JOIN, 0..=1]) {
            if !self
                .pending
                .get(&id)
                .is_some_and(|x| x.addr == addr && x.sid == p.session)
            {
                return;
            }
            if self.peers.len() >= self.capacity && !self.peers.contains_key(&id) {
                return;
            }
            self.pending.remove(&id);
            self.peers.insert(
                id,
                Peer {
                    addr,
                    sid: p.session,
                    last: now,
                    muted: p.body[1] != 0,
                    control: 1,
                    audio: 1,
                    opus: false,
                    seen: 1,
                    sent: 0,
                    budget: 20.,
                    refill: now,
                },
            );
            self.roster(None, out);
            return;
        }
        let Some(peer) = self.peers.get_mut(&id) else {
            return;
        };
        if addr != peer.addr || p.session != peer.sid || p.seq <= peer.control {
            return;
        }
        match p.body.as_slice() {
            [CAP_OPUS] => {
                peer.control = p.seq;
                if !peer.opus {
                    peer.opus = true;
                    self.roster(None, out);
                } else {
                    self.roster(Some(id), out);
                }
            }
            [OPUS_PAIR, pair @ ..] if peer.opus && !peer.muted && pair.len() == PAIR_SIZE => {
                if p.seq > peer.audio {
                    let gap = p.seq - peer.audio;
                    peer.seen = if gap >= 128 {
                        1
                    } else {
                        (peer.seen << gap) | 1
                    };
                    peer.audio = p.seq;
                } else {
                    let age = peer.audio - p.seq;
                    if age >= 128 || peer.seen & (1 << age) != 0 {
                        return;
                    }
                    peer.seen |= 1 << age;
                }
                peer.budget =
                    (peer.budget + now.duration_since(peer.refill).as_secs_f64() * 100.).min(20.);
                peer.refill = now;
                if peer.budget < 2. {
                    return;
                }
                peer.budget -= 2.;
                peer.last = now;
                if self.opus_ready() {
                    self.enqueue_pair(id, pair, now, out);
                }
            }
            [AUDIO, frame @ ..] if frame.len() == 4 + PCM && p.seq > peer.audio => {
                peer.audio = p.seq;
                peer.seen = u128::MAX;
                if peer.muted {
                    return;
                }
                peer.budget =
                    (peer.budget + now.duration_since(peer.refill).as_secs_f64() * 100.).min(20.);
                peer.refill = now;
                if peer.budget < 1. {
                    return;
                }
                peer.budget -= 1.;
                peer.last = now;
                let mut body = vec![VOICE];
                body.extend(id.to_le_bytes());
                body.extend(frame);
                let ids: Vec<_> = self
                    .peers
                    .keys()
                    .copied()
                    .filter(|&other| other != id)
                    .collect();
                for other in ids {
                    self.send(other, body.clone(), out);
                }
            }
            [PING] | [MUTE, 0..=1] => {
                peer.control = p.seq;
                peer.last = now;
                if p.body[0] == MUTE {
                    peer.muted = p.body[1] != 0;
                    self.roster(None, out)
                } else {
                    self.roster(Some(id), out)
                }
            }
            [LEAVE] => {
                self.peers.remove(&id);
                self.roster(None, out);
            }
            _ => {}
        }
    }
}

impl Room {
    /// Account mode starts without any authorized UDP credentials.
    pub fn limited(capacity: usize) -> Self {
        Self {
            capacity,
            ..Self::managed()
        }
    }
    pub fn session(&self, id: u32) -> Option<Session> {
        self.peers.get(&id).map(|p| p.sid)
    }
    pub fn sessions(&self) -> impl Iterator<Item = (u32, Session)> + '_ {
        self.peers.iter().map(|(id, p)| (*id, p.sid))
    }
    pub fn managed() -> Self {
        Self {
            keys: BTreeMap::new(),
            pending: BTreeMap::new(),
            peers: BTreeMap::new(),
            capacity: 32,
            batch: PendingAudio::default(),
        }
    }
    /// Replacing a credential invalidates both handshakes and active peers.
    pub fn authorize(&mut self, id: u32, key: Option<Key>) -> Output {
        assert!(id != 0);
        self.pending.remove(&id);
        self.keys.remove(&id);
        if let Some(k) = key {
            self.keys.insert(id, k);
        }
        let mut out = vec![];
        if self.peers.remove(&id).is_some() {
            self.roster(None, &mut out);
        }
        out
    }
}
pub mod invitation;
pub mod screen;
