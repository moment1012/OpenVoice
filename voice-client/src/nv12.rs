//! GDI fallback only. The decoder may pad each row or the 1080p luma plane.
pub fn convert(
    src: &[u8],
    stride: usize,
    width: usize,
    height: usize,
    pixels: &mut Vec<u32>,
) -> bool {
    if width == 0
        || height == 0
        || width > 1920
        || height > 1080
        || !width.is_multiple_of(2)
        || !height.is_multiple_of(2)
        || !(width..=4096).contains(&stride)
    {
        return false;
    }
    let rows = if src.len() == stride * height * 3 / 2 {
        height
    } else if src.len() == stride * height.next_multiple_of(16) * 3 / 2 {
        height.next_multiple_of(16)
    } else {
        return false;
    };
    let (y, uv) = src.split_at(stride * rows);
    pixels.resize(width * height, 0);
    for (row, dst) in pixels.chunks_exact_mut(width).enumerate() {
        let uv = &uv[(row / 2) * stride..][..width];
        let y = &y[row * stride..][..width];
        for ((dst, y), pair) in dst
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(y.as_chunks::<2>().0.iter())
            .zip(uv.as_chunks::<2>().0.iter())
        {
            // Studio-range BT.709. A little-endian pixel is B,G,R,0.
            let u = i32::from(pair[0]) - 128;
            let v = i32::from(pair[1]) - 128;
            for i in 0..2 {
                let luma = 298 * (i32::from(y[i]) - 16) + 128;
                let channel = |c: i32| ((luma + c) >> 8).clamp(0, 255) as u32;
                dst[i] =
                    channel(459 * v) << 16 | channel(-55 * u - 136 * v) << 8 | channel(541 * u);
            }
        }
    }
    true
}

#[test]
fn studio_range_and_strides() {
    let mut out = Vec::new();
    assert!(convert(
        &[16, 235, 0, 0, 235, 16, 0, 0, 128, 128, 0, 0],
        4,
        2,
        2,
        &mut out
    ));
    assert_eq!(out, [0, 0xffffff, 0xffffff, 0]);
    assert!(convert(&[63, 63, 63, 63, 102, 240], 2, 2, 2, &mut out));
    assert!(out.iter().all(|c| c >> 16 >= 254 && c & 0xffff < 0x0202));
}
#[test]
fn padded_frame_and_invalid_sizes() {
    let mut out = Vec::new();
    let mut frame = vec![16; 4 * 1088 * 3 / 2];
    frame[4 * 1088..].fill(128);
    assert!(convert(&frame, 4, 4, 1080, &mut out));
    assert!(out.iter().all(|v| *v == 0));
    assert!(!convert(&frame[1..], 4, 4, 1080, &mut out));
    assert!(!convert(&frame, usize::MAX, 4, 1080, &mut out));
    assert!(!convert(&frame, 4, 3, 1080, &mut out));
}
