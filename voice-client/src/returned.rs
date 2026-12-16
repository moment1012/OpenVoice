// Compare each received track separately with a short, in-memory reference.
// Work at 4 kHz and differentiate to avoid matching DC and low-frequency hum.
use crate::Frame;
use std::time::{Duration, Instant};
const BLOCK: usize = 40;
fn fingerprint(f: &Frame) -> [f32; BLOCK] {
    let mut prev = 0.;
    std::array::from_fn(|i| {
        let x = f[12 * i..12 * i + 12].iter().sum::<f32>() / 12.;
        let d = if i == 0 { 0. } else { x - prev };
        prev = x;
        d
    })
}
#[derive(Default)]
pub struct History {
    samples: Vec<f32>,
    last: Option<Instant>,
}
impl History {
    pub fn push(&mut self, frame: &Frame) {
        if self
            .last
            .is_some_and(|t| t.elapsed() > Duration::from_millis(45))
        {
            self.samples.clear();
        }
        self.last = Some(Instant::now());
        if self.samples.len() >= BLOCK * 100 {
            self.samples.drain(..BLOCK);
        }
        self.samples.extend(fingerprint(frame));
    }
}
fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}
#[derive(Default)]
pub struct Detector {
    previous: Option<([f32; BLOCK], usize)>,
    attenuated: bool,
}
impl Detector {
    pub fn apply(&mut self, history: &History, frame: &mut Frame) {
        let x = fingerprint(frame);
        let energy = dot(&x, &x);
        let mut best = 0.;
        let mut lag = 0;
        let samples = &history.samples;
        if energy > 1e-7
            && history
                .last
                .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
        {
            for (delay, r) in samples.windows(BLOCK).rev().enumerate() {
                let cross = dot(&x, r);
                if cross.abs() < energy * 0.65 {
                    continue;
                }
                let score = cross * cross / (energy * dot(r, r) + 1e-18);
                if score > best {
                    lag = delay;
                    best = score;
                }
            }
        }
        // Require two consecutive matches at the same time offset. Release
        // immediately during double-talk instead of muting the entire peer.
        let matched = best > 0.55
            && self.previous.as_ref().is_some_and(|(prev, old)| {
                if old.abs_diff(lag) > BLOCK || samples.len() < lag + 2 * BLOCK {
                    return false;
                }
                let start = samples.len() - lag - 2 * BLOCK;
                let r = &samples[start..start + BLOCK];
                dot(prev, r).powi(2) > 0.49 * dot(prev, prev) * dot(r, r)
            });
        self.previous = (best > 0.49).then_some((x, lag));
        if matched || self.attenuated {
            let gain = |active| if active { 0.063 } else { 1. };
            let from = gain(self.attenuated);
            let to = gain(matched);
            for (i, s) in frame.iter_mut().enumerate() {
                *s *= from + (to - from) * (i.min(95) as f32 / 95.);
            }
        }
        self.attenuated = matched;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_returned_track() {
        let mut h = History::default();
        let mut echo = Detector::default();
        let mut other = Detector::default();
        let mut seed = 123u32;
        let mut noise = || {
            std::array::from_fn::<_, 480, _>(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                seed as i32 as f32 * 1e-10
            })
        };
        let mut frames = vec![];
        for i in 0..200 {
            frames.push(noise());
            h.push(&frames[i]);
            if i < 26 {
                continue;
            }
            let mut f = frames[i - 26].map(|x| x * 0.13);
            let original = dot(&f, &f);
            echo.apply(&h, &mut f);
            if i >= 28 {
                assert!(dot(&f, &f) < original * 0.005)
            }
            let mut independent = noise();
            let before = independent;
            other.apply(&h, &mut independent);
            assert_eq!(before, independent);
        }
        let mut simultaneous = noise();
        let before = simultaneous;
        echo.apply(&h, &mut simultaneous);
        assert_eq!(&before[96..], &simultaneous[96..]);
        assert_eq!(h.samples.len(), BLOCK * 100);
    }
}
