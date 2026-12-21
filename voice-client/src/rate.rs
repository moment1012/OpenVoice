// Quality codes on the control channel: unknown, stable, moderate loss, severe loss.
pub fn quality(received: u32, missed: u32) -> u8 {
    let total = u64::from(received) + u64::from(missed);
    let lost = u64::from(missed) * 100;
    if missed >= 3 && lost >= total * 3 {
        3
    } else if missed >= 2 && lost >= total {
        2
    } else if received >= 15 && missed == 0 {
        1
    } else {
        0
    }
}
#[derive(Default)]
pub struct Control {
    clean: u8,
    worst: u8,
    started: Option<u64>,
}
impl Control {
    pub fn observe(&mut self, ms: u64, q: u8, kbps: u32) -> Option<u32> {
        self.worst = self.worst.max(q);
        if ms.saturating_sub(*self.started.get_or_insert(ms)) < 2000 {
            return None;
        }
        self.started = Some(ms);
        let q = std::mem::take(&mut self.worst);
        if q == 1 {
            self.clean += 1
        } else {
            self.clean = 0
        }
        let next = match q {
            3 => kbps * 7 / 10,
            2 => kbps * 85 / 100,
            1 if self.clean >= 3 => {
                self.clean = 0;
                kbps + 500
            }
            _ => kbps,
        }
        .clamp(2000, voice_server::screen::MAX_VIDEO_KBPS);
        (next != kbps).then_some(next)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounds_and_recovery() {
        let mut c = Control::default();
        let mut rate = 6000;
        for i in 0..=10 {
            rate = c.observe(i * 2000, 3, rate).unwrap_or(rate)
        }
        assert_eq!(rate, 2000);
        for i in 11..=12 {
            assert_eq!(c.observe(i * 2000, 1, rate), None)
        }
        for i in 13..=125 {
            rate = c.observe(i * 2000, 1, rate).unwrap_or(rate)
        }
        assert_eq!(rate, 20000);
        assert_eq!(c.observe(252000, 0, rate), None);
        assert_eq!(c.observe(254000, 2, rate), Some(17000));
    }
    #[test]
    fn measured_loss() {
        assert_eq!(quality(0, 0), 0);
        assert_eq!(quality(100, 0), 1);
        assert_eq!(quality(100, 2), 2);
        assert_eq!(quality(96, 4), 3);
    }
}
