//! Streaming B4 Focused, 48 kHz mono, normalized float samples.
//! Three real 10 ms hops of lookahead, one network execution per hop.
mod network;
use network::Network;
use rustfft::{num_complex::Complex32 as C, Fft, FftPlanner};
use std::{f64::consts::PI, sync::Arc};
pub const LOOKAHEAD_FRAMES: usize = 3;
const H: usize = 480;
const N: usize = H * 2;
type Spectrum = [C; H + 1];
use crate::Frame;
struct Transform {
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
    buf: [C; N],
    scratch: Vec<C>,
    window: [f32; N],
}
impl Transform {
    fn new() -> Self {
        let mut p = FftPlanner::new();
        let forward = p.plan_fft_forward(N);
        let inverse = p.plan_fft_inverse(N);
        let size = forward
            .get_inplace_scratch_len()
            .max(inverse.get_inplace_scratch_len());
        Self {
            forward,
            inverse,
            buf: [C::default(); N],
            scratch: vec![C::default(); size],
            window: std::array::from_fn(|i| {
                (PI / 2. * (PI * (i as f64 + 0.5) / N as f64).sin().powi(2)).sin() as f32
            }),
        }
    }
    fn spec(&mut self, samples: &[f32]) -> [f32; 962] {
        for (b, (&x, w)) in self.buf.iter_mut().zip(samples.iter().zip(self.window)) {
            *b = C::new(x * w, 0.);
        }
        self.forward
            .process_with_scratch(&mut self.buf, &mut self.scratch);
        std::array::from_fn(|i| {
            if i % 2 == 0 {
                self.buf[i / 2].re
            } else {
                self.buf[i / 2].im
            }
        })
    }
    fn synth(&mut self, z: &Spectrum) -> [f32; N] {
        self.buf[..=H].copy_from_slice(z);
        for i in 1..H {
            self.buf[N - i] = z[i].conj();
        }
        self.inverse
            .process_with_scratch(&mut self.buf, &mut self.scratch);
        std::array::from_fn(|i| self.buf[i].re * self.window[i] / N as f32)
    }
}

pub struct Denoiser {
    net: Network,
    fft: Transform,
    last_spec: [f32; 962],
    history: [Frame; LOOKAHEAD_FRAMES],
    pending: usize,
    tail: Frame,
    previous: Spectrum,
    cutoff: [f32; H + 1],
    fade: Frame,
}
impl Default for Denoiser {
    fn default() -> Self {
        let mut net = Network::new();
        net.reset();
        Self {
            net,
            fft: Transform::new(),
            last_spec: [0.; 962],
            history: [[0.; H]; LOOKAHEAD_FRAMES],
            pending: 0,
            tail: [0.; H],
            previous: [C::default(); H + 1],
            cutoff: std::array::from_fn(|i| ((i as f32 * 50. - 1100.) / 1600.).clamp(0., 1.)),
            fade: std::array::from_fn(|i| (0.5 + 0.5 * (PI * i.min(48) as f64 / 48.).cos()) as f32),
        }
    }
}
impl Denoiser {
    /// Discard pending speech on mute, discontinuity, or a new session.
    pub fn reset(&mut self) {
        self.net.reset();
        self.history.fill([0.; H]);
        self.pending = 0;
        self.last_spec.fill(0.);
        self.previous.fill(C::default());
        self.tail.fill(0.);
    }
    /// After three warmup hops, emit the hop captured 30 ms earlier.
    pub fn push(&mut self, input: &Frame) -> Option<Frame> {
        let mut pair = [0.; N];
        if self.pending == 0 {
            pair[..H].copy_from_slice(input);
            pair[..H].reverse();
        } else {
            pair[..H].copy_from_slice(&self.history[LOOKAHEAD_FRAMES - 1]);
        }
        pair[H..].copy_from_slice(input);
        self.history.rotate_left(1);
        self.history[LOOKAHEAD_FRAMES - 1] = *input;
        let spec = self.fft.spec(&pair);
        self.net.run(&spec);
        let q = std::mem::replace(&mut self.last_spec, spec);
        let z = self.decode(4, &q);
        let f = self.fft.synth(&z);
        // The first two overlap-add outputs cover left padding only.
        let result = if self.pending < LOOKAHEAD_FRAMES {
            self.pending += 1;
            None
        } else {
            let mut before = self.decode(3, &q);
            for (k, v) in before.iter_mut().enumerate() {
                let old = self.previous[k];
                let frac = (old - *v).norm() / (1e-6 + old.norm() + v.norm());
                *v *= 1. - 0.85 * self.cutoff[k] * ((frac - 0.08) * 1.6).clamp(0., 0.85);
            }
            let updated = self.fft.synth(&before);
            Some(std::array::from_fn(|i| {
                let tail = updated[i + H];
                tail + f[i] + self.fade[i] * (self.tail[i] - tail)
            }))
        };
        self.previous = z;
        self.tail.copy_from_slice(&f[H..]);
        result
    }
    // Offsets are part of the pinned model's state layout. The final 4810
    // floats contain five complex spectra. Each coefficient set has 5 taps.
    fn decode(&self, idx: usize, q: &[f32; 962]) -> Spectrum {
        let state = self.net.output();
        let pair = |i| C::new(state[i], state[i + 1]);
        let hist = |t: usize, k: usize| pair(51626 + 962 * t + 2 * k) * 960.;
        let coef = |j: usize, k: usize| pair(48746 + ((idx - 2) * 5 + j) * 192 + 2 * k);
        std::array::from_fn(|k| {
            if k >= 96 {
                return hist(idx, k);
            }
            let mut sum = C::default();
            for j in 0..7 - idx {
                sum += hist(idx - 2 + j, k) * coef(j, k);
            }
            sum + C::new(q[k * 2], q[k * 2 + 1]) * self.net.mask()[k] * coef(7 - idx, k)
        })
    }

    /// Drain a completed recording only. A live stop must discard the tail.
    pub fn finish(&mut self) -> Vec<Frame> {
        let n = self.pending;
        let mut frames = Vec::with_capacity(n);
        if n == 0 {
            return frames;
        }
        let history = self.history;
        for i in 0..LOOKAHEAD_FRAMES {
            // Repeated symmetric reflection also covers clips shorter than 30 ms.
            let pad = if (i / n).is_multiple_of(2) {
                let mut f = history[LOOKAHEAD_FRAMES - 1 - i % n];
                f.reverse();
                f
            } else {
                history[LOOKAHEAD_FRAMES - n + i % n]
            };
            if let Some(frame) = self.push(&pad) {
                frames.push(frame)
            }
        }
        self.reset();
        frames
    }
}

#[cfg(all(feature = "memory-diag", windows))]
pub fn model_mapping() -> (*const u8, usize) {
    network::mapping()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drain_and_reuse() {
        let mut net = Denoiser::default();
        for len in 0..=9 {
            let run = |engine: &mut Denoiser| {
                let mut output = Vec::new();
                for i in 0..len {
                    let f = std::array::from_fn(|j| ((i * H + j) as f32 * 0.023).sin() * 0.3);
                    let o = engine.push(&f);
                    assert_eq!(o.is_some(), i >= 3);
                    output.extend(o);
                }
                let tail = engine.finish();
                assert_eq!(tail.len(), len.min(3));
                output.extend(tail);
                assert_eq!(output.len(), len);
                assert!(engine.finish().is_empty());
                output
            };
            assert_eq!(run(&mut net), run(&mut Denoiser::default()));
        }
    }
    #[test]
    fn reset_discards_lookahead() {
        let mut net = Denoiser::default();
        for _ in 0..3 {
            assert!(net.push(&[0.5; H]).is_none());
        }
        net.reset();
        assert!(net.finish().is_empty());
        for _ in 0..3 {
            assert!(net.push(&[0.; H]).is_none());
        }
        assert_eq!(net.push(&[0.; H]), Some([0.; H]));
    }
}
