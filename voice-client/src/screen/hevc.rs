use std::borrow::Cow;

fn start(data: &[u8]) -> bool {
    data.starts_with(&[0, 0, 0, 1]) || data.starts_with(&[0, 0, 1])
}

fn nal(out: &mut Vec<u8>, data: &[u8]) -> Option<()> {
    if data.len() < 2 || data.len() + out.len() + 4 > 2_000_000 {
        return None;
    }
    out.extend([0, 0, 0, 1]);
    out.extend_from_slice(data);
    Some(())
}

pub(super) fn header(data: &[u8]) -> Option<(Cow<'_, [u8]>, usize)> {
    if data.is_empty() || start(data) {
        return Some((Cow::Borrowed(data), 0));
    }
    // HEVCDecoderConfigurationRecord. Keep only VPS/SPS/PPS.
    let fixed = data.get(..23)?;
    if fixed[0] != 1 {
        return None;
    }
    let length = usize::from(fixed[21] & 3) + 1;
    let mut arrays = &data[23..];
    let mut out = Vec::new();
    for _ in 0..fixed[22] {
        let ([kind, high, low], rest) = arrays.split_first_chunk()?;
        arrays = rest;
        for _ in 0..u16::from_be_bytes([*high, *low]) {
            let (size, rest) = arrays.split_first_chunk()?;
            let (parameter, rest) =
                rest.split_at_checked(usize::from(u16::from_be_bytes(*size)))?;
            if (32..=34).contains(&(kind & 63)) {
                nal(&mut out, parameter)?;
            }
            arrays = rest;
        }
    }
    if !arrays.is_empty() || out.is_empty() {
        return None;
    }
    Some((Cow::Owned(out), length))
}

pub(super) fn sample(mut data: &[u8], length: usize) -> Option<Cow<'_, [u8]>> {
    let original = data;
    if length == 0 && start(data) {
        return Some(Cow::Borrowed(data));
    }
    let length = if length == 0 { 4 } else { length };
    let mut annex = || {
        let mut out = Vec::with_capacity(data.len().min(2_000_000));
        while !data.is_empty() {
            let (prefix, rest) = data.split_at_checked(length)?;
            let size = prefix
                .iter()
                .fold(0usize, |n, byte| n * 256 + usize::from(*byte));
            let (unit, rest) = rest.split_at_checked(size)?;
            nal(&mut out, unit)?;
            data = rest;
        }
        (!out.is_empty()).then_some(Cow::Owned(out))
    };
    annex().or_else(|| start(original).then_some(Cow::Borrowed(original)))
}

#[test]
fn converts_hvcc_and_variable_length_samples() {
    let mut config = vec![0; 23];
    config[0] = 1;
    config[21] = 1;
    config[22] = 1;
    config.extend([32, 0, 1, 0, 2, 64, 1]);
    let (header, size) = header(&config).unwrap();
    assert_eq!(&*header, &[0, 0, 0, 1, 64, 1]);
    assert_eq!(size, 2);
    assert_eq!(
        &*sample(&[0, 2, 38, 1], size).unwrap(),
        &[0, 0, 0, 1, 38, 1]
    );
    assert!(sample(&[0, 2, 38], size).is_none());
}
