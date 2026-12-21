//! Screen sessions have independent short-lived keys. One WS session per UDP endpoint.
use crate::{random, Key, Packet, Session};
use std::collections::BTreeMap;
pub const PORT: u16 = 47004;
/// Combined video budget per broadcast, excluding audio, FEC and headers.
pub const MAX_VIDEO_KBPS: u32 = 20_000;

/// SUB5 appends the requested Mbps. Bit zero always means unrestricted source.
pub const CAPS: [u8; 5] = [0, 20, 12, 8, 4];
pub fn layer(cap: u8, ceiling: u32) -> Option<usize> {
    let i = CAPS.iter().position(|v| *v == cap)?;
    Some(if u32::from(cap) * 1000 >= ceiling {
        0
    } else {
        i
    })
}

pub fn layer_rate(i: usize, source: u32) -> u32 {
    if i == 0 {
        source
    } else {
        source.min(u32::from(CAPS[i]) * 1000)
    }
}

#[test]
fn viewer_limits() {
    assert_eq!(CAPS.map(|c| layer(c, 12_000).unwrap()), [0, 0, 0, 3, 4]);
    assert_eq!(
        CAPS.map(|c| layer(c, MAX_VIDEO_KBPS).unwrap()),
        [0, 0, 2, 3, 4]
    );
    assert_eq!(layer(7, 12_000), None);
    assert_eq!(layer_rate(4, 2000), 2000);
}
pub struct Link {
    pub id: u32,
    pub sid: Session,
    key: Key,
    server: bool,
    tx: u64,
    high: u64,
    seen: [u64; 512],
}
impl Link {
    pub fn new(id: u32) -> Self {
        Self {
            id,
            sid: random(),
            key: random(),
            server: true,
            tx: 0,
            high: 0,
            seen: [0; 512],
        }
    }
    pub fn ticket(&self) -> Vec<u8> {
        [
            b"GO".as_slice(),
            &self.id.to_le_bytes(),
            &self.sid,
            &self.key,
        ]
        .concat()
    }
    pub fn client(b: &[u8]) -> Option<Self> {
        if b.len() != 54 || !b.starts_with(b"GO") {
            return None;
        }
        Some(Self {
            id: u32::from_le_bytes(b[2..6].try_into().ok()?),
            sid: b[6..22].try_into().ok()?,
            key: b[22..].try_into().ok()?,
            server: false,
            tx: 0,
            high: 0,
            seen: [0; 512],
        })
    }
    pub fn seal(&mut self, body: &[u8]) -> Vec<u8> {
        self.tx += 1;
        Packet {
            id: self.id,
            session: self.sid,
            seq: self.tx,
            body: body.to_vec(),
        }
        .seal(&self.key, self.server)
    }
    pub fn open(&mut self, wire: &[u8]) -> Option<Vec<u8>> {
        if wire.get(8..24)? != self.sid {
            return None;
        }
        let p = Packet::open(wire, &self.key, !self.server)?;
        let slot = p.seq as usize % 512;
        if p.id != self.id || p.seq.saturating_add(512) <= self.high || self.seen[slot] >= p.seq {
            return None;
        }
        self.high = self.high.max(p.seq);
        self.seen[slot] = p.seq;
        Some(p.body)
    }
}
const CHUNK: usize = 1100;
const MAX: usize = 2_097_152;
const GROUP: usize = 8;
const PARITY: usize = 32768;
// The high bit in the index designates a parity fragment (one per 8 video fragments).
pub fn split(
    seq: u32,
    data: &[u8],
    mut emit: impl FnMut(&[u8]) -> std::io::Result<()>,
) -> std::io::Result<()> {
    if data.is_empty() || data.len() > MAX {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut b = vec![b'D'];
    b.extend(seq.to_le_bytes());
    b.extend((data.len() as u32).to_le_bytes());
    for (g, block) in data.chunks(GROUP * CHUNK).enumerate() {
        let mut parity = [0; CHUNK];
        for (i, c) in block.chunks(CHUNK).enumerate() {
            b.truncate(9);
            b.extend(((g * GROUP + i) as u16).to_le_bytes());
            b.extend(c);
            emit(&b)?;
            for (a, v) in parity.iter_mut().zip(c) {
                *a ^= v
            }
        }
        if data[0] != b'A' && block.len() > CHUNK {
            b.truncate(9);
            b.extend(((PARITY + g) as u16).to_le_bytes());
            b.extend(parity);
            emit(&b)?
        }
    }
    Ok(())
}
struct Parts {
    size: usize,
    chunks: Vec<Option<Vec<u8>>>,
    parity: BTreeMap<usize, Vec<u8>>,
    left: usize,
}
#[derive(Default)]
pub struct Join {
    frames: BTreeMap<u32, Parts>,
    high: u32,
    done: [u32; 32],
}
impl Join {
    pub fn push(&mut self, b: &[u8]) -> Option<(u32, Vec<u8>)> {
        if b.len() <= 11 || b[0] != b'D' {
            return None;
        }
        let seq = u32::from_le_bytes(b[1..5].try_into().ok()?);
        let size = u32::from_le_bytes(b[5..9].try_into().ok()?) as usize;
        let idx = u16::from_le_bytes(b[9..11].try_into().ok()?) as usize;
        let n = size.div_ceil(CHUNK);
        let data = &b[11..];
        let slot = seq as usize % 32;
        if size == 0 || size > MAX || self.done[slot] >= seq || self.high.saturating_sub(seq) >= 32
        {
            return None;
        }
        let group = if idx >= PARITY {
            if (idx - PARITY) * GROUP >= n || data.len() != CHUNK {
                return None;
            }
            idx - PARITY
        } else {
            if idx >= n || data.len() != (size - idx * CHUNK).min(CHUNK) {
                return None;
            }
            idx / GROUP
        };
        if seq > self.high {
            self.high = seq;
            self.frames.retain(|k, _| seq - *k < 32)
        }
        let f = self.frames.entry(seq).or_insert_with(|| Parts {
            size,
            chunks: vec![None; n],
            parity: BTreeMap::new(),
            left: n,
        });
        if f.size != size {
            return None;
        }
        if idx >= PARITY {
            f.parity.insert(group, data.to_vec());
        } else if f.chunks[idx].is_none() {
            f.chunks[idx] = Some(data.to_vec());
            f.left -= 1
        }
        if f.parity.contains_key(&group) {
            let range = group * GROUP..n.min((group + 1) * GROUP);
            let mut missing = range.clone().filter(|&i| f.chunks[i].is_none());
            if let Some(i) = missing.next() {
                if missing.next().is_none() {
                    let mut v = f.parity.remove(&group)?;
                    for j in range {
                        if let Some(c) = &f.chunks[j] {
                            for (x, y) in v.iter_mut().zip(c) {
                                *x ^= y
                            }
                        }
                    }
                    v.truncate((size - i * CHUNK).min(CHUNK));
                    f.chunks[i] = Some(v);
                    f.left -= 1;
                }
            }
        }
        if f.left != 0 {
            return None;
        }
        self.done[slot] = seq;
        let mut out = Vec::with_capacity(size);
        for c in self.frames.remove(&seq)?.chunks {
            out.extend(c?)
        }
        Some((seq, out))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encrypted() {
        let mut host = Link::new(7);
        let mut c = Link::client(&host.ticket()).unwrap();
        let a = c.seal(b"a");
        let mut b = c.seal(b"b");
        assert_eq!(host.open(&b).unwrap(), b"b");
        assert!(host.open(&b).is_none());
        assert_eq!(host.open(&a).unwrap(), b"a");
        b[45] ^= 1;
        assert!(host.open(&b).is_none());
        assert!(c.open(&a).is_none());
    }
    #[test]
    fn loss() {
        for n in [1, 1100, 1101, 8800, 256123, MAX] {
            let data: Vec<_> = (0..n).map(|i| (i % 241) as u8).collect();
            let mut packets = vec![];
            split(1, &data, |p| {
                packets.push(p.to_vec());
                Ok(())
            })
            .unwrap();
            let mut j = Join::default();
            let out: Vec<_> = packets
                .iter()
                .rev()
                .filter(|p| u16::from_le_bytes([p[9], p[10]]) % 8 != 1 || p[10] >= 128)
                .filter_map(|p| j.push(p))
                .collect();
            assert_eq!(out.len(), 1);
            assert_eq!(out[0].1, data);
        }
    }
}
