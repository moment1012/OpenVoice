//! Fixed B4 Focused graph with packed INT8 projections (opcode 19).
//! Offsets are in f32 elements. Each instruction writes only after its inputs.
use std::borrow::Cow;

#[repr(C, align(64))]
struct Aligned<const N: usize>([u8; N]);
static MODEL: Aligned<{ include_bytes!("focused.bin").len() }> =
    Aligned(*include_bytes!("focused.bin"));
const GRAPH: &[u8] = &MODEL.0;

// The exporter writes the header and instructions as whole little-endian words.
fn weights(offset: usize) -> Cow<'static, [f32]> {
    let bytes = &GRAPH[offset..];
    assert!(bytes.len().is_multiple_of(4));
    #[cfg(target_endian = "little")]
    {
        assert!(bytes.as_ptr().cast::<f32>().is_aligned());
        // SAFETY: this range lies in one immutable, aligned static allocation.
        // All f32 bit patterns are valid, including indices stored as raw bits.
        Cow::Borrowed(unsafe {
            std::slice::from_raw_parts(bytes.as_ptr().cast::<f32>(), bytes.len() / 4)
        })
    }
    #[cfg(target_endian = "big")]
    {
        Cow::Owned(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(f32::from_le_bytes)
                .collect(),
        )
    }
}
const STATE: usize = 56436;
pub struct Network {
    ops: Vec<[usize; 12]>,
    weights: Cow<'static, [f32]>,
    arena: Vec<f32>,
    state: usize,
    mask: usize,
}
impl Network {
    pub fn new() -> Self {
        let mut words = GRAPH
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_le_bytes(*b));
        let [size, state, mask, n] = std::array::from_fn(|_| words.next().unwrap() as usize);
        let mut arena = vec![0.; size];
        let mut ops: Vec<[usize; 12]> = Vec::with_capacity(n);
        for _ in 0..n {
            ops.push(std::array::from_fn(|_| words.next().unwrap() as usize));
        }
        let weights = weights((4 + n * 12) * 4);
        ops.retain(|&[op, d, len, a, ..]| {
            if op == 2 {
                arena[d..d + len].copy_from_slice(&weights[a..a + len]);
            }
            op != 2
        });
        let mut plan = Vec::with_capacity(ops.len());
        for inst in ops {
            let [op, d, n, a, ..] = inst;
            if op != 1 {
                plan.push(inst);
                continue;
            }
            let idx = &weights[a..a + n];
            let mut start = 0;
            let mut run = 0;
            for i in 1..=n {
                if i == n || idx[i].to_bits() != idx[i - 1].to_bits() + 1 {
                    if i - run >= 16 {
                        if run > start {
                            plan.push([
                                1,
                                d + start,
                                run - start,
                                a + start,
                                0,
                                0,
                                0,
                                0,
                                0,
                                0,
                                0,
                                0,
                            ]);
                        }
                        plan.push([
                            18,
                            d + run,
                            i - run,
                            idx[run].to_bits() as usize,
                            0,
                            0,
                            0,
                            0,
                            0,
                            0,
                            0,
                            0,
                        ]);
                        start = i;
                    }
                    run = i;
                }
            }
            if start < n {
                plan.push([1, d + start, n - start, a + start, 0, 0, 0, 0, 0, 0, 0, 0]);
            }
        }
        Self {
            ops: plan,
            weights,
            arena,
            state,
            mask,
        }
    }
    pub fn reset(&mut self) {
        self.arena[self.state..self.state + STATE].copy_from_slice(&self.weights[..STATE]);
    }
    pub fn run(&mut self, spec: &[f32]) {
        #[cfg(all(target_arch = "x86_64", not(feature = "portable")))]
        if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
            return unsafe { self.simd(spec) };
        }
        self.execute(spec)
    }
    #[cfg(all(target_arch = "x86_64", not(feature = "portable")))]
    #[target_feature(enable = "avx2,fma")]
    unsafe fn simd(&mut self, spec: &[f32]) {
        self.execute(spec)
    }
    #[inline(always)]
    fn execute(&mut self, spec: &[f32]) {
        self.arena[..962].copy_from_slice(spec);
        // Only real frames advance this state. Reuse the previous output in place.
        self.arena.copy_within(self.state..self.state + STATE, 962);
        let w = &self.weights;
        for &[op, d, n, a, b, c, h, j, k, l, s, g] in &self.ops {
            let (buf, out) = self.arena.split_at_mut(d);
            let y = &mut out[..n];
            if op == 18 {
                y.copy_from_slice(&buf[a..a + n]);
                continue;
            }
            if op == 1 {
                for (v, index) in y.iter_mut().zip(&w[a..a + n]) {
                    *v = buf[index.to_bits() as usize];
                }
                continue;
            }
            let x = &buf[a..];
            match op {
                3..=6 => {
                    let z = &buf[b..b + c];
                    for (o, u) in y.chunks_exact_mut(c).zip(x.chunks_exact(c)) {
                        match op {
                            3 => {
                                for i in 0..c {
                                    o[i] = u[i] + z[i]
                                }
                            }
                            4 => {
                                for i in 0..c {
                                    o[i] = u[i] - z[i]
                                }
                            }
                            5 => {
                                for i in 0..c {
                                    o[i] = u[i] * z[i]
                                }
                            }
                            _ => {
                                for i in 0..c {
                                    o[i] = u[i] / z[i]
                                }
                            }
                        }
                    }
                }
                7..=12 => {
                    let x = &x[..n];
                    match op {
                        7 => {
                            for i in 0..n {
                                y[i] = x[i] * x[i]
                            }
                        }
                        8 => {
                            for i in 0..n {
                                y[i] = x[i].sqrt()
                            }
                        }
                        9 => {
                            for i in 0..n {
                                y[i] = x[i].ln()
                            }
                        }
                        10 => {
                            for i in 0..n {
                                y[i] = x[i].max(0.)
                            }
                        }
                        11 => {
                            for i in 0..n {
                                y[i] = sigmoid(x[i])
                            }
                        }
                        _ => {
                            for i in 0..n {
                                y[i] = tanh(x[i])
                            }
                        }
                    }
                }
                13 => {
                    for (o, u) in y.iter_mut().zip(x.as_chunks::<2>().0) {
                        *o = u[0] + u[1]
                    }
                }
                19 => quantized(&x[..256], &w[b..b + 768 + 49152], &w[c..c + 768], y),
                14 => linear(&x[..n / j * h], &w[b..b + h * j], &w[c..c + j], y),
                15 => {
                    for (v, u) in y
                        .as_chunks_mut::<64>()
                        .0
                        .iter_mut()
                        .zip(x.as_chunks::<64>().0)
                    {
                        let mean = u.iter().sum::<f32>() / 64.;
                        let inv = (u.iter().map(|x| (x - mean) * (x - mean)).sum::<f32>() / 64.
                            + 1e-5)
                            .sqrt()
                            .recip();
                        for i in 0..64 {
                            v[i] = (u[i] - mean) * inv * w[b + i] + w[c + i];
                        }
                    }
                }
                16 => gru(&x[..n / 2], w, [[b, c], [h, j]], k, y),
                17 => conv(x, &w[b..], &w[c..], y, [h, j, k, l, s, g]),
                _ => unreachable!(),
            }
        }
    }
    pub fn output(&self) -> &[f32] {
        &self.arena[self.state..self.state + STATE]
    }
    pub fn mask(&self) -> &[f32] {
        &self.arena[self.mask..self.mask + 481]
    }
}

// Range reduction followed by a degree-7 exponential on [-ln(2)/2, ln(2)/2].
// Clipping the negative tail avoids subnormals. All operations vectorize.
#[inline(always)]
fn sigmoid(x: f32) -> f32 {
    let a = (-x.abs()).max(-80.);
    // Adding 1.5 * 2^23 rounds the small scaled exponent to an integer.
    let k = (a * std::f32::consts::LOG2_E + 12582912.) - 12582912.;
    let r = (a - k * 0.6933594) + k * 0.00021219444;
    let p = 1.
        + r * (1.
            + r * (0.5
                + r * (1. / 6. + r * (1. / 24. + r * (1. / 120. + r * (1. / 720. + r / 5040.))))));
    let e = p * f32::from_bits(((k as i32 + 127) as u32) << 23);
    let d = 1. + e;
    if x >= 0. {
        1. / d
    } else {
        e / d
    }
}
#[inline(always)]
fn tanh(x: f32) -> f32 {
    2. * sigmoid(2. * x) - 1.
}

#[inline]
fn axpy(y: &mut [f32], x: &[f32], a: f32) {
    for (o, &v) in y.iter_mut().zip(x) {
        *o += a * v;
    }
}
#[inline(always)]
fn linear(x: &[f32], w: &[f32], bias: &[f32], y: &mut [f32]) {
    let n = bias.len();
    let k = w.len() / n;
    #[cfg(all(target_arch = "x86_64", not(feature = "portable")))]
    if n.is_multiple_of(32) && is_x86_feature_detected!("fma") && is_x86_feature_detected!("avx2") {
        // SAFETY: instruction support checked above, dimensions validated in packed.
        unsafe { packed(x, w, bias, y, n, false) };
        return;
    }
    let tile = if n.is_multiple_of(32) { 32 } else { n };
    for (row, o) in x.chunks_exact(k).zip(y.chunks_exact_mut(n)) {
        for ((out, block), b) in o
            .chunks_exact_mut(tile)
            .zip(w.chunks_exact(k * tile))
            .zip(bias.chunks_exact(tile))
        {
            out.copy_from_slice(b);
            for (&a, v) in row.iter().zip(block.chunks_exact(tile)) {
                if tile == 32 {
                    axpy(&mut out[..32], &v[..32], a)
                } else {
                    axpy(out, v, a)
                }
            }
        }
    }
}
#[inline(always)]
fn gru(x: &[f32], w: &[f32], offsets: [[usize; 2]; 2], bias: usize, y: &mut [f32]) {
    // ONNX bidirectional GRU, linear_before_reset, gate order z,r,h.
    for (dir, [a, b]) in offsets.into_iter().enumerate() {
        let mut h = [0.; 64];
        let bias = &w[bias + dir * 384..];
        let mut all = [0.; 48 * 192];
        linear(
            x,
            &w[a..a + 64 * 192],
            &bias[..192],
            &mut all[..x.len() * 3],
        );
        let mut rec = [0.; 192];
        let steps = x.len() / 64;
        for t in 0..steps {
            let pos = if dir == 0 { t } else { steps - t - 1 };
            let input = &all[pos * 192..][..192];
            if t == 0 {
                rec.copy_from_slice(&bias[192..384]);
            } else {
                linear(&h, &w[b..b + 64 * 192], &bias[192..384], &mut rec);
            }
            #[cfg(all(target_arch = "x86_64", not(feature = "portable")))]
            if is_x86_feature_detected!("avx2") {
                unsafe { gates(&mut h, input, &rec) };
                let start = pos * 128 + dir * 64;
                y[start..start + 64].copy_from_slice(&h);
                continue;
            }
            for i in 0..64 {
                let z = sigmoid(input[i] + rec[i]);
                let r = sigmoid(input[64 + i] + rec[64 + i]);
                let v = tanh(input[128 + i] + r * rec[128 + i]);
                h[i] = (1. - z) * v + z * h[i];
            }
            let start = pos * 128 + dir * 64;
            y[start..start + 64].copy_from_slice(&h);
        }
    }
}
#[inline(always)]
fn conv(x: &[f32], w: &[f32], bias: &[f32], y: &mut [f32], params: [usize; 6]) {
    let [width, ow, rows, kw, stride, groups] = params;
    #[cfg(all(target_arch = "x86_64", not(feature = "portable")))]
    if groups == 1
        && kw == 1
        && width == ow
        && width.is_multiple_of(32)
        && is_x86_feature_detected!("avx2")
        && is_x86_feature_detected!("fma")
    {
        let oc = y.len() / width;
        // SAFETY: feature checks and validated dimensions in packed.
        unsafe {
            packed(
                &w[..oc * rows],
                &x[..rows * width],
                &bias[..oc],
                y,
                width,
                true,
            )
        };
        return;
    }
    #[cfg(all(target_arch = "x86_64", not(feature = "portable")))]
    if groups == 1
        && kw == 1
        && width == ow
        && width.is_multiple_of(8)
        && is_x86_feature_detected!("avx2")
    {
        unsafe {
            pointwise(
                &x[..rows * width],
                &w[..y.len() / width * rows],
                bias,
                y,
                width,
                rows,
            )
        };
        return;
    }
    for (i, o) in y.chunks_exact_mut(ow).enumerate() {
        o.fill(bias[i]);
        let offset = if groups == 1 { 0 } else { i * rows * width };
        for r in 0..rows {
            let u = &x[offset + r * width..offset + (r + 1) * width];
            let f = &w[(i * rows + r) * kw..];
            match (kw, stride) {
                (1, 1) => axpy(o, u, f[0]),
                (3, 1) => {
                    axpy(&mut o[1..], &u[..width - 1], f[0]);
                    axpy(o, u, f[1]);
                    axpy(&mut o[..width - 1], &u[1..], f[2]);
                }
                (3, _) => {
                    o[0] += u[0] * f[1] + u[1] * f[2];
                    for (v, q) in o[1..]
                        .iter_mut()
                        .zip(u[stride - 1..].windows(3).step_by(stride))
                    {
                        *v += q[0] * f[0] + q[1] * f[1] + q[2] * f[2];
                    }
                }
                _ => unreachable!(),
            }
        }
    }
}

// Two independent rows share each 32-column weight tile. No alignment assumptions.
#[cfg(all(target_arch = "x86_64", not(feature = "portable")))]
#[target_feature(enable = "avx2,fma")]
unsafe fn packed(x: &[f32], w: &[f32], bias: &[f32], y: &mut [f32], n: usize, conv: bool) {
    use std::arch::x86_64::*;
    let k = w.len() / n;
    let rows = x.len() / k;
    assert!(n.is_multiple_of(32) && w.len() == n * k && y.len() == rows * n);
    assert!(bias.len() >= if conv { rows } else { n });
    let step = if conv { n } else { 32 };
    // SAFETY: each tile spans [col,col+32) within a row. x and y have
    // at least rows complete rows, w has k*32 floats per tile.
    unsafe {
        for col in (0..n).step_by(32) {
            let b = bias.as_ptr().add(if conv { 0 } else { col });
            let init = if conv {
                [_mm256_setzero_ps(); 4]
            } else {
                [
                    _mm256_loadu_ps(b),
                    _mm256_loadu_ps(b.add(8)),
                    _mm256_loadu_ps(b.add(16)),
                    _mm256_loadu_ps(b.add(24)),
                ]
            };
            let base = w.as_ptr().add(if conv { col } else { col * k });
            let mut r = 0;
            if rows == 1 && k == 64 && n == 192 && !conv {
                let mut acc = init;
                for i in 0..64 {
                    let v = _mm256_set1_ps(*x.get_unchecked(i));
                    for (lane, dst) in acc.iter_mut().enumerate() {
                        *dst =
                            _mm256_fmadd_ps(v, _mm256_loadu_ps(base.add(i * 32 + lane * 8)), *dst);
                    }
                }
                for (lane, &v) in acc.iter().enumerate() {
                    _mm256_storeu_ps(y.as_mut_ptr().add(col + lane * 8), v);
                }
                continue;
            }
            while r + 1 < rows {
                let mut acc = [init; 2];
                if conv {
                    for j in 0..2 {
                        acc[j] = [_mm256_set1_ps(bias[r + j]); 4];
                    }
                }
                for i in 0..k {
                    let ptr = base.add(i * step);
                    for (j, row) in acc.iter_mut().enumerate() {
                        let v = _mm256_set1_ps(*x.get_unchecked((r + j) * k + i));
                        for (lane, dst) in row.iter_mut().enumerate() {
                            *dst = _mm256_fmadd_ps(v, _mm256_loadu_ps(ptr.add(lane * 8)), *dst);
                        }
                    }
                }
                for (j, row) in acc.iter().enumerate() {
                    for (lane, &v) in row.iter().enumerate() {
                        _mm256_storeu_ps(y.as_mut_ptr().add((r + j) * n + col + lane * 8), v);
                    }
                }
                r += 2;
            }
            while r < rows {
                let mut acc = if conv {
                    [_mm256_set1_ps(bias[r]); 4]
                } else {
                    init
                };
                for i in 0..k {
                    let v = _mm256_set1_ps(*x.get_unchecked(r * k + i));
                    for (lane, dst) in acc.iter_mut().enumerate() {
                        *dst = _mm256_fmadd_ps(
                            v,
                            _mm256_loadu_ps(base.add(i * step + lane * 8)),
                            *dst,
                        );
                    }
                }
                for (lane, &v) in acc.iter().enumerate() {
                    _mm256_storeu_ps(y.as_mut_ptr().add(r * n + col + lane * 8), v);
                }
                r += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn weights_match_exported_bits_and_share_storage() {
        let a = Network::new();
        let n = u32::from_le_bytes(GRAPH[12..16].try_into().unwrap()) as usize;
        let raw = &GRAPH[16 + n * 48..];
        assert_eq!(a.weights.len() * 4, raw.len());
        assert!(a
            .weights
            .iter()
            .zip(raw.as_chunks::<4>().0)
            .all(|(v, b)| v.to_le_bytes() == *b));
        #[cfg(target_endian = "little")]
        {
            let b = Network::new();
            assert_eq!(a.weights.as_ptr().cast::<u8>(), raw.as_ptr());
            assert_eq!(a.weights.as_ptr(), b.weights.as_ptr());
            assert_ne!(a.arena.as_ptr(), b.arena.as_ptr());
        }
    }
    #[test]
    fn activation_accuracy() {
        for i in -10000..=10000 {
            let x = i as f32 / 100.;
            assert!((sigmoid(x) - 1. / (1. + (-x).exp())).abs() < 2e-7);
            assert!((tanh(x) - x.tanh()).abs() < 4e-7);
        }
    }
    #[test]
    fn tiled_linear_with_odd_rows() {
        let (m, k, n) = (5, 17, 96);
        let data = |len| (0..len).map(|i| (i as f32 * 0.1).sin()).collect::<Vec<_>>();
        let x = data(m * k);
        let w = data(k * n);
        let b = data(n);
        let mut out = vec![0.; m * n];
        linear(&x, &w, &b, &mut out);
        for row in 0..m {
            for col in 0..n {
                let mut sum = b[col];
                for j in 0..k {
                    sum += x[row * k + j] * w[(col / 32 * k + j) * 32 + col % 32];
                }
                assert!((out[row * n + col] - sum).abs() < 5e-6);
            }
        }
    }
}

// Per-output weight scales and a dynamic, symmetric scale per input vector.
fn quantized(x: &[f32], data: &[f32], bias: &[f32], y: &mut [f32]) {
    let max = x.iter().fold(0f32, |m, v| m.max(v.abs()));
    if max <= 1e-20 {
        y.copy_from_slice(bias);
        return;
    }
    let scale = max / 127.;
    let a: [i8; 256] = std::array::from_fn(|i| (x[i] / scale).round().clamp(-127., 127.) as i8);
    let (s, w) = data.split_at(768);
    // Packed bytes from the immutable model. No alignment requirement for i8.
    let bytes =
        unsafe { std::slice::from_raw_parts(w.as_ptr().cast::<i8>(), std::mem::size_of_val(w)) };
    let mut acc = [0i32; 768];
    #[cfg(all(target_arch = "x86_64", not(feature = "portable")))]
    if is_x86_feature_detected!("avx2") {
        unsafe { dot8(&a, bytes, &mut acc) }
    } else {
        scalar8(&a, bytes, &mut acc)
    }
    #[cfg(not(all(target_arch = "x86_64", not(feature = "portable"))))]
    scalar8(&a, bytes, &mut acc);
    for i in 0..768 {
        y[i] = bias[i] + (acc[i] as f32) * (scale * s[i]);
    }
}
fn scalar8(x: &[i8; 256], w: &[i8], out: &mut [i32; 768]) {
    for (block, weights) in out
        .as_chunks_mut::<64>()
        .0
        .iter_mut()
        .zip(w.as_chunks::<16384>().0.iter())
    {
        for (a, tile) in x
            .as_chunks::<4>()
            .0
            .iter()
            .zip(weights.as_chunks::<256>().0.iter())
        {
            for (o, row) in block.iter_mut().zip(tile.as_chunks::<4>().0.iter()) {
                for j in 0..4 {
                    *o += a[j] as i32 * row[j] as i32;
                }
            }
        }
    }
}
#[cfg(all(target_arch = "x86_64", not(feature = "portable")))]
#[target_feature(enable = "avx2")]
unsafe fn dot8(x: &[i8; 256], w: &[i8], out: &mut [i32; 768]) {
    use std::arch::x86_64::*;
    assert_eq!(w.len(), 768 * 256);
    // Each tile holds 64 outputs x 256 inputs. The absolute input is <=127,
    // so a pair of products fits i16. The full dot fits i32.
    for (block, weights) in out
        .as_chunks_mut::<64>()
        .0
        .iter_mut()
        .zip(w.as_chunks::<16384>().0.iter())
    {
        let mut sums = [_mm256_setzero_si256(); 8];
        for (a, tile) in x
            .as_chunks::<4>()
            .0
            .iter()
            .zip(weights.as_chunks::<256>().0.iter())
        {
            let v = _mm256_set1_epi32(a.as_ptr().cast::<i32>().read_unaligned());
            let mag = _mm256_abs_epi8(v);
            for (j, sum) in sums.iter_mut().enumerate() {
                let q = _mm256_loadu_si256(tile.as_ptr().add(j * 32).cast());
                let pair = _mm256_maddubs_epi16(mag, _mm256_sign_epi8(q, v));
                *sum = _mm256_add_epi32(*sum, _mm256_madd_epi16(pair, _mm256_set1_epi16(1)));
            }
        }
        for (j, val) in sums.iter().enumerate() {
            _mm256_storeu_si256(block.as_mut_ptr().add(j * 8).cast(), *val);
        }
    }
}
#[cfg(all(test, target_arch = "x86_64", not(feature = "portable")))]
#[test]
fn check_dot() {
    if !is_x86_feature_detected!("avx2") {
        return;
    }
    let w: Vec<i8> = (0..768 * 256)
        .map(|i| ((i * 73 % 255) - 127) as i8)
        .collect();
    for x in [
        [127i8; 256],
        [-127; 256],
        std::array::from_fn(|i| (i % 255) as i8).map(|a| a.max(-127)),
    ] {
        let mut a = [0; 768];
        let mut b = [0; 768];
        scalar8(&x, &w, &mut a);
        unsafe { dot8(&x, &w, &mut b) };
        assert_eq!(a, b);
    }
}

#[cfg(all(target_arch = "x86_64", not(feature = "portable")))]
#[target_feature(enable = "avx2")]
unsafe fn pointwise(x: &[f32], w: &[f32], bias: &[f32], y: &mut [f32], width: usize, rows: usize) {
    use std::arch::x86_64::*;
    // Group output channels in fours, with independent sums in input order.
    assert!(width.is_multiple_of(8) && y.len().is_multiple_of(width * 4));
    assert_eq!(x.len(), width * rows);
    assert_eq!(w.len(), y.len() / width * rows);
    for i in (0..y.len() / width).step_by(4) {
        for col in (0..width).step_by(8) {
            let mut sum = std::array::from_fn::<_, 4, _>(|j| _mm256_set1_ps(bias[i + j]));
            for k in 0..rows {
                let v = _mm256_loadu_ps(x.as_ptr().add(k * width + col));
                for (j, s) in sum.iter_mut().enumerate() {
                    *s = _mm256_add_ps(
                        *s,
                        _mm256_mul_ps(v, _mm256_set1_ps(*w.get_unchecked((i + j) * rows + k))),
                    );
                }
            }
            for (j, s) in sum.iter().enumerate() {
                _mm256_storeu_ps(y.as_mut_ptr().add((i + j) * width + col), *s);
            }
        }
    }
}

#[cfg(all(target_arch = "x86_64", not(feature = "portable")))]
#[target_feature(enable = "avx2")]
unsafe fn gates(h: &mut [f32; 64], x: &[f32], r: &[f32; 192]) {
    use std::arch::x86_64::*;
    assert_eq!(x.len(), 192);
    // Compute eight gates per vector, using the same rounded polynomial as sigmoid().
    let c = |f| _mm256_set1_ps(f);
    let sig = |v: __m256| {
        let a = _mm256_max_ps(_mm256_or_ps(v, c(-0.0)), c(-80.));
        let k = _mm256_sub_ps(
            _mm256_add_ps(_mm256_mul_ps(a, c(std::f32::consts::LOG2_E)), c(12582912.)),
            c(12582912.),
        );
        let t = _mm256_add_ps(
            _mm256_sub_ps(a, _mm256_mul_ps(k, c(0.6933594))),
            _mm256_mul_ps(k, c(0.00021219444)),
        );
        let mut p = _mm256_add_ps(c(1. / 720.), _mm256_div_ps(t, c(5040.)));
        for coef in [1. / 120., 1. / 24., 1. / 6., 0.5, 1., 1.] {
            p = _mm256_add_ps(c(coef), _mm256_mul_ps(t, p));
        }
        let exp = _mm256_slli_epi32::<23>(_mm256_add_epi32(
            _mm256_cvttps_epi32(k),
            _mm256_set1_epi32(127),
        ));
        let e = _mm256_mul_ps(p, _mm256_castsi256_ps(exp));
        _mm256_div_ps(
            _mm256_blendv_ps(e, c(1.), _mm256_cmp_ps::<_CMP_GE_OQ>(v, c(0.))),
            _mm256_add_ps(c(1.), e),
        )
    };
    for i in (0..64).step_by(8) {
        let a = |j: usize| _mm256_loadu_ps(x.as_ptr().add(i + j));
        let b = |j: usize| _mm256_loadu_ps(r.as_ptr().add(i + j));
        let z = sig(_mm256_add_ps(a(0), b(0)));
        let reset = sig(_mm256_add_ps(a(64), b(64)));
        let t = _mm256_add_ps(a(128), _mm256_mul_ps(reset, b(128)));
        let v = _mm256_sub_ps(_mm256_mul_ps(c(2.), sig(_mm256_mul_ps(c(2.), t))), c(1.));
        let old = _mm256_loadu_ps(h.as_ptr().add(i));
        _mm256_storeu_ps(
            h.as_mut_ptr().add(i),
            _mm256_add_ps(
                _mm256_mul_ps(_mm256_sub_ps(c(1.), z), v),
                _mm256_mul_ps(z, old),
            ),
        );
    }
}

#[cfg(all(feature = "memory-diag", windows))]
pub(super) fn mapping() -> (*const u8, usize) {
    (GRAPH.as_ptr(), GRAPH.len())
}
