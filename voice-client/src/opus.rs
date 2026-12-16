//! One 40-byte independent Opus packet per 480 samples. Two packets share
//! one authenticated datagram. Playout (not arrival) drives decoder state.
use super::*;
use opus1::{Application, Bitrate, Channels, OpusDecoder, OpusEncoder, SampleRate};
use std::num::NonZeroU32;
type Encoded = [u8; OPUS_BYTES];

pub(super) struct Sender {
    codec: OpusEncoder,
    first: Option<(u32, Encoded, Instant)>,
}
impl Default for Sender {
    fn default() -> Self {
        let mut codec = OpusEncoder::new(
            SampleRate::Hz48000,
            Channels::Mono,
            Application::RestrictedLowDelay,
        )
        .unwrap();
        codec.set_bitrate(Bitrate::BitsPerSecond(NonZeroU32::new(32000).unwrap()));
        codec.set_vbr(false);
        codec.set_complexity(5).unwrap();
        Self { codec, first: None }
    }
}
impl Sender {
    pub fn pair(&mut self, n: u32, f: &Frame) -> io::Result<Option<Vec<u8>>> {
        let mut packet = [0; OPUS_BYTES];
        let pcm = f.map(|x| (x * 32768.).round() as i16);
        if self.codec.encode_i16(&pcm, 480, &mut packet) != Ok(OPUS_BYTES) {
            self.first = None;
            return Err(io::Error::other("Opus encode"));
        }
        if let Some((start, first, t)) = self.first.take() {
            if n == start.wrapping_add(1) && t.elapsed() < Duration::from_millis(40) {
                let mut b = Vec::with_capacity(1 + PAIR_SIZE);
                b.push(OPUS_PAIR);
                b.extend(start.to_le_bytes());
                b.extend(first);
                b.extend(packet);
                return Ok(Some(b));
            }
        }
        self.first = Some((n, packet, Instant::now()));
        Ok(None)
    }
}
pub(super) struct Stream {
    decoder: OpusDecoder,
    queue: VecDeque<(u32, Encoded)>,
    next: Option<u32>,
    last: Instant,
    gaps: u8,
}
impl Default for Stream {
    fn default() -> Self {
        Self {
            decoder: OpusDecoder::new(SampleRate::Hz48000, Channels::Mono).unwrap(),
            queue: VecDeque::with_capacity(8),
            next: None,
            last: Instant::now(),
            gaps: 0,
        }
    }
}
impl Stream {
    pub fn insert(&mut self, n: u32, f: Encoded) {
        if self.last.elapsed() > Duration::from_millis(300) {
            self.queue.clear();
            self.next = None;
            self.decoder.reset_state();
            self.gaps = 0;
        }
        if self
            .next
            .is_some_and(|next| (n.wrapping_sub(next) as i32) < 0)
        {
            return;
        }
        let index = self
            .queue
            .partition_point(|(q, _)| (q.wrapping_sub(n) as i32) < 0);
        if self.queue.get(index).is_some_and(|(q, _)| *q == n) {
            return;
        }
        self.queue.insert(index, (n, f));
        self.last = Instant::now();
        if self.queue.len() > 6 {
            self.queue.pop_front();
            self.next = Some(self.queue[0].0);
        }
    }
    pub fn play(&mut self) -> Option<(u32, Frame)> {
        let mut n = self.next.or_else(|| self.queue.front().map(|v| v.0))?;
        let mut out = [0.; 480];
        // Absorb a late burst without a permanent startup buffer. Hold the
        // timeline for one tick on starvation, then conceal at most 40 ms.
        if self.queue.is_empty() && self.gaps >= 4 {
            return None;
        }
        if let Some(&(front, _)) = self.queue.front() {
            if front.wrapping_sub(n) > 4 || self.gaps >= 4 {
                n = front;
                self.decoder.reset_state();
            }
        }
        let data = if self.queue.front().is_some_and(|p| p.0 == n) {
            self.gaps = 0;
            Some(self.queue.pop_front().unwrap().1)
        } else {
            self.gaps += 1;
            None
        };
        if !(self.queue.is_empty() && self.gaps == 1) {
            self.next = Some(n.wrapping_add(1));
        }
        let packet = data.as_ref().map_or(&[][..], |b| b.as_slice());
        if self.decoder.decode(packet, 480, &mut out) != Ok(480) {
            self.decoder.reset_state();
            out.fill(0.);
        }
        Some((n, out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn constant_rate_silence_and_speech() {
        let mut encoder = Sender::default();
        assert_eq!(encoder.codec.lookahead(), 120);
        let mut s = Stream::default();
        for i in 0..100 {
            let pcm = if i < 50 {
                [0.; 480]
            } else {
                std::array::from_fn(|n| (n as f32 * 0.09).sin() * 0.3)
            };
            let packet = encoder.pair(i, &pcm).unwrap();
            assert_eq!(packet.is_some(), i % 2 == 1);
            if let Some(body) = packet {
                assert_eq!(body.len(), 85);
                for f in body[5..].as_chunks::<40>().0 {
                    assert_eq!(s.decoder.decode(f, 480, &mut [0.; 480]), Ok(480));
                }
            }
        }
    }
    #[test]
    fn reordering_wrap_loss_and_limit() {
        let mut enc = Sender::default();
        let pcm = std::array::from_fn(|n| (n as f32 * 0.09).sin() * 0.3);
        enc.pair(0, &pcm).unwrap();
        let b = enc.pair(1, &pcm).unwrap().unwrap();
        let p = b[5..45].try_into().unwrap();
        let mut s = Stream::default();
        for n in [0, 1, u32::MAX, u32::MAX, 3] {
            s.insert(n, p);
        }
        for n in [u32::MAX, 0, 1, 2, 3] {
            let (num, out) = s.play().unwrap();
            assert_eq!(num, n);
            assert!(out.iter().all(|x| x.is_finite()));
            if n == 2 {
                assert!(out.iter().any(|x| x.abs() > 0.001));
            }
        }
        for _ in 0..4 {
            assert!(s.play().is_some());
        }
        assert!(s.play().is_none());
        for i in 20..100 {
            s.insert(i, p);
        }
        assert_eq!(s.queue.len(), 6);
        assert_eq!(s.play().unwrap().0, 94);
    }
}
