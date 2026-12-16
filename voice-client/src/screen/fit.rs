// Center the largest 16:9 rectangle inside the client area, in physical pixels.
pub fn fit(w: i32, h: i32) -> (i32, i32, i32, i32) {
    let width = w.min(h * 16 / 9);
    let height = h.min(w * 9 / 16);
    ((w - width) / 2, (h - height) / 2, width, height)
}
pub fn source(w: i32, h: i32, ow: i32, oh: i32) -> (i32, i32, i32, i32) {
    let width = (oh * w / h).clamp(2, ow) & !1;
    let height = (ow * h / w).clamp(2, oh) & !1;
    (
        ((ow - width) / 2) & !1,
        ((oh - height) / 2) & !1,
        width,
        height,
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sizes() {
        assert_eq!(source(900, 900, 1280, 720), (280, 0, 720, 720));
        assert_eq!(source(1920, 1080, 1920, 1080), (0, 0, 1920, 1080));
        assert_eq!(source(900, 900, 1920, 1080), (420, 0, 1080, 1080));
        assert_eq!(source(2560, 1080, 1920, 1080), (0, 134, 1920, 810));
        assert_eq!(fit(1920, 1080), (0, 0, 1920, 1080));
        assert_eq!(fit(2560, 1080), (320, 0, 1920, 1080));
        assert_eq!(fit(800, 600), (0, 75, 800, 450));
        assert_eq!(fit(0, 0), (0, 0, 0, 0));
        for w in [479, 801, 1366, 1921, 3840] {
            for h in [270, 601, 768, 1081, 2160] {
                let (x, y, a, b) = fit(w, h);
                assert!(x >= 0 && y >= 0 && x + a <= w && y + b <= h);
                assert!((a * 9 - b * 16).abs() < 16);
            }
        }
    }
}
