//! VSR1 compressed audio. Reconstruct the authenticated session and high
//! counter bits from the live connection, retaining the full nonce and tag.
use super::*;
pub const CAP_OPUS: u8 = 10;
pub const OPUS_ROSTER: u8 = 11;
pub const OPUS_PAIR: u8 = 12;
pub const BUNDLE: u8 = 13;
pub const OPUS_BYTES: usize = 40;
pub const PAIR_SIZE: usize = 4 + 2 * OPUS_BYTES;
pub const ENTRY_SIZE: usize = 4 + PAIR_SIZE;
const OVERHEAD: usize = 12 + 16;
const BATCH: Duration = Duration::from_millis(8);
const LIMIT: usize = (MAX_PACKET - OVERHEAD - 1) / ENTRY_SIZE;
impl Packet {
    pub fn seal_audio(&self, key: &Key, server: bool) -> Vec<u8> {
        let mut bytes = self.seal(key, server);
        if self.seq <= u32::MAX as u64 {
            bytes.copy_within(24..28, 8);
            bytes.drain(12..32);
        }
        bytes
    }
    pub fn open_audio(data: &[u8], key: &Key, server: bool, sid: Session) -> Option<Self> {
        let n = data.len();
        if server {
            if !(OVERHEAD + 1 + ENTRY_SIZE..=MAX_PACKET).contains(&n)
                || !(n - OVERHEAD - 1).is_multiple_of(ENTRY_SIZE)
            {
                return None;
            }
        } else if n != OVERHEAD + 1 + PAIR_SIZE {
            return None;
        }
        let mut full = [0u8; MAX_PACKET + 20];
        full[..8].copy_from_slice(&data[..8]);
        full[8..24].copy_from_slice(&sid);
        full[24..28].copy_from_slice(&data[8..12]);
        if server {
            full[31] = 128;
        }
        full[32..n + 20].copy_from_slice(&data[12..]);
        let p = Self::open(&full[..n + 20], key, server)?;
        (p.body[0] == if server { BUNDLE } else { OPUS_PAIR }).then_some(p)
    }
}
#[derive(Default)]
pub(crate) struct PendingAudio {
    first: Option<Instant>,
    rows: Vec<(u32, [u8; PAIR_SIZE])>,
}
impl Room {
    pub fn batch_wait(&self, now: Instant) -> Option<Duration> {
        self.batch.first.map(|t| {
            BATCH
                .saturating_sub(now.saturating_duration_since(t))
                .max(Duration::from_micros(1))
        })
    }
    pub(crate) fn opus_ready(&self) -> bool {
        self.peers.values().all(|p| p.opus)
    }
    pub(crate) fn discard_batch(&mut self) {
        self.batch.rows.clear();
        self.batch.first = None;
    }
    pub(crate) fn drain_due(&mut self, now: Instant, out: &mut Output) {
        if self
            .batch
            .first
            .is_some_and(|t| now.saturating_duration_since(t) >= BATCH)
        {
            self.flush_audio(out);
        }
    }
    pub(crate) fn enqueue_pair(&mut self, id: u32, data: &[u8], now: Instant, out: &mut Output) {
        if self.peers.len() < 2 {
            return;
        }
        if self.batch.rows.iter().any(|r| r.0 == id) {
            self.flush_audio(out);
        }
        self.batch.first.get_or_insert(now);
        self.batch.rows.push((id, data.try_into().unwrap()));
        if self.batch.rows.len() >= self.peers.values().filter(|p| !p.muted).count()
            || self.peers.len() == 2
        {
            self.flush_audio(out);
        }
    }
    fn flush_audio(&mut self, out: &mut Output) {
        for (&dst, peer) in &mut self.peers {
            let mut body = vec![BUNDLE];
            for &(src, frame) in &self.batch.rows {
                if src == dst {
                    continue;
                }
                body.extend(src.to_le_bytes());
                body.extend(frame);
                if body.len() == 1 + LIMIT * ENTRY_SIZE {
                    send_bundle(dst, peer, &self.keys[&dst], body, out);
                    body = vec![BUNDLE];
                }
            }
            if body.len() > 1 {
                send_bundle(dst, peer, &self.keys[&dst], body, out);
            }
        }
        self.discard_batch();
    }
}
fn send_bundle(id: u32, p: &mut Peer, key: &Key, body: Vec<u8>, out: &mut Output) {
    p.sent += 1;
    let pkt = Packet {
        id,
        session: p.sid,
        seq: p.sent,
        body,
    };
    out.push((p.addr, pkt.seal_audio(key, true)));
}
