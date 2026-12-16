//! The monitor only sees completed B4 frames. The network tap precedes mixing.
use crate::Frame;
use std::collections::VecDeque;

#[derive(Default)]
pub struct Monitor {
    queued: VecDeque<Frame>,
    current: Option<Frame>,
    cursor: usize,
}
impl Monitor {
    pub fn clear(&mut self) {
        self.queued.clear();
        self.current = None;
        self.cursor = 0;
    }
    /// Keep at most two waiting frames if the playback clock falls behind.
    pub fn push(&mut self, clean: Frame) {
        if self.queued.len() == 2 {
            self.queued.pop_front();
        }
        self.queued.push_back(clean);
    }
    pub fn mix(&mut self, remote: f32) -> f32 {
        if self.current.is_none() {
            self.current = self.queued.pop_front();
        }
        let Some(frame) = self.current.as_ref() else {
            return remote;
        };
        let sample = (remote + frame[self.cursor]).clamp(-1., 1.);
        self.cursor += 1;
        if self.cursor == frame.len() {
            self.current = None;
            self.cursor = 0;
        }
        sample
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::Denoiser;
    #[test]
    fn monitor_matches_filtered_output() {
        let mut monitor = Monitor::default();
        let mut net = Denoiser::default();
        let mut audible = false;
        for k in 0..40 {
            // A stationary test tone is correctly rejected as background by B4.
            let f = std::array::from_fn(|i| {
                let t = (i + k * 480) as f32 / 48000.;
                let phase = std::f32::consts::TAU * (150. * t + 60. * t * t);
                (1..=18)
                    .map(|h| (phase * h as f32).sin() * 0.2 / h as f32)
                    .sum()
            });
            let clean = net.push(&f);
            assert_eq!(clean.is_some(), k >= crate::LOOKAHEAD_FRAMES);
            if let Some(clean) = clean {
                monitor.push(clean);
                for v in clean {
                    audible |= v.abs() > 0.0001;
                    assert_eq!(monitor.mix(0.), v.clamp(-1., 1.));
                }
            }
        }
        assert!(audible);
    }
    #[test]
    fn no_stale_audio_or_clipping() {
        let mut m = Monitor::default();
        for x in [0.1, 0.5, 0.9] {
            m.push([x; 480]);
        }
        assert_eq!(m.mix(0.), 0.5);
        assert_eq!(m.mix(0.9), 1.);
        m.clear();
        assert_eq!(m.mix(-0.25), -0.25);
        m.push([-0.9; 480]);
        assert_eq!(m.mix(-0.9), -1.);
    }
}
