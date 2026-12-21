//! One VA-API decoder per publication. Requested renditions share its GPU surfaces.
use std::{
    io::{self, Read, Write},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc,
    },
    thread,
};

const MAX_FRAME: usize = 2_097_152;
const VIDEO_PID: u16 = 0x100;
pub const VIDEO_MASK: u8 = (1 << 2) | (1 << 3) | (1 << 4);
const CLOCK_MASK: u64 = (1 << 33) - 1;

#[derive(Clone)]
pub struct Pool(Arc<AtomicUsize>);
impl Pool {
    pub fn from_env() -> Option<Self> {
        // Opt in only on a server with a working VA-API render node and FFmpeg.
        (cfg!(target_os = "linux")
            && std::env::var_os("VOICE_SCREEN_VAAPI").as_deref() == Some("1".as_ref()))
        .then(|| Self(Arc::default()))
    }

    pub fn start(&self, mask: u8, profile: [u8; 2], codec: Codec) -> io::Result<Encoder> {
        let tiers: Vec<_> = (2..5).filter(|i| mask & (1 << i) != 0).collect();
        // Tested capacities are one decoder plus three encoders or two
        // decoders plus two encoders. Reserve room for each decoder as well.
        let cost = 1 + 2 * tiers.len();
        self.0
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                (used + cost <= 7).then_some(used + cost)
            })
            .map_err(|_| io::Error::other("screen encoder capacity"))?;
        Encoder::spawn(tiers, profile, Lease(self.0.clone(), cost), codec)
    }
}

struct Lease(Arc<AtomicUsize>, usize);
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.fetch_sub(self.1, Ordering::AcqRel);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
}
impl Codec {
    fn encoder(self) -> &'static str {
        match self {
            Self::H264 => "h264_vaapi",
            Self::Hevc => "hevc_vaapi",
        }
    }
    fn stream_type(self) -> u8 {
        match self {
            Self::H264 => 0x1b,
            Self::Hevc => 0x24,
        }
    }
    fn key(self, nal: u8) -> bool {
        match self {
            Self::H264 => nal & 31 == 5,
            Self::Hevc => (16..=23).contains(&((nal >> 1) & 63)),
        }
    }
}

pub struct Encoder {
    pub mask: u8,
    child: Option<Child>,
    input: mpsc::SyncSender<Vec<u8>>,
    pub output: mpsc::Receiver<(usize, Vec<u8>)>,
    pub failed: Arc<AtomicBool>,
    _lease: Lease,
    codec: Codec,
    avcc: Option<usize>,
}
impl Encoder {
    fn spawn(tiers: Vec<usize>, profile: [u8; 2], lease: Lease, codec: Codec) -> io::Result<Self> {
        let mask = tiers.iter().fold(0, |m, i| m | (1 << i));
        let mut cmd = Command::new("ffmpeg");
        cmd.args([
            "-nostdin",
            "-max_alloc",
            "67108864",
            "-hide_banner",
            "-loglevel",
            "error",
            "-hwaccel",
            "vaapi",
            "-hwaccel_device",
            "/dev/dri/renderD128",
            "-hwaccel_output_format",
            "vaapi",
            "-extra_hw_frames",
            "12",
            "-probesize",
            "4096",
            "-analyzeduration",
            "1",
            "-fpsprobesize",
            "0",
            "-flags",
            "low_delay",
            "-max_pixels",
            "2359296",
            "-f",
            "mpegts",
            "-copyts",
            "-i",
            "pipe:0",
        ]);
        for (index, &tier) in tiers.iter().enumerate() {
            let rate = voice_server::screen::CAPS[tier];
            let option = |name: &str| format!("{name}:v:{index}");
            cmd.args(["-map", "0:v:0"])
                .arg(option("-c"))
                .arg(codec.encoder())
                .arg(option("-low_power"))
                .arg("1")
                .arg(option("-rc_mode"))
                .arg("CBR")
                .arg(option("-b"))
                .arg(format!("{rate}M"))
                .arg(option("-maxrate"))
                .arg(format!("{rate}M"))
                .arg(option("-bufsize"))
                .arg(format!("{}k", u16::from(rate) * 250))
                .arg(option("-g"))
                .arg(profile[1].to_string())
                .arg(option("-bf"))
                .arg("0")
                .arg(option("-async_depth"))
                .arg("1")
                .arg(option("-fps_mode"))
                .arg("passthrough");
        }
        let mut child = cmd
            .args([
                "-an",
                "-mpegts_copyts",
                "1",
                "-mpegts_start_pid",
                "256",
                "-muxdelay",
                "0",
                "-muxpreload",
                "0",
                "-flush_packets",
                "1",
                "-f",
                "mpegts",
                "pipe:1",
            ])
            .env("LIBVA_DRIVER_NAME", "iHD")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let failed = Arc::new(AtomicBool::new(false));
        let (input, feed) = mpsc::sync_channel::<Vec<u8>>(8);
        let (done, output) = mpsc::sync_channel(24);
        let error = failed.clone();
        thread::spawn(move || {
            let mut ts = Input::new(codec);
            for unit in feed {
                if ts.write(&mut stdin, &unit).is_err() {
                    error.store(true, Ordering::Release);
                    break;
                }
            }
        });
        let error = failed.clone();
        thread::spawn(move || {
            let _ = read_output(stdout, codec, profile, &tiers, |tier, frame| {
                done.try_send((tier, frame)).map_err(io::Error::other)
            });
            error.store(true, Ordering::Release);
        });
        Ok(Self {
            mask,
            child: Some(child),
            input,
            output,
            failed,
            _lease: lease,
            codec,
            avcc: None,
        })
    }

    pub fn push(&mut self, frame: &[u8]) -> bool {
        if frame.len() <= 9 || !matches!(frame[0], b'I' | b'J' | b'V') {
            return true;
        }
        match video_input(frame, &mut self.avcc, self.codec) {
            Some(packet) if !packet.is_empty() => self.input.try_send(packet).is_ok(),
            _ => false,
        }
    }
}
impl Drop for Encoder {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            // Reap off the UDP and signaling threads.
            thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn annex(data: &[u8]) -> bool {
    data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])
}

fn nal(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(data);
}
fn avc_config(mut data: &[u8], out: &mut Vec<u8>) -> Option<usize> {
    if data.len() < 7 || data[0] != 1 {
        return None;
    }
    let len = usize::from((data[4] & 3) + 1);
    let mut count = data[5] & 31;
    data = &data[6..];
    for i in 0..2 {
        for _ in 0..count {
            let (short, rest) = data.split_first_chunk::<2>()?;
            let (nalu, rest) = rest.split_at_checked(u16::from_be_bytes(*short) as usize)?;
            if nalu.is_empty() {
                return None;
            }
            nal(out, nalu);
            data = rest;
        }
        if i == 0 {
            let (n, rest) = data.split_first()?;
            count = *n;
            data = rest;
        }
    }
    Some(len)
}
fn video_input(frame: &[u8], length: &mut Option<usize>, codec: Codec) -> Option<Vec<u8>> {
    let mut out = frame.get(1..9)?.to_vec();
    let mut body = frame.get(if frame[0] == b'J' { 11 } else { 9 }..)?;
    if matches!(frame[0], b'I' | b'J') {
        let (head, rest) = body.split_first_chunk::<4>()?;
        let len = u32::from_le_bytes(*head) as usize;
        if len > 65536 {
            return None;
        }
        let (config, rest) = rest.split_at_checked(len)?;
        body = rest;
        if annex(config) {
            *length = None;
            out.extend_from_slice(config);
        } else if !config.is_empty() {
            if codec == Codec::Hevc {
                return None;
            }
            *length = Some(avc_config(config, &mut out)?);
        }
    }
    if body.is_empty() {
        return None;
    }
    if codec == Codec::Hevc && !annex(body) {
        return None;
    }
    if annex(body) && length.is_none() {
        out.extend_from_slice(body);
    } else {
        let n = length.unwrap_or(4);
        let prefix = out.len();
        if length_prefixed(body, n, &mut out).is_none() {
            if !annex(body) {
                return None;
            }
            out.truncate(prefix);
            out.extend_from_slice(body);
        }
    }
    (out.len() <= MAX_FRAME).then_some(out)
}

fn length_prefixed(mut body: &[u8], n: usize, out: &mut Vec<u8>) -> Option<()> {
    while !body.is_empty() {
        let (bytes, rest) = body.split_at_checked(n)?;
        let size = bytes.iter().fold(0usize, |v, b| (v << 8) | usize::from(*b));
        let (nalu, rest) = rest.split_at_checked(size)?;
        if nalu.is_empty() || out.len() + nalu.len() + 4 > MAX_FRAME {
            return None;
        }
        nal(out, nalu);
        body = rest;
    }
    Some(())
}

struct Input {
    pat: u8,
    pmt: u8,
    video: u8,
    codec: Codec,
}
impl Input {
    fn new(codec: Codec) -> Self {
        Self {
            pat: 0,
            pmt: 0,
            video: 0,
            codec,
        }
    }

    fn write(&mut self, to: &mut impl Write, unit: &[u8]) -> io::Result<()> {
        let (time, data) = unit.split_first_chunk::<8>().ok_or_else(invalid)?;
        let time = i64::from_le_bytes(*time);
        if !(0..=864_000_000_000).contains(&time) {
            return Err(invalid());
        }
        let ticks = (time as u64 * 9 / 1000) & CLOCK_MASK;
        // Frequent PAT/PMT also let FFmpeg probe immediately after a worker restarts.
        let mut out = Vec::with_capacity((data.len() / 176 + 4) * 188);
        let pat = [0, 0xb0, 13, 0, 1, 0xc1, 0, 0, 0, 1, 0xf0, 0];
        let pmt = [
            2,
            0xb0,
            18,
            0,
            1,
            0xc1,
            0,
            0,
            0xe1,
            0,
            0xf0,
            0,
            self.codec.stream_type(),
            0xe1,
            0,
            0xf0,
            0,
        ];
        table(&mut out, 0, &mut self.pat, &pat);
        table(&mut out, 0x1000, &mut self.pmt, &pmt);
        let mut pes = Vec::with_capacity(14 + data.len());
        let size = u16::try_from(data.len() + 8).unwrap_or(0);
        pes.extend([0, 0, 1, 0xe0]);
        pes.extend(size.to_be_bytes());
        pes.extend([0x84, 0x80, 5]);
        pes.extend(pts(ticks));
        pes.extend(data);
        packetize(&mut out, VIDEO_PID, &mut self.video, &pes, Some(ticks));
        to.write_all(&out)
    }
}

fn pts(value: u64) -> [u8; 5] {
    [
        0x21 | ((value >> 29) as u8 & 14),
        (value >> 22) as u8,
        ((value >> 14) as u8 & 254) | 1,
        (value >> 7) as u8,
        ((value << 1) as u8) | 1,
    ]
}
fn parse_pts(v: &[u8]) -> u64 {
    (u64::from(v[0] & 14) << 29)
        | (u64::from(v[1]) << 22)
        | (u64::from(v[2] & 254) << 14)
        | (u64::from(v[3]) << 7)
        | u64::from(v[4] >> 1)
}
fn table(out: &mut Vec<u8>, pid: u16, continuity: &mut u8, data: &[u8]) {
    let mut crc = u32::MAX;
    for &byte in data {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            crc = (crc << 1)
                ^ if crc & 0x8000_0000 != 0 {
                    0x04c1_1db7
                } else {
                    0
                };
        }
    }
    let mut payload = vec![0]; // pointer field
    payload.extend(data);
    payload.extend(crc.to_be_bytes());
    packetize(out, pid, continuity, &payload, None);
}
fn packetize(out: &mut Vec<u8>, pid: u16, cc: &mut u8, mut data: &[u8], mut pcr: Option<u64>) {
    let mut first = true;
    while !data.is_empty() {
        let mut b = [0xff; 188];
        let max = if pcr.is_some() { 176 } else { 184 };
        let count = max.min(data.len());
        let stuffing = 184 - count;
        b[0] = 0x47;
        b[1] = (pid >> 8) as u8 | if first { 0x40 } else { 0 };
        b[2] = pid as u8;
        b[3] = if stuffing == 0 { 0x10 } else { 0x30 } | (*cc & 15);
        *cc = cc.wrapping_add(1);
        if stuffing != 0 {
            b[4] = (stuffing - 1) as u8;
            if stuffing >= 2 {
                b[5] = if pcr.is_some() { 0x10 } else { 0 };
                if let Some(base) = pcr.take() {
                    b[6..10].copy_from_slice(&((base >> 1) as u32).to_be_bytes());
                    b[10] = ((base as u8 & 1) << 7) | 0x7e;
                    b[11] = 0;
                }
            }
        }
        b[4 + stuffing..].copy_from_slice(&data[..count]);
        out.extend(b);
        data = &data[count..];
        first = false;
    }
}

#[derive(Default)]
struct Pes {
    clock: u64,
    left: Option<usize>,
    data: Vec<u8>,
}
pub(super) fn read_output(
    mut from: impl Read,
    codec: Codec,
    profile: [u8; 2],
    tiers: &[usize],
    mut send: impl FnMut(usize, Vec<u8>) -> io::Result<()>,
) -> io::Result<()> {
    let mut b = [0; 188];
    let mut pes: Vec<Pes> = tiers.iter().map(|_| Pes::default()).collect();
    let mut emit = |i: usize, p: &mut Pes| {
        if !p.data.is_empty() {
            let key = p
                .data
                .windows(4)
                .any(|w| w[..3] == [0, 0, 1] && codec.key(w[3]));
            let time = (p.clock * 1000 / 9) as i64;
            let mut frame = Vec::with_capacity(p.data.len() + 15);
            let alternate = key && profile != [108, 60];
            frame.push(if alternate {
                b'J'
            } else if key {
                b'I'
            } else {
                b'V'
            });
            frame.extend(time.to_le_bytes());
            if alternate {
                frame.extend(profile);
            }
            // FFmpeg's MPEG-TS output includes parameter sets in each key access unit.
            if key {
                frame.extend(0u32.to_le_bytes());
            }
            frame.extend(&p.data);
            p.data.clear();
            if frame.len() > MAX_FRAME {
                return Err(invalid());
            }
            send(tiers[i], frame)?;
        }
        Ok(())
    };
    loop {
        if let Err(e) = from.read_exact(&mut b) {
            if e.kind() != io::ErrorKind::UnexpectedEof {
                return Err(e);
            }
            for (i, p) in pes.iter_mut().enumerate() {
                if p.left.unwrap_or(0) == 0 {
                    emit(i, p)?;
                }
            }
            return Ok(());
        }
        if b[0] != 0x47 {
            return Err(invalid());
        }
        let pid = (u16::from(b[1] & 31) << 8) | u16::from(b[2]);
        let Some(i) = pid
            .checked_sub(VIDEO_PID)
            .map(usize::from)
            .filter(|i| *i < pes.len())
        else {
            continue;
        };
        if b[3] & 0x10 == 0 {
            continue;
        }
        let offset = if b[3] & 0x20 != 0 {
            5 + usize::from(b[4])
        } else {
            4
        };
        let Some(mut data) = b.get(offset..) else {
            return Err(invalid());
        };
        let p = &mut pes[i];
        if b[1] & 0x40 != 0 {
            if p.left.unwrap_or(0) == 0 {
                emit(i, p)?;
            }
            p.data.clear();
            if data.len() < 14 || data[..3] != [0, 0, 1] || data[7] & 0x80 == 0 || data[8] < 5 {
                return Err(invalid());
            }
            p.clock = parse_pts(&data[9..14]);
            let size = usize::from(u16::from_be_bytes([data[4], data[5]]));
            let optional = usize::from(data[8]);
            p.left = (size != 0)
                .then(|| size.checked_sub(3 + optional))
                .flatten();
            data = data.get(9 + optional..).ok_or_else(invalid)?;
        }
        if let Some(left) = &mut p.left {
            let count = (*left).min(data.len());
            p.data.extend(&data[..count]);
            *left -= count;
            if *left == 0 {
                emit(i, p)?;
            }
        } else {
            p.data.extend(data);
            if p.data.len() > MAX_FRAME {
                return Err(invalid());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timestamps_and_video_roundtrip() {
        let time = 8_400_000i64;
        let mut data = time.to_le_bytes().to_vec();
        data.extend([0, 0, 0, 1, 0x65]);
        data.extend(vec![42; 72_000]);
        let mut ts = Vec::new();
        Input::new(Codec::H264).write(&mut ts, &data).unwrap();
        read_output(ts.as_slice(), Codec::H264, [72, 30], &[4], |tier, frame| {
            assert_eq!(tier, 4);
            assert_eq!(frame[0], b'J');
            assert_eq!(frame[1..9], time.to_le_bytes());
            assert_eq!(frame[9..15], [72, 30, 0, 0, 0, 0]);
            assert_eq!(frame[15..], data[8..]);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn length_prefixed_windows_input() {
        let avcc = [1, 100, 0, 32, 255, 225, 0, 2, 0x67, 1, 1, 0, 2, 0x68, 2];
        let mut frame = vec![b'I'; 1];
        frame.extend(0i64.to_le_bytes());
        frame.extend((avcc.len() as u32).to_le_bytes());
        frame.extend(avcc);
        frame.extend([0, 0, 0, 2, 0x65, 3]);
        assert_eq!(
            video_input(&frame, &mut None, Codec::H264).unwrap()[8..],
            [0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 3]
        );
    }
}
