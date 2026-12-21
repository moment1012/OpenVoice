use super::*;
use std::{
    io,
    io::Write,
    process::{Command, Stdio},
};
use voice_server::screen::{split, Join};

struct Receiver {
    socket: UdpSocket,
    link: Link,
    join: Join,
    video: Vec<u8>,
    frames: usize,
    audio: usize,
    last_pts: Option<i64>,
}
impl Receiver {
    fn drain(&mut self) {
        let mut packet = [0; 1200];
        while let Ok(n) = self.socket.recv(&mut packet) {
            let body = self.link.open(&packet[..n]).expect("authenticated output");
            let Some((_, frame)) = self.join.push(&body) else {
                continue;
            };
            if frame[0] == b'C' {
                assert_eq!(&frame[9..], b"voice remains untouched");
                self.audio += 1;
                continue;
            }
            let mut offset = 9;
            if matches!(frame[0], b'I' | b'J') {
                if frame[0] == b'J' {
                    offset += 2;
                }
                let size =
                    u32::from_le_bytes(frame[offset..offset + 4].try_into().unwrap()) as usize;
                offset += 4 + size;
            } else if self.video.is_empty() {
                continue;
            }
            let pts = i64::from_le_bytes(frame[1..9].try_into().unwrap());
            assert!(
                self.last_pts.is_none_or(|previous| previous < pts),
                "video time must advance: {:?} -> {pts}",
                self.last_pts
            );
            self.last_pts = Some(pts);
            self.video.extend(&frame[offset..]);
            self.frames += 1;
        }
    }
}
fn peer(
    id: u32,
    tier: usize,
    socket: &UdpSocket,
    policy: &Arc<crate::resources::Policy>,
) -> (Peer, Link) {
    let link = Link::new(id);
    let opposite = Link::client(&link.ticket()).unwrap();
    (
        Peer {
            _seat: policy.admit(tier == 1).unwrap(),
            session: Default::default(),
            joined: 0,
            active: Arc::new(AtomicBool::new(true)),
            compressed: true,
            link,
            addr: Some(socket.local_addr().unwrap()),
            seen: Instant::now(),
            heartbeat: Instant::now(),
            quality: 0,
            sampled: Instant::now(),
            tier,
        },
        opposite,
    )
}

/// Run only on a machine with FFmpeg, VA-API, and permission to use renderD128.
#[test]
#[ignore = "requires Intel VA-API hardware"]
fn udp_h264_renditions() {
    fixture_test(transcode::Codec::H264);
}

#[test]
#[ignore = "requires Intel VA-API hardware"]
fn udp_hevc_renditions() {
    fixture_test(transcode::Codec::Hevc);
}

fn fixture_test(codec: transcode::Codec) {
    let hevc = codec == transcode::Codec::Hevc;
    let pool = transcode::Pool::from_env().expect("VOICE_SCREEN_VAAPI=1");
    let fixture = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=1920x1080:r=60",
            "-t",
            "2.5",
            "-c:v",
            if hevc { "libx265" } else { "libx264" },
            if hevc { "-x265-params" } else { "-x264-params" },
            if hevc {
                "pools=2:frame-threads=2:log-level=error"
            } else {
                "threads=2"
            },
            "-preset",
            "ultrafast",
            "-threads",
            "2",
            "-pix_fmt",
            "yuv420p",
            "-b:v",
            "16M",
            "-maxrate",
            "16M",
            "-bufsize",
            "4M",
            "-g",
            "30",
            "-bf",
            "0",
            "-an",
            "-mpegts_start_pid",
            "256",
            "-muxdelay",
            "0",
            "-muxpreload",
            "0",
            "-f",
            "mpegts",
            "pipe:1",
        ])
        .output()
        .unwrap();
    assert!(fixture.status.success(), "{:?}", fixture.stderr);
    let mut frames = Vec::new();
    transcode::read_output(
        fixture.stdout.as_slice(),
        codec,
        [108, 60],
        &[0],
        |_, frame| {
            frames.push(frame);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(frames.len(), 150);
    // The account service uses a temporary directory for this fixture.
    let path = std::env::current_dir().unwrap();
    let policy =
        crate::resources::Policy::open(&path.join("nonexistent-test-config"), false).unwrap();
    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    let publisher = UdpSocket::bind("127.0.0.1:0").unwrap();
    let (host, mut sender) = peer(1, 1, &publisher, &policy);
    let source = publisher.local_addr().unwrap();
    let mut room = Room {
        ceiling: MAX_VIDEO_KBPS,
        host: Some(1),
        renditions: Some(Renditions::new(pool, [108, 60], codec)),
        ..Default::default()
    };
    room.peers.insert(1, host);
    let mut receivers = Vec::new();
    for (id, tier) in [(2, 0), (3, 4), (4, 4), (5, 3)] {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_nonblocking(true).unwrap();
        #[cfg(target_os = "linux")]
        screen_queue::tune(&socket).unwrap();
        let (peer, link) = peer(id, tier, &socket, &policy);
        room.peers.insert(id, peer);
        receivers.push(Receiver {
            socket,
            link,
            join: Default::default(),
            video: Vec::new(),
            frames: 0,
            audio: 0,
            last_pts: None,
        });
    }
    room.renditions.as_mut().unwrap().demand([1, 0, 0, 1, 2]);
    let start = Instant::now();
    let mut sequence = 1;
    let mut send = |room: &mut Room, frame: &[u8]| -> io::Result<()> {
        split(sequence, frame, |packet| {
            room.packet(&policy, &server, &sender.seal(packet), source);
            Ok(())
        })?;
        sequence += 1;
        Ok(())
    };
    let mut audio = b"C\0\0\0\0\0\0\0\0".to_vec();
    audio.extend(b"voice remains untouched");
    for (index, frame) in frames.iter().enumerate() {
        let next = start + Duration::from_micros(index as u64 * 1_000_000 / 60);
        thread::sleep(next.saturating_duration_since(Instant::now()));
        if index % 30 == 0 {
            for peer in room.peers.values_mut() {
                peer.seen = Instant::now();
                peer.heartbeat = peer.seen;
            }
        }
        send(&mut room, frame).unwrap();
        if index % 5 == 0 {
            send(&mut room, &audio).unwrap();
        }
        for rx in &mut receivers {
            rx.drain();
        }
    }
    // Flush ready pipe output through a few ordinary audio packets.
    for _ in 0..12 {
        thread::sleep(Duration::from_millis(10));
        send(&mut room, &audio).unwrap();
        for rx in &mut receivers {
            rx.drain();
        }
    }
    assert_eq!(room.renditions.as_ref().unwrap().failed, 0);
    assert_eq!(receivers[0].frames, 150);
    assert_eq!(receivers[0].audio, 42);
    assert_eq!(receivers[1].audio, 42);
    assert_eq!(receivers[2].audio, 42);
    assert_eq!(receivers[3].audio, 42);
    assert_eq!(receivers[1].video, receivers[2].video);
    assert!(
        receivers[1].frames >= 140,
        "received {} frames",
        receivers[1].frames
    );
    assert!(receivers[1].video.len() * 2 < receivers[0].video.len());
    assert!(
        receivers[3].frames >= 140,
        "8 Mbps rendition received {} frames (4 Mbps received {}), last timestamps {:?} / {:?}",
        receivers[3].frames,
        receivers[1].frames,
        receivers[3].last_pts,
        receivers[1].last_pts
    );
    assert!(receivers[3].video.len() > receivers[1].video.len());
    let mut decode = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-xerror",
            "-r",
            "60",
            "-f",
            if hevc { "hevc" } else { "h264" },
            "-i",
            "pipe:0",
            "-f",
            "null",
            "-",
        ])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    decode
        .stdin
        .take()
        .unwrap()
        .write_all(&receivers[1].video)
        .unwrap();
    assert!(decode.wait().unwrap().success());
    eprintln!(
        "original={} frames, two viewers share {} encoded frames",
        receivers[0].frames, receivers[1].frames
    );
    room.renditions.as_mut().unwrap().demand([1, 0, 0, 0, 0]);
    assert!(room.renditions.as_ref().unwrap().encoder.is_none());
}
