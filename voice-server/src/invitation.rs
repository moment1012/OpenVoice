//! Self-contained, copy-only invitations. The TLS key is checked before registration.
use base64ct::{Base64UrlUnpadded as B64, Encoding};
pub fn address(s: &str) -> bool {
    let Some((host, port)) = s.split_once(':') else {
        return false;
    };
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|p| {
            !p.is_empty()
                && p.len() <= 63
                && !p.starts_with('-')
                && !p.ends_with('-')
                && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        && port.parse::<u16>().is_ok_and(|p| p != 0)
}
pub fn encode(addr: &str, pin: &str, token: &str) -> Option<String> {
    if !address(addr) {
        return None;
    }
    let mut bytes = Vec::new();
    for v in [pin, token] {
        if v.len() != 64 || !v.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        for i in (0..64).step_by(2) {
            bytes.push(u8::from_str_radix(&v[i..i + 2], 16).ok()?)
        }
    }
    bytes.extend(addr.as_bytes());
    Some(format!("VOICE-{}", B64::encode_string(&bytes)))
}
pub fn decode(s: &str) -> Option<(String, String, String)> {
    if s.len() > 450 {
        return None;
    }
    let data = B64::decode_vec(s.strip_prefix("VOICE-")?).ok()?;
    let addr = std::str::from_utf8(data.get(64..)?).ok()?;
    if !address(addr) {
        return None;
    }
    let hex = |b: &[u8]| b.iter().map(|v| format!("{v:02x}")).collect();
    Some((addr.into(), hex(&data[..32]), hex(&data[32..64])))
}
#[test]
fn round_trip() {
    let t = encode("127.0.0.1:47443", &"12".repeat(32), &"af".repeat(32)).unwrap();
    assert_eq!(
        decode(&t),
        Some(("127.0.0.1:47443".into(), "12".repeat(32), "af".repeat(32)))
    );
    assert!(decode("VOICE-abc").is_none());
    assert!(encode("x:0", &"12".repeat(32), &"af".repeat(32)).is_none());
}
