//! One microphone stream. Reconnection/device changes create a fresh instance.
//! A tag separates input before/after mute, monitoring pauses, and lost packets.
use crate::echo::{Echo, References};
use voice_client::{Denoiser, Frame};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tag {
    pub epoch: usize,
    pub segment: u64,
}
#[derive(Default)]
pub struct CaptureFilter {
    tag: Option<Tag>,
    echo: Echo,
    denoise: Denoiser,
}
impl CaptureFilter {
    pub fn push(&mut self, tag: Tag, mut frame: Frame, refs: &References) -> Option<Frame> {
        if self.tag != Some(tag) {
            if self.tag.is_some() {
                self.echo = Echo::default();
                self.denoise.reset();
            }
            self.tag = Some(tag);
        }
        // The reference is synchronized with the *input*, before lookahead.
        self.echo.apply(&mut frame, refs);
        self.denoise.push(&frame)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use voice_client::{monitor::Monitor, LOOKAHEAD_FRAMES};
    #[test]
    fn mute_monitor_resume_gap_and_reconnect() {
        let mut stream = CaptureFilter::default();
        let silence = vec![(1, [0.; 480])];
        let mut monitor = Monitor::default();
        // Open, muted preview, preview restarted while muted, unmute, capture gap.
        for (epoch, segment) in [(0, 0), (1, 0), (3, 0), (4, 0), (4, 1)] {
            let tag = Tag { epoch, segment };
            let mut fresh = CaptureFilter::default();
            for i in 0..8 {
                let mic = std::array::from_fn(|j| ((i * 480 + j) as f32 * 0.04).sin() * 0.2);
                let actual = stream.push(tag, mic, &silence);
                assert_eq!(actual.is_some(), i >= LOOKAHEAD_FRAMES);
                assert_eq!(actual, fresh.push(tag, mic, &silence));
                if let Some(f) = actual {
                    monitor.push(f);
                    for s in f {
                        assert_eq!(monitor.mix(0.), s.clamp(-1., 1.));
                    }
                }
            }
        }
        let mut rejoined = CaptureFilter::default();
        for _ in 0..3 {
            assert!(rejoined
                .push(
                    Tag {
                        epoch: 4,
                        segment: 0
                    },
                    [0.; 480],
                    &silence
                )
                .is_none());
        }
    }
    #[test]
    fn echo_precedes_the_only_denoising_stage() {
        let mut stream = CaptureFilter::default();
        let mut echo = Echo::default();
        let mut net = Denoiser::default();
        let mut last = [0.; 480];
        let mut seed = 27u32;
        for _ in 0..100 {
            let r = std::array::from_fn(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                seed as i32 as f32 * 1e-10
            });
            let refs = vec![(1, r)];
            let mut mic = last.map(|x| x * 0.2);
            let actual = stream.push(
                Tag {
                    epoch: 0,
                    segment: 0,
                },
                mic,
                &refs,
            );
            echo.apply(&mut mic, &refs);
            assert_eq!(actual, net.push(&mic));
            last = r;
        }
    }
}
