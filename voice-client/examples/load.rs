//! Local encrypted relay load test, using test accounts only.
use std::{
    io,
    net::UdpSocket,
    sync::{
        atomic::{AtomicUsize, Ordering::Relaxed},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use tungstenite::Message;
use voice_client::{key, wire::Endpoint, Link, Transport};
#[derive(Default)]
struct Counts {
    tx: AtomicUsize,
    rx: AtomicUsize,
    bytes: AtomicUsize,
    rows: AtomicUsize,
}
struct Meter(UdpSocket, Arc<Counts>);
impl Transport for Meter {
    fn send(&self, p: &[u8]) -> io::Result<()> {
        if p.len() == 113 {
            self.1.tx.fetch_add(1, Relaxed);
        }
        self.0.send(p).map(|_| ())
    }
    fn recv(&self, p: &mut [u8]) -> io::Result<usize> {
        let n = self.0.recv(p)?;
        if n >= 117 && (n - 29).is_multiple_of(88) {
            self.1.rx.fetch_add(1, Relaxed);
            self.1.bytes.fetch_add(n + 28, Relaxed);
            self.1.rows.fetch_add((n - 29) / 88, Relaxed);
        }
        Ok(n)
    }
    fn connected(&self) -> io::Result<()> {
        self.0.set_nonblocking(true)
    }
}
fn main() {
    let addr = "127.0.0.1:47000";
    let n: usize = std::env::args().nth(1).unwrap().parse().unwrap();
    assert!(n == 20 || n == 32);
    let (ep, _) = Endpoint::parse(&io::stdin().lines().next().unwrap().unwrap()).unwrap();
    let mut tokens = vec![];
    for i in 1..=n {
        let body = serde_json::json!({"name":format!("load{i}"),"password":"example123"});
        tokens.push(
            ep.request("login", "", 0, &body.to_string()).unwrap()["token"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }
    let stats = Arc::new(Counts::default());
    let mut links: Vec<_> = (0..n)
        .map(|i| {
            let auth = ep.request("voice", &tokens[i], 0, "").unwrap();
            let s = UdpSocket::bind("0.0.0.0:0").unwrap();
            s.connect(addr).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            Link::handshake(
                Box::new(Meter(s, stats.clone())),
                i as u32 + 1,
                key(auth["key"].as_str().unwrap()).unwrap(),
                false,
            )
            .unwrap()
        })
        .collect();
    let start = Instant::now();
    loop {
        for l in &mut links {
            l.poll(false).unwrap();
        }
        if links.iter().all(|l| l.uses_opus() && l.members.len() == n) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(3));
        thread::sleep(Duration::from_millis(1));
    }
    let mut media = vec![];
    if n == 20 {
        for (i, token) in tokens.iter().enumerate().take(11) {
            let mut ws = ep.websocket("screen", token, 0).unwrap();
            let role = if i == 0 {
                b"PUBH\x1e".to_vec()
            } else {
                b"SUB4\x01\0\0\0".to_vec()
            };
            ws.send(Message::binary(role)).unwrap();
            let ticket = ws.read().unwrap().into_data();
            let mut cipher = voice_server::screen::Link::client(&ticket[..54]).unwrap();
            let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
            socket.connect("127.0.0.1:47004").unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            socket.send(&cipher.seal(b"H")).unwrap();
            socket.recv(&mut [0; 1200]).unwrap();
            socket.set_nonblocking(true).unwrap();
            media.push((socket, cipher, ws));
        }
    }
    let mut video = 0;
    let mut data = [0u8; 1101];
    data[0] = b'D';
    let mut packet = [0; 1200];
    let mut sent = 0;
    let t = Instant::now();
    let tone = std::array::from_fn(|i| (i as f32 * 0.12).sin() * 0.05);
    for ms in 0..10300 {
        if n == 20 {
            if ms % 1000 == 0 {
                for (i, (socket, cipher, ws)) in media.iter_mut().enumerate() {
                    socket.send(&cipher.seal(b"H")).unwrap();
                    ws.send(Message::binary(vec![if i == 0 { b's' } else { b'W' }]))
                        .unwrap();
                    ws.read().unwrap();
                }
            }
            if ms < 10000 && (ms == 0 || ms * 30 / 1000 != (ms - 1) * 30 / 1000) {
                let (socket, cipher, _) = &mut media[0];
                for _ in 0..12 {
                    socket.send(&cipher.seal(&data)).unwrap();
                    sent += 1;
                }
            }
            for (socket, cipher, _) in media.iter_mut().skip(1) {
                while let Ok(size) = socket.recv(&mut packet) {
                    if cipher
                        .open(&packet[..size])
                        .is_some_and(|b| b.first() == Some(&b'D'))
                    {
                        video += 1;
                    }
                }
            }
        }
        for (i, l) in links.iter_mut().enumerate() {
            if ms >= 2 * i && ms < 10000 + 2 * i && (ms - 2 * i) % 10 == 0 {
                l.transmit(&tone).unwrap();
            }
            l.poll(false).unwrap();
            if ms % 10 == 0 {
                assert!(l.mix().iter().all(|v| v.is_finite()));
            }
        }
        thread::sleep(
            (t + Duration::from_millis(ms as u64 + 1)).saturating_duration_since(Instant::now()),
        );
    }
    println!("screen {video}/{}", sent * 10);
    println!(
        "10s tx {} rx {} pairs {} IPv4 downlink bytes {}",
        stats.tx.load(Relaxed),
        stats.rx.load(Relaxed),
        stats.rows.load(Relaxed),
        stats.bytes.load(Relaxed)
    );
    assert_eq!(stats.tx.load(Relaxed), n * 500);
    println!(
        "voice pairs expected {} actual {}",
        n * (n - 1) * 500,
        stats.rows.load(Relaxed)
    );
    assert!(stats.rows.load(Relaxed) >= n * (n - 1) * 495);
    assert!(video * 100 >= sent * 10 * 99);
}
