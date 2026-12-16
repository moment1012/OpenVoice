use std::{
    fs,
    io::{BufRead, BufReader},
    net::UdpSocket,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use voice_server::*;
struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct Client {
    socket: UdpSocket,
    id: u32,
    key: Key,
    sid: Session,
    seq: u64,
}
impl Client {
    fn join(addr: &str, id: u32, key: Key) -> Self {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.connect(addr).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut c = Self {
            socket,
            id,
            key,
            sid: random(),
            seq: 0,
        };
        c.send(vec![HELLO]);
        let hello = c.read();
        assert_eq!(hello.body[0], CHALLENGE);
        assert_eq!(hello.body[1..], c.sid);
        c.sid = hello.session;
        c.send(vec![JOIN, 0]);
        c
    }
    fn send(&mut self, body: Vec<u8>) -> Vec<u8> {
        let wire = Packet {
            id: self.id,
            session: self.sid,
            seq: self.seq,
            body,
        }
        .seal(&self.key, false);
        self.socket.send(&wire).unwrap();
        self.seq += 1;
        wire
    }
    fn read(&self) -> Packet {
        let mut buf = [0; MAX_PACKET];
        let n = self.socket.recv(&mut buf).unwrap();
        let p = Packet::open(&buf[..n], &self.key, true).unwrap();
        assert_eq!(p.id, self.id);
        if p.seq != 0 {
            assert_eq!(p.session, self.sid)
        }
        p
    }
    fn roster(&self, expected: &[(u32, u8)]) {
        let mut body = vec![ROSTER];
        for &(id, mute) in expected {
            body.extend(id.to_le_bytes());
            body.push(mute);
        }
        assert_eq!(self.read().body, body);
    }
}
#[test]
fn three_way_relay() {
    let bin = env!("CARGO_BIN_EXE_voice-server");
    let path = std::env::temp_dir().join(format!(
        "voice-test-{:x}.keys",
        u128::from_le_bytes(random())
    ));
    let init = || {
        Command::new(bin)
            .arg("init")
            .arg(&path)
            .arg("3")
            .output()
            .unwrap()
    };
    assert!(init().status.success());
    assert!(!init().status.success());
    let keys: Vec<Key> = fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(|line| {
            let hex = line.split_whitespace().nth(1).unwrap();
            std::array::from_fn(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
        })
        .collect();
    let mut server = Server(
        Command::new(bin)
            .arg("serve")
            .arg(&path)
            .arg("127.0.0.1:0")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let line = BufReader::new(server.0.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap();
    fs::remove_file(path).unwrap();
    let addr = line.strip_prefix("listening ").unwrap();
    let mut a = Client::join(addr, 1, keys[0]);
    a.roster(&[(1, 0)]);
    let mut b = Client::join(addr, 2, keys[1]);
    for c in [&a, &b] {
        c.roster(&[(1, 0), (2, 0)]);
    }
    let mut d = Client::join(addr, 3, keys[2]);
    let roster = |mute| [(1, mute), (2, 0), (3, 0)];
    for c in [&a, &b, &d] {
        c.roster(&roster(0));
    }
    let mut frame = vec![AUDIO];
    frame.extend(0u32.to_le_bytes());
    frame.extend((0..PCM).map(|i| i as u8));
    let mut samples = vec![];
    let start = Instant::now();
    for i in 0..100u32 {
        std::thread::sleep(
            (start + Duration::from_millis(10 * i as u64))
                .saturating_duration_since(Instant::now()),
        );
        frame[1..5].copy_from_slice(&i.to_le_bytes());
        let t = Instant::now();
        let wire = a.send(frame.clone());
        if i == 0 {
            a.socket.send(&wire).unwrap();
        }
        for c in [&b, &d] {
            let p = c.read();
            assert_eq!(p.body[..5], [VOICE, 1, 0, 0, 0]);
            assert_eq!(p.body[5..], frame[1..]);
        }
        samples.push(t.elapsed());
    }
    samples.sort_unstable();
    println!(
        "100 frames to two recipients, localhost p50 {:?} p99 {:?}",
        samples[49], samples[98]
    );
    a.send(vec![MUTE, 1]);
    for c in [&a, &b, &d] {
        c.roster(&roster(1));
    }
    a.send(frame.clone());
    b.send(frame.clone());
    for c in [&a, &d] {
        assert_eq!(c.read().body[..5], [VOICE, 2, 0, 0, 0]);
    }
    a.send(vec![MUTE, 0]);
    for c in [&a, &b, &d] {
        c.roster(&roster(0));
    }
    a.send(frame);
    for c in [&b, &d] {
        assert_eq!(c.read().body[..5], [VOICE, 1, 0, 0, 0]);
    }
    d.send(vec![LEAVE]);
    for c in [&a, &b] {
        c.roster(&[(1, 0), (2, 0)]);
    }
    b.send(vec![PING]);
    b.roster(&[(1, 0), (2, 0)]);
}
