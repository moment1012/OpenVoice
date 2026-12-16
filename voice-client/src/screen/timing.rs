// SystemRelativeTime and WASAPI packet time are in 100 ns units.

pub fn due(pts: i64, deadline: i64) -> bool {
    pts >= 0 && pts + 20000 >= deadline
}
pub fn next(pts: i64, deadline: i64, period: i64) -> i64 {
    if pts - deadline >= period * 2 {
        pts + period
    } else {
        deadline + period
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cap() {
        let mut deadline = 0;
        let mut frames = 0;
        for i in 0..600 {
            let pts = i * 166667;
            if due(pts, deadline) {
                frames += 1;
                deadline = next(pts, deadline, 333333);
            }
        }
        assert_eq!(frames, 300);
        for hz in [60, 90, 120, 144, 165, 240] {
            let mut d = 0;
            let accepted = (0..hz * 10)
                .filter(|i| {
                    let p = i * 10_000_000 / hz;
                    if !due(p, d) {
                        return false;
                    }
                    d = next(p, d, 166667);
                    true
                })
                .count();
            assert_eq!(accepted, 600, "{hz} Hz");
        }
    }
    #[test]
    fn jittered_capture() {
        let mut d = 0;
        let mut n = 0;
        for i in 0..3600 {
            let pts = i * 166667 + if i % 2 == 0 { 12000 } else { -12000 };
            if due(pts, d) {
                d = next(pts, d, 166667);
                n += 1;
            }
        }
        assert_eq!(n, 3600);
    }
    #[test]
    fn stall() {
        assert!(!due(-1, 0));
        let d = next(10_000_000, 0, 166667);
        assert!(!due(10_001_000, d));
        assert!(due(10_166_666, d));
        assert!(due(10_333_333, d));
    }
}
