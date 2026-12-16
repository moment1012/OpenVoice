//! One 10 ms post-denoising block. No extra audio queue or model inference.
use crate::{
    volume::{Gain, GainMode, Gate, Volumes},
    Frame,
};

const CEILING: f32 = 0.8912509; // -1 dBFS sample peak
pub struct Microphone {
    gate: Gate,
    manual: Gain,
    gain_db: f32,
    limiter: f32,
}

impl Microphone {
    pub fn new(v: &Volumes) -> Self {
        Self {
            gate: Gate::default(),
            manual: Gain::new(&v.input),
            gain_db: 0.,
            limiter: 1.,
        }
    }
    pub fn apply(&mut self, f: &mut Frame, v: &Volumes) {
        self.gate.apply(f, v);
        let previous = self.gain_db;
        self.gain_db = match v.mode() {
            GainMode::Manual => v.fixed() as f32,
            GainMode::Off => 0.,
        };
        self.manual.update(&v.input);
        let start = 10f32.powf(previous / 20.);
        let end = 10f32.powf(self.gain_db / 20.);
        let step = (end - start) / f.len() as f32;
        for (i, s) in f.iter_mut().enumerate() {
            *s = self.manual.unlimited(*s * (start + step * (i + 1) as f32));
        }
        self.limit(f);
    }
    fn limit(&mut self, f: &mut Frame) {
        // Anticipate peaks only within this already available block. Ramp
        // down toward the peak, recover gradually across subsequent blocks.
        let mut bounds = [1f32; 480];
        let mut bound = 1f32;
        for (b, s) in bounds.iter_mut().zip(f.iter()).rev() {
            bound = (bound + 1. / 96.).min(CEILING / s.abs().max(CEILING));
            *b = bound;
        }
        for (s, b) in f.iter_mut().zip(bounds) {
            self.limiter = (self.limiter + 0.00025 * (1. - self.limiter)).min(b);
            *s = (*s * self.limiter).clamp(-CEILING, CEILING);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tone(db: f32) -> Frame {
        let a = 2f32.sqrt() * 10f32.powf(db / 20.);
        std::array::from_fn(|i| a * (i as f32 * std::f32::consts::TAU / 240.).sin())
    }
    fn rms(f: &Frame) -> f32 {
        10. * (f.iter().map(|s| s * s).sum::<f32>() / 480.).log10()
    }
    fn steady(m: &mut Microphone, v: &Volumes, db: f32) -> Frame {
        let mut f = [0.; 480];
        for _ in 0..60 {
            f = tone(db);
            m.apply(&mut f, v);
        }
        f
    }
    #[test]
    fn default_preserves_speech_levels() {
        let v = Volumes::new([100, 100, 0]);
        assert_eq!(v.mode(), GainMode::Off);
        let mut mic = Microphone::new(&v);
        for db in [-40., -50., -12.] {
            assert!((rms(&steady(&mut mic, &v, db)) - db).abs() < 0.01);
        }
    }
    #[test]
    fn pauses_noise_and_clicks_do_not_build_gain() {
        let v = Volumes::new([100, 100, 0]);
        let mut mic = Microphone::new(&v);
        steady(&mut mic, &v, -42.);
        let tail = steady(&mut mic, &v, -65.);
        assert!((rms(&tail) + 65.).abs() < 0.01);
        for _ in 0..60 {
            let mut noise = std::array::from_fn(|i| if i % 2 == 0 { 0.006 } else { -0.006 });
            mic.apply(&mut noise, &v);
            assert_eq!(noise[0], 0.006);
            let mut click = [0.; 480];
            click[90] = 0.5;
            mic.apply(&mut click, &v);
            assert_eq!(click[90], 0.5);
        }
    }
    #[test]
    fn sudden_peaks_are_limited_even_in_manual_mode() {
        let v = Volumes::new([200, 100, 0]);
        let mut mic = Microphone::new(&v);
        steady(&mut mic, &v, -48.);
        v.set_fixed(24);
        for mode in [GainMode::Off, GainMode::Manual] {
            v.set_mode(mode);
            let mut f = tone(-4.);
            f[0] = 1.;
            f[479] = -1.;
            mic.apply(&mut f, &v);
            assert!(f.iter().all(|x| x.abs() <= CEILING));
            assert!(f[0] > 0. && f[479] < 0.);
        }
        v.input.set(0);
        assert_eq!(steady(&mut mic, &v, -30.), [0.; 480]);
    }
    #[test]
    fn manual_gain_survives_mode_changes() {
        let v = Volumes::new([100, 100, 0]);
        let mut mic = Microphone::new(&v);
        v.set_fixed(12);
        for (mode, input, expected) in [
            (GainMode::Manual, -48., -36.),
            (GainMode::Manual, -30., -18.),
            (GainMode::Off, -30., -30.),
            (GainMode::Manual, -30., -18.),
        ] {
            v.set_mode(mode);
            assert!((rms(&steady(&mut mic, &v, input)) - expected).abs() < 0.1);
        }
    }
    #[test]
    fn gate_precedes_fixed_gain_and_manual_trim_follows_it() {
        let v = Volumes::new([50, 100, 41]);
        v.set_mode(GainMode::Manual);
        v.set_fixed(12);
        let mut mic = Microphone::new(&v);
        assert_eq!(steady(&mut mic, &v, -45.), [0.; 480]);
        assert!((rms(&steady(&mut mic, &v, -32.)) + 26.02).abs() < 0.1);
        v.set_mode(GainMode::Off);
        assert!((rms(&steady(&mut mic, &v, -32.)) + 38.02).abs() < 0.1);
    }
}
