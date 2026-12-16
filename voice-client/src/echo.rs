//! Partitioned frequency-domain adaptive echo canceller for 10 ms mono blocks.
//! The foreground filter never learns directly from the live microphone.
use rustfft::{num_complex::Complex32 as C, Fft, FftPlanner};
use std::{collections::BTreeMap, sync::Arc};
use voice_client::Frame;
const H: usize = 480;
const N: usize = H * 2;
const PARTS: usize = 16;
type Spectrum = [C; N];

pub type References = Vec<(u64, Frame)>;
#[derive(Default)]
pub struct Echo {
    filter: Option<Filter>,
}
impl Echo {
    pub fn apply(&mut self, mic: &mut Frame, references: &References) {
        if references.is_empty() {
            self.filter = None;
            return;
        }
        if self.filter.is_none() && !references.iter().any(|(_, r)| power(r) > 1e-7) {
            return;
        }
        self.filter
            .get_or_insert_with(Filter::new)
            .process(mic, references);
    }
}
fn power(f: &Frame) -> f32 {
    f.iter().map(|s| s * s).sum()
}
struct Filter {
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
    scratch: Vec<C>,
    paths: BTreeMap<u64, Path>,
    score: [f32; 3],
    age: u32,
}
struct Path {
    #[cfg(feature = "memory-diag")]
    _active: crate::memory::Active,
    history: Vec<Spectrum>,
    foreground: Vec<Spectrum>,
    candidate: Vec<Spectrum>,
    previous: Frame,
    cursor: usize,
    tail: usize,
}

impl Filter {
    fn new() -> Self {
        let mut planner = FftPlanner::new();
        let forward = planner.plan_fft_forward(N);
        let inverse = planner.plan_fft_inverse(N);
        let scratch = vec![
            C::default();
            forward
                .get_inplace_scratch_len()
                .max(inverse.get_inplace_scratch_len())
        ];
        Self {
            forward,
            inverse,
            scratch,
            paths: BTreeMap::new(),
            score: [0.; 3],
            age: 0,
        }
    }
}
impl Path {
    fn new() -> Self {
        let blocks = || vec![[C::default(); N]; PARTS];
        Self {
            #[cfg(feature = "memory-diag")]
            _active: crate::memory::Active::new(&crate::memory::PATHS),
            history: blocks(),
            foreground: blocks(),
            candidate: blocks(),
            previous: [0.; H],
            cursor: 0,
            tail: 0,
        }
    }
    fn push(&mut self, reference: &Frame, forward: &dyn Fft<f32>, scratch: &mut [C]) {
        if power(reference) > 1e-7 {
            self.tail = PARTS + 1;
        } else if self.tail == 0 {
            return;
        } else {
            self.tail -= 1;
        }
        self.cursor = (self.cursor + PARTS - 1) % PARTS;
        let x = &mut self.history[self.cursor];
        for (z, s) in x.iter_mut().zip(self.previous.iter().chain(reference)) {
            *z = C::new(*s, 0.);
        }
        self.previous = *reference;
        forward.process_with_scratch(x, scratch);
    }
}
impl Filter {
    fn process(&mut self, mic: &mut Frame, references: &References) {
        self.paths
            .retain(|id, _| references.iter().any(|(k, _)| k == id));
        for (id, r) in references {
            if power(r) > 1e-7 {
                self.paths.entry(*id).or_insert_with(Path::new);
            }
            if let Some(path) = self.paths.get_mut(id) {
                path.push(r, &*self.forward, &mut self.scratch);
            }
        }
        if self.paths.values().all(|p| p.tail == 0) {
            return;
        }
        // Fit the sum of all playback paths to a single microphone signal.
        // Independent adaptation would mistake the other speakers for speech.
        let mut estimate = [C::default(); N];
        let mut trial = [C::default(); N];
        let mut norm = [0.001f32; N];
        for path in self.paths.values().filter(|p| p.tail > 0) {
            for p in 0..PARTS {
                let x = &path.history[(p + path.cursor) % PARTS];
                for k in 0..N {
                    estimate[k] += x[k] * path.foreground[p][k];
                    trial[k] += x[k] * path.candidate[p][k];
                    norm[k] += x[k].norm_sqr();
                }
            }
        }
        for buf in [&mut estimate, &mut trial] {
            self.inverse.process_with_scratch(buf, &mut self.scratch);
        }
        let mut residual = [0.; H];
        let mut error = [C::default(); N];
        let mut trial_power = 0.;
        for i in 0..H {
            residual[i] = mic[i] - estimate[i + H].re / N as f32;
            let e = mic[i] - trial[i + H].re / N as f32;
            error[i + H].re = e;
            trial_power += e * e;
        }
        let input = power(mic);
        // Track sudden playback gain changes on a learned path. Only correct
        // a coherent echo, leaving unrelated near-end speech untouched.
        let mut cross = 0.;
        let mut predicted = 0.;
        for (&m, &r) in mic.iter().zip(&residual) {
            cross += m * (m - r);
            predicted += (m - r) * (m - r);
        }
        if predicted > 1e-9 && cross > 0. && cross * cross > 0.90 * predicted * input {
            let scale = (cross / predicted).clamp(0.33, 3.);
            for (r, &m) in residual.iter_mut().zip(mic.iter()) {
                *r = m - scale * (m - *r);
            }
        }
        let output = power(&residual);
        // An estimate may be out of date after the acoustic path changes.
        // Reject large increases and always preserve digital silence.
        if input >= 1e-9 && output < input * 1.25 && output.is_finite() {
            *mic = residual.map(|s| s.clamp(-1., 1.));
        }
        if input < 1e-9 {
            return;
        }
        for (avg, value) in self.score.iter_mut().zip([input, output, trial_power]) {
            *avg += 0.08 * (value - *avg);
        }
        let [dry, main, shadow] = self.score;
        self.age = self.age.saturating_add(1);
        if !shadow.is_finite() || shadow > dry * 3. {
            for path in self.paths.values_mut() {
                path.candidate.copy_from_slice(&path.foreground);
            }
            self.score = [0.; 3];
            self.age = 0;
            if main > dry * 2. {
                for path in self.paths.values_mut() {
                    path.foreground.fill([C::default(); N]);
                    path.candidate.fill([C::default(); N]);
                }
            }
            return;
        }
        if self.age >= 10 && shadow < (0.93 * main).min(0.65 * dry) && trial_power < input {
            for path in self.paths.values_mut() {
                path.foreground.copy_from_slice(&path.candidate);
            }
            self.score[1] = shadow;
            self.age = 0;
        }
        // Normalize each frequency independently, limiting adaptation during
        // near-end speech. Project each update onto a causal 480-tap impulse.
        self.forward
            .process_with_scratch(&mut error, &mut self.scratch);
        for k in 0..N {
            error[k] *= 0.85 / (norm[k] + error[k].norm_sqr() * 2.);
        }
        for path in self.paths.values_mut().filter(|p| p.tail > 0) {
            for p in 0..PARTS {
                let x = &path.history[(p + path.cursor) % PARTS];
                for k in 0..N {
                    trial[k] = x[k].conj() * error[k];
                }
                self.inverse
                    .process_with_scratch(&mut trial, &mut self.scratch);
                for v in &mut trial[..H] {
                    *v = C::new(v.re / N as f32, 0.);
                }
                trial[H..].fill(C::default());
                self.forward
                    .process_with_scratch(&mut trial, &mut self.scratch);
                for (w, d) in path.candidate[p].iter_mut().zip(trial) {
                    *w += d;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn noise(seed: &mut u32) -> Frame {
        std::array::from_fn(|_| {
            *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (*seed as i32) as f32 * 1e-10
        })
    }
    #[test]
    fn inactive_reference_is_a_bit_exact_bypass() {
        let mut echo = Echo::default();
        let mut seed = 7;
        let mut mic = noise(&mut seed);
        let before = mic;
        echo.apply(&mut mic, &vec![(1, [0.; H])]);
        assert_eq!(mic, before);
        assert!(echo.filter.is_none());
        echo.apply(&mut mic, &vec![(1, noise(&mut seed))]);
        assert!(echo.filter.is_some());
        echo.apply(&mut mic, &vec![]);
        assert!(echo.filter.is_none());
    }
    #[test]
    fn sudden_headphone_leak_gain() {
        let mut echo = Echo::default();
        let mut seed = 31;
        let mut last = [0.; H];
        for i in 0..360 {
            let r = noise(&mut seed);
            let mut mic = last.map(|v| v * if i < 350 { 0.06 } else { 0.14 });
            let dry = power(&mic);
            echo.apply(&mut mic, &vec![(1, r)]);
            if i >= 350 {
                assert!(power(&mic) < dry * 0.02)
            }
            last = r;
        }
    }
    #[test]
    fn two_playback_devices() {
        let mut echo = Echo::default();
        let mut seed = 83u32;
        let mut first = vec![0.; H * 16];
        let mut second = first.clone();
        let (mut dry, mut wet) = (0., 0.);
        for i in 0..500 {
            let a = noise(&mut seed);
            let b = noise(&mut seed);
            let t = first.len();
            first.extend(a);
            second.extend(b);
            let mut m: Frame =
                std::array::from_fn(|j| first[t + j - 597] * 0.35 + second[t + j - 3502] * 0.23);
            if i > 400 {
                dry += power(&m);
            }
            echo.apply(&mut m, &vec![(1, a), (2, b)]);
            if i > 400 {
                wet += power(&m);
            }
        }
        eprintln!("two devices {:.1} dB", 10. * (dry / wet).log10());
        assert!(wet < 0.1 * dry);
    }
    #[test]
    fn delayed_echo_and_double_talk() {
        let mut seed = 72;
        let mut echo = Echo::default();
        let mut history = vec![0.; H * 16];
        let (mut dry, mut wet, mut near, mut distortion) = (0., 0., 0., 0.);
        let now = std::time::Instant::now();
        for i in 0..350 {
            let r = noise(&mut seed);
            let start = history.len();
            history.extend_from_slice(&r);
            let voice = if i >= 300 { noise(&mut seed) } else { [0.; H] };
            let mut m: Frame = std::array::from_fn(|j| {
                voice[j] + history[start + j - 1657] * 0.41 - history[start + j - 4200] * 0.12
            });
            if (225..300).contains(&i) {
                dry += power(&m);
            }
            echo.apply(&mut m, &vec![(1, r)]);
            if (225..300).contains(&i) {
                wet += power(&m);
            }
            if i >= 300 {
                near += power(&voice);
                distortion += power(&std::array::from_fn(|j| m[j] - voice[j]));
            }
        }
        eprintln!(
            "echo reduction {:.1} dB, near speech/error {:.1} dB, test {:.3} ms/block",
            10. * (dry / wet).log10(),
            10. * (near / distortion).log10(),
            now.elapsed().as_secs_f32() * 1000. / 350.
        );
        assert!(wet < dry * 0.03);
        assert!(distortion < near * 0.02);
        let mut silent = [0.; H];
        echo.apply(&mut silent, &vec![(1, noise(&mut seed))]);
        assert_eq!(silent, [0.; H]);
        let mut m = noise(&mut seed);
        let before = m;
        echo.apply(&mut m, &vec![]);
        assert!(echo.filter.is_none());
        assert_eq!(before, m);
    }
}

// Both capture clients timestamp packets in 100 ns QPC units. Maintain a
// bounded, sample-indexed history. Missing playback is silence, never replay
// the last packet after playback stops.
pub fn sample_time(qpc: u64) -> u64 {
    (qpc / 625) * 3 + (qpc % 625 * 3 + 312) / 625
}
pub struct Timeline {
    samples: Vec<f32>,
    end: u64,
    lag: u64,
}
impl Default for Timeline {
    fn default() -> Self {
        Self {
            samples: vec![0.; H * 12],
            end: 0,
            lag: 0,
        }
    }
}
impl Timeline {
    pub fn push(&mut self, qpc: u64, count: usize, sample: impl Fn(usize) -> f32) {
        let mut start = sample_time(qpc);
        let len = self.samples.len() as u64;
        if self.end != 0 && start.abs_diff(self.end) <= 2 {
            start = self.end;
        }
        if start < self.end || start - self.end >= len {
            self.samples.fill(0.);
            self.lag = 0;
        } else {
            for i in self.end..start {
                self.samples[(i % len) as usize] = 0.;
            }
        }
        for i in 0..count {
            self.samples[((start + i as u64) % len) as usize] = sample(i);
        }
        self.end = start + count as u64;
    }
    pub fn read(&mut self, start: u64) -> Frame {
        // Render and capture packets can be out of phase. Keep the reference
        // offset stable so a late suffix is not discarded every 10 ms. Never
        // delay a microphone frame to wait for playback.
        let missing = (start + H as u64).saturating_sub(self.end);
        if missing < H as u64 && self.end > start {
            self.lag = self.lag.max(missing);
        }
        let start = start.saturating_sub(self.lag);
        let len = self.samples.len() as u64;
        std::array::from_fn(|i| {
            let t = start + i as u64;
            if t < self.end && self.end - t <= len {
                self.samples[(t % len) as usize]
            } else {
                0.
            }
        })
    }
}
#[test]
fn packet_timestamps_preserve_gaps_and_expire() {
    let mut history = Timeline::default();
    let now = 30_000_000;
    history.push(now, 240, |_| 0.25);
    history.push(now + 50_000, 240, |_| 0.5);
    let frame = history.read(sample_time(now));
    assert_eq!(frame[239], 0.25);
    assert_eq!(frame[240], 0.5);
    history.push(now + 200_000, 480, |_| 1.);
    assert_eq!(history.read(sample_time(now) + 480), [0.; 480]);
    history.push(now + 2_000_000, 480, |_| 1.);
    assert_eq!(history.read(sample_time(now)), [0.; 480]);
}

#[test]
fn loopback_late_by_half_a_block_preserves_audio() {
    let mut history = Timeline::default();
    let now = 30_000_000;
    for i in 0..4 {
        history.push(now + i * 100_000, 480, |j| (i * 480 + j as u64) as f32);
        let frame = history.read(sample_time(now) + i * 480 + 240);
        assert_eq!(frame[0], (i * 480) as f32);
        assert_eq!(frame[479], (i * 480 + 479) as f32);
    }
    assert_eq!(history.read(sample_time(now) + 4 * 480 + 240), [0.; 480]);
}
