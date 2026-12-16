//! Application gain only. No changes to the Windows endpoint volume.
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};

pub const MAX_PERCENT: u8 = 200;
pub const MAX_GATE: u8 = 71;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum GainMode {
    Off,
    Manual,
}
pub struct Volumes {
    threshold: AtomicU8,
    meter: AtomicU8,
    mode: AtomicU8,
    fixed: AtomicU8,
    peers: [Level; 256],
    pub echo: AtomicBool,
    pub input: Level,
    pub output: Level,
}
impl Volumes {
    pub fn new([input, output, threshold]: [u8; 3]) -> Self {
        Self {
            threshold: AtomicU8::new(threshold.min(MAX_GATE)),
            meter: AtomicU8::new(0),
            mode: AtomicU8::new(GainMode::Off as u8),
            fixed: AtomicU8::new(6),
            peers: std::array::from_fn(|_| Level::new(100)),
            echo: AtomicBool::new(true),
            input: Level::new(input),
            output: Level::new(output),
        }
    }
    pub fn peer(&self, id: u32) -> Option<&Level> {
        self.peers.get(id.checked_sub(1)? as usize)
    }
    pub fn mode(&self) -> GainMode {
        match self.mode.load(Relaxed) {
            1 => GainMode::Manual,
            _ => GainMode::Off,
        }
    }
    pub fn set_mode(&self, mode: GainMode) {
        self.mode.store(mode as u8, Relaxed);
    }
    pub fn fixed(&self) -> u8 {
        self.fixed.load(Relaxed)
    }
    pub fn set_fixed(&self, db: u8) {
        self.fixed.store(db.min(24), Relaxed);
    }
    pub fn values(&self) -> [u8; 3] {
        [
            self.input.percent(),
            self.output.percent(),
            self.threshold.load(Relaxed),
        ]
    }
    pub fn set_threshold(&self, position: u8) {
        self.threshold.store(position.min(MAX_GATE), Relaxed);
    }
    pub fn threshold_db(&self) -> Option<i16> {
        let p = self.threshold.load(Relaxed);
        (p > 0).then_some(p as i16 - 81)
    }
    pub fn take_peak_db(&self) -> Option<i16> {
        let p = self.meter.swap(0, Relaxed);
        (p > 0).then_some(p as i16 - 101)
    }
}
pub struct Level(AtomicU8);
impl Level {
    pub fn new(p: u8) -> Self {
        Self(AtomicU8::new(p.min(MAX_PERCENT)))
    }
    pub fn set(&self, p: u8) {
        self.0.store(p.min(MAX_PERCENT), Relaxed);
    }
    pub fn percent(&self) -> u8 {
        self.0.load(Relaxed)
    }
    fn gain(&self) -> f32 {
        self.percent() as f32 / 100.
    }
}

// Ramp over 5 ms of existing audio without adding a buffer. Zero silences immediately.
pub struct Gain {
    current: f32,
    target: f32,
    step: f32,
    remaining: u16,
}
impl Gain {
    pub fn new(level: &Level) -> Self {
        let current = level.gain();
        Self {
            current,
            target: current,
            step: 0.,
            remaining: 0,
        }
    }
    pub fn update(&mut self, level: &Level) {
        let target = level.gain();
        if target == self.target {
            return;
        }
        self.target = target;
        if target == 0. {
            self.current = 0.;
            self.remaining = 0;
        } else {
            self.step = (target - self.current) / 240.;
            self.remaining = 240;
        }
    }
    pub fn stereo_pcm(&mut self, bytes: &mut [u8]) {
        for frame in bytes.as_chunks_mut::<4>().0 {
            let gain = self.unlimited(1.);
            for channel in frame.as_chunks_mut::<2>().0 {
                let sample = i16::from_le_bytes([channel[0], channel[1]]);
                channel.copy_from_slice(&((sample as f32 * gain).round() as i16).to_le_bytes());
            }
        }
    }
    pub fn sample(&mut self, s: f32) -> f32 {
        self.unlimited(s).clamp(-1., 1.)
    }
    pub(crate) fn unlimited(&mut self, s: f32) -> f32 {
        if self.remaining > 0 {
            self.remaining -= 1;
            self.current = if self.remaining == 0 {
                self.target
            } else {
                self.current + self.step
            };
        }
        s * self.current
    }
}
/// Gate the 10 ms B4 output before applying the microphone gain. No lookahead.
#[derive(Default)]
pub struct Gate {
    open: bool,
    hold: u8,
    envelope: f32,
}
impl Gate {
    pub fn apply(&mut self, frame: &mut crate::Frame, levels: &Volumes) {
        let power = frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32;
        let db = 10.0 * power.max(1e-12).log10();
        levels
            .meter
            .fetch_max((db.round() + 101.).clamp(0., 101.) as u8, Relaxed);
        let Some(threshold) = levels.threshold_db() else {
            *self = Self::default();
            return;
        };
        // Hold through short gaps and use 4 dB hysteresis to prevent chatter.
        if db >= threshold as f32 - if self.open { 4. } else { 0. } {
            self.open = true;
            self.hold = 12;
        } else if self.hold > 0 {
            self.hold -= 1;
        } else {
            self.open = false;
        }
        // 2 ms attack and 20 ms release without waiting for another frame.
        let delta = if self.open { 1. / 96. } else { -1. / 960. };
        for s in frame {
            self.envelope = (self.envelope + delta).clamp(0., 1.);
            *s *= self.envelope;
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gate_uses_b4_level_before_input_gain() {
        let levels = Volumes::new([200, 100, 41]);
        assert_eq!(levels.threshold_db(), Some(-40));
        let mut gate = Gate::default();
        let mut quiet = [0.008; 480];
        gate.apply(&mut quiet, &levels);
        assert_eq!(quiet, [0.; 480]);
        assert_eq!(levels.take_peak_db(), Some(-42));
        let mut loud = [0.02; 480];
        gate.apply(&mut loud, &levels);
        assert_eq!(loud[479], 0.02);
        let mut tail = [0.001; 480];
        gate.apply(&mut tail, &levels);
        assert_eq!(tail[479], 0.001);
        for _ in 0..16 {
            tail.fill(0.001);
            gate.apply(&mut tail, &levels);
        }
        assert_eq!(tail, [0.; 480]);
        levels.set_threshold(0);
        tail.fill(0.001);
        gate.apply(&mut tail, &levels);
        assert_eq!(tail, [0.001; 480]);
    }
    #[test]
    fn independent_send_and_local_playback() {
        let levels = Volumes::new([50, 25, 0]);
        let mut mic = Gain::new(&levels.input);
        let mut speaker = Gain::new(&levels.output);
        let sent = mic.sample(0.5);
        assert_eq!(sent, 0.25);
        assert_eq!(speaker.sample(sent + 0.25), 0.125);
        levels.output.set(0);
        speaker.update(&levels.output);
        assert_eq!(speaker.sample(0.7), 0.);
        assert_eq!(mic.sample(0.5), sent);
    }
    #[test]
    fn live_changes_smooth_and_limit() {
        let levels = Volumes::new([100, 100, 0]);
        let mut gain = Gain::new(&levels.input);
        assert_eq!(gain.sample(-0.7), -0.7);
        levels.input.set(255);
        assert_eq!(levels.values(), [200, 100, 0]);
        gain.update(&levels.input);
        assert!((0.25..0.26).contains(&gain.sample(0.25)));
        for _ in 1..240 {
            gain.sample(0.25);
        }
        assert_eq!(gain.sample(0.25), 0.5);
        assert_eq!(gain.sample(-0.7), -1.);
        assert_eq!(gain.sample(0.8), 1.);
        levels.input.set(0);
        gain.update(&levels.input);
        assert_eq!(gain.sample(1.), 0.);
    }
}

#[test]
fn screen_volume_stereo() {
    let level = Level::new(100);
    let mut gain = Gain::new(&level);
    let original = [0x00, 0x60, 0x00, 0xa0];
    let mut frame = original;
    gain.stereo_pcm(&mut frame);
    assert_eq!(frame, original);
    level.set(200);
    gain.update(&level);
    for _ in 0..240 {
        frame = original;
        gain.stereo_pcm(&mut frame);
    }
    assert_eq!(frame, [255, 127, 0, 128]);
    level.set(0);
    gain.update(&level);
    gain.stereo_pcm(&mut frame);
    assert_eq!(frame, [0; 4]);
}
