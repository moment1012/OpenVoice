use std::{collections::VecDeque, io};
use voice_server::screen::split;

// Scatter adjacent packets across independent XOR groups. The relay and
// receivers see exactly the same indexed fragments in a different order.
pub fn interleave(
    seq: u32,
    data: &[u8],
    mut emit: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    if data.len() <= 8800 {
        return split(seq, data, emit);
    }
    let mut packets = Vec::new();
    split(seq, data, |p| {
        packets.push(p.to_vec());
        Ok(())
    })?;
    // Each complete group contains 8 data fragments followed by parity.
    for column in 0..9 {
        for p in packets.iter().skip(column).step_by(9) {
            emit(p)?
        }
    }
    Ok(())
}

// Timestamps use the sender's 100 ns clock. Hold compressed frames rather
// than decoder textures to avoid exhausting the GPU surface pool.
#[derive(Default)]
pub struct Playout {
    base: Option<i64>,
    window: i64,
    low: i64,
    high: i64,
    delay: i64,
    queue: VecDeque<(i64, Vec<u8>)>,
    bytes: usize,
}
impl Playout {
    pub fn insert(&mut self, now: i64, b: Vec<u8>) {
        if b.len() <= 9 {
            return;
        }
        let ts = i64::from_le_bytes(b[1..9].try_into().unwrap());
        if !(0..=864_000_000_000).contains(&ts) {
            return;
        }
        let offset = now - ts;
        if self.base.is_none() {
            self.window = now;
            self.delay = 1_000_000;
            self.low = offset;
            self.high = offset;
        }
        let base = self.base.get_or_insert(offset);
        if base.abs_diff(offset) > 2_500_000
            || self.queue.len() >= 64
            || self.bytes + b.len() > 6 * 1024 * 1024
        {
            self.queue.clear();
            self.bytes = 0;
            *base = offset;
            self.window = now;
            self.delay = 1_000_000;
            self.low = offset;
            self.high = offset;
        }
        // Audio packets are submitted to WASAPI just before the video deadline.
        self.low = self.low.min(offset);
        self.high = self.high.max(offset);
        if now - self.window >= 10_000_000 {
            // Track clock drift and arrival spread. Shrink gradually to avoid audio bursts.
            let target = (self.high - self.low + 250_000).clamp(300_000, 2_000_000);
            let previous = *base + self.delay;
            *base = self.low;
            self.delay = (target + self.low - previous).clamp(-30_000, 200_000) + previous - *base;
            self.delay = self.delay.clamp(300_000, 2_000_000);
            self.low = offset;
            self.high = offset;
            self.window = now;
        }
        let due = *base + ts + self.delay;
        self.bytes += b.len();
        self.queue.push_back((due, b));
    }
    pub fn origin(&self) -> i64 {
        self.base.unwrap_or_default() + self.delay
    }
    pub fn pop(&mut self, now: i64) -> Option<Vec<u8>> {
        if self.queue.front()?.0 > now {
            return None;
        }
        let (_, b) = self.queue.pop_front()?;
        self.bytes -= b.len();
        Some(b)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn adjacent_loss() {
        let data = vec![b'I'; 64000];
        let mut p = Vec::new();
        interleave(5, &data, |x| {
            p.push(x.to_vec());
            Ok(())
        })
        .unwrap();
        for start in 0..p.len() - 3 {
            let mut join = voice_server::screen::Join::default();
            let out = p
                .iter()
                .enumerate()
                .filter(|(i, _)| !(start..start + 3).contains(i))
                .find_map(|(_, x)| join.push(x))
                .unwrap();
            assert_eq!(out.1, data)
        }
    }
    #[test]
    fn long_session() {
        let mut q = Playout::default();
        let mut popped = 0;
        for i in 0..720000i64 {
            let ts = i * 100000;
            let now = ts
                + i * 3
                + if (3000..6000).contains(&i) {
                    (i % 16) * 90000
                } else {
                    0
                };
            let mut b = vec![b'A'];
            b.extend(ts.to_le_bytes());
            b.push(1);
            q.insert(now, b);
            while q.pop(now).is_some() {
                popped += 1;
            }
            assert!(q.queue.len() < 40);
            if i == 2900 {
                assert!(q.origin() - i * 3 < 350000)
            }
            if i == 5900 {
                assert!(q.delay > 1200000)
            }
        }
        assert!(q.delay <= 350000);
        assert_eq!(popped + q.queue.len(), 720000);
    }
    #[test]
    fn jitter() {
        let mut q = Playout::default();
        for (ts, arrival) in [(0i64, 0), (333333, 800000), (666666, 810000)] {
            let mut b = vec![b'V'];
            b.extend(ts.to_le_bytes());
            b.push(1);
            q.insert(arrival, b);
        }
        assert!(q.pop(999999).is_none());
        for t in [1000000, 1333333, 1666666] {
            assert!(q.pop(t).is_some());
            assert!(q.pop(t).is_none())
        }
        assert_eq!(q.bytes, 0);
    }
}
