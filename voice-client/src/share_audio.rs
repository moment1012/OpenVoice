// Packet-local stereo IMA ADPCM. One byte per 24 kHz stereo frame.
// Store the initial predictors and step indices so loss never propagates.
const STEP: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];
#[derive(Clone, Copy, Default)]
struct Channel {
    value: i32,
    index: usize,
}
impl Channel {
    fn decode(&mut self, b: u8) -> i16 {
        let step = STEP[self.index];
        let m = (b & 7) as usize;
        let delta = (step >> 3)
            + if m & 4 != 0 { step } else { 0 }
            + if m & 2 != 0 { step >> 1 } else { 0 }
            + if m & 1 != 0 { step >> 2 } else { 0 };
        self.value = (self.value + if b & 8 == 0 { delta } else { -delta }).clamp(-32768, 32767);
        self.index = (self.index as i32 + [-1, -1, -1, -1, 2, 4, 6, 8][m]).clamp(0, 88) as usize;
        self.value as i16
    }
    fn encode(&mut self, v: i32) -> u8 {
        let d = v - self.value;
        let b = (4 * d.abs() / STEP[self.index]).min(7) as u8 | if d < 0 { 8 } else { 0 };
        self.decode(b);
        b
    }
}
#[derive(Default)]
pub struct Encoder([Channel; 2]);
impl Encoder {
    pub fn packet(&mut self, pcm: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(6 + pcm.len() / 8);
        for ch in self.0 {
            out.extend((ch.value as i16).to_le_bytes());
            out.push(ch.index as u8);
        }
        let frames = pcm.as_chunks::<4>().0;
        for i in (0..frames.len()).step_by(2) {
            let mut byte = 0;
            for c in 0..2 {
                let sample = |j: isize| {
                    let f = frames[(i as isize + j).clamp(0, frames.len() as isize - 1) as usize];
                    i16::from_le_bytes([f[c * 2], f[c * 2 + 1]]) as i32
                };
                // Half-band low-pass before 2:1 decimation.
                let v = (128 * sample(0) + 78 * (sample(-1) + sample(1))
                    - 17 * (sample(-3) + sample(3))
                    + 3 * (sample(-5) + sample(5)))
                    / 256;
                byte |= self.0[c].encode(v) << (4 * c);
            }
            out.push(byte);
        }
        out
    }
}
pub fn unpack(b: &[u8]) -> Option<Vec<u8>> {
    if !(7..=4806).contains(&b.len()) || b[2] > 88 || b[5] > 88 {
        return None;
    }
    let mut ch = [Channel::default(); 2];
    for (v, h) in ch.iter_mut().zip(b.as_chunks::<3>().0) {
        v.value = i16::from_le_bytes([h[0], h[1]]) as i32;
        v.index = h[2] as usize;
    }
    let mut out = Vec::with_capacity((b.len() - 6) * 8);
    for &byte in &b[6..] {
        let old = [ch[0].value, ch[1].value];
        let pair = [ch[0].decode(byte & 15), ch[1].decode(byte >> 4)];
        for i in 0..2 {
            out.extend((((old[i] + pair[i] as i32) / 2) as i16).to_le_bytes())
        }
        for sample in pair {
            out.extend(sample.to_le_bytes())
        }
    }
    Some(out)
}
#[test]
fn stereo_after_loss() {
    let mut e = Encoder::default();
    let mut pcm = vec![];
    for i in 0..480 {
        let s = (16000. * (std::f32::consts::TAU * i as f32 / 48.).sin()) as i16;
        pcm.extend(s.to_le_bytes());
        pcm.extend((-s).to_le_bytes());
    }
    e.packet(&pcm);
    let p = e.packet(&pcm);
    assert_eq!(p.len(), 246);
    let restored = unpack(&p).unwrap();
    assert_eq!(restored.len(), pcm.len());
    for (i, v) in restored.as_chunks::<4>().0.iter().enumerate() {
        let left = i16::from_le_bytes([v[0], v[1]]) as i32;
        let right = i16::from_le_bytes([v[2], v[3]]) as i32;
        assert!((left + right).abs() < 10);
        let expected = i16::from_le_bytes([pcm[i * 4], pcm[i * 4 + 1]]) as i32;
        assert!((left - expected).abs() < 4000);
    }
    assert!(unpack(&[255; 7]).is_none());
}
