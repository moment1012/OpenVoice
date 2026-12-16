//! Shared-mode WASAPI reports its period in 100 ns units. Fill just the
//! next device period, even if the allocated buffer holds several periods.
pub fn period_frames(period: i64, capacity: u32) -> u32 {
    let frames = (period.max(1) as u64)
        .saturating_mul(48_000)
        .div_ceil(10_000_000);
    frames.min(capacity as u64) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn size_follows_endpoint_and_never_exceeds_capacity() {
        assert_eq!(period_frames(100_000, 1920), 480);
        assert_eq!(period_frames(50_000, 1920), 240);
        assert_eq!(period_frames(100_001, 1920), 481);
        assert_eq!(period_frames(200_000, 720), 720);
    }
}

use voice_client::Members;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cue {
    Joined,
    Left,
}

// Snapshot IDs only. Mute changes must not sound like members coming or going.
pub struct Chime {
    ids: Vec<u32>,
    cue: Cue,
    cursor: usize,
}
const NOTE: usize = 4800;
const OFFSET: usize = 3360;
const LENGTH: usize = NOTE + OFFSET;
impl Chime {
    pub fn new(members: Option<&Members>, joined: bool) -> Self {
        Self {
            ids: members
                .into_iter()
                .flat_map(|m| m.keys().copied())
                .collect(),
            cue: Cue::Joined,
            cursor: if joined { 0 } else { LENGTH },
        }
    }
    pub fn roster(&mut self, members: &Members) {
        if self.ids.iter().copied().eq(members.keys().copied()) {
            return;
        }
        let added = members.keys().any(|id| self.ids.binary_search(id).is_err());
        self.ids.clear();
        self.ids.extend(members.keys().copied());
        self.play(if added { Cue::Joined } else { Cue::Left });
    }
    pub fn play(&mut self, cue: Cue) {
        self.cue = cue;
        self.cursor = 0;
    }
    pub fn done(&self) -> bool {
        self.cursor >= LENGTH
    }
    pub fn sample(&mut self) -> f32 {
        if self.done() {
            return 0.;
        }
        let (a, b) = match self.cue {
            Cue::Joined => (523.25, 783.99),
            Cue::Left => (783.99, 523.25),
        };
        let i = self.cursor;
        self.cursor += 1;
        note(i, a) + i.checked_sub(OFFSET).map_or(0., |j| note(j, b))
    }
}
fn note(i: usize, hz: f32) -> f32 {
    if i >= NOTE {
        return 0.;
    }
    let n = i as f32;
    let attack = (n / 288.).min(1.);
    let decay = 1. - n / NOTE as f32;
    let phase = std::f32::consts::TAU * hz * n / 48_000.;
    0.105 * attack * decay * decay * (phase.sin() + 0.13 * (2. * phase).sin())
}

#[cfg(test)]
mod sound_tests {
    use super::*;
    #[test]
    fn cue_only_on_presence_change() {
        let mut roster = Members::from([(1, false), (3, true)]);
        let mut chime = Chime::new(Some(&roster), false);
        roster.insert(1, true);
        chime.roster(&roster);
        assert!(chime.done());
        roster.insert(2, false);
        chime.roster(&roster);
        assert_eq!(chime.cue, Cue::Joined);
        let joined: Vec<_> = (0..LENGTH).map(|_| chime.sample()).collect();
        assert!(chime.done());
        assert!(joined.iter().all(|v| v.abs() < 0.14));
        assert!(joined.iter().any(|v| v.abs() > 0.07));
        assert_eq!(chime.sample(), 0.);
        roster.remove(&2);
        chime.roster(&roster);
        assert_eq!(chime.cue, Cue::Left);
        let left: Vec<_> = (0..LENGTH).map(|_| chime.sample()).collect();
        assert_ne!(joined, left);
        assert_eq!(left[50], note(50, 783.99));
        assert_eq!(joined[50], note(50, 523.25));
        assert!(chime.done());
        assert!(Chime::new(None, false).done());
        assert!(!Chime::new(Some(&roster), true).done());
    }
}
