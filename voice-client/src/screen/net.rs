use super::*;
use std::time::Instant;
use std::{
    collections::BTreeMap,
    io,
    net::{ToSocketAddrs, UdpSocket},
};
use voice_server::screen::{Join, Link, PORT};
pub struct Media {
    socket: UdpSocket,
    link: Mutex<Link>,
    serial: [std::sync::atomic::AtomicU32; 5],
}
impl Media {
    pub fn send(&self, tier: usize, data: &[u8]) -> Result<()> {
        let id = self.serial[tier].fetch_add(1, Ordering::Relaxed);
        let mut burst = 0;
        // Account for time spent sealing packets so 20 Mbps plus FEC
        // stays within the sender's pacing budget under load.
        let mut deadline = Instant::now();
        crate::stream_buffer::interleave(id, data, |b| {
            if burst == 4 {
                deadline += Duration::from_millis(1);
                let delay = deadline.saturating_duration_since(Instant::now());
                if !delay.is_zero() {
                    thread::sleep(delay);
                } else if deadline.elapsed() > Duration::from_millis(1) {
                    deadline = Instant::now();
                }
                burst = 0
            }
            burst += 1;
            if tier == 0 {
                return self.datagram(b);
            }
            let mut tagged = [0u8; 1200];
            tagged[0] = 0x80 | tier as u8;
            tagged[1..b.len()].copy_from_slice(&b[1..]);
            self.datagram(&tagged[..b.len()])
        })
        .map_err(|_| fail("UDP 发送失败"))
    }
    fn datagram(&self, b: &[u8]) -> io::Result<()> {
        let packet = self.link.lock().unwrap().seal(b);
        self.socket.send(&packet)?;
        Ok(())
    }
    pub fn open(host: &str, link: Link) -> Outcome<Self> {
        let addr = (host, PORT)
            .to_socket_addrs()
            .map_err(|e| e.to_string())?
            .find(|x| x.is_ipv4())
            .ok_or("找不到共享服务器")?;
        let socket = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
        // A large IDR can arrive in a single burst after an upstream queue drains.
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Networking::WinSock::{setsockopt, SOL_SOCKET, SO_RCVBUF};
        let size = 1024 * 1024i32;
        unsafe {
            let _ = setsockopt(
                socket.as_raw_socket() as _,
                SOL_SOCKET,
                SO_RCVBUF,
                std::ptr::from_ref(&size).cast(),
                4,
            );
        }
        socket.connect(addr).map_err(|e| e.to_string())?;
        socket
            .set_read_timeout(Some(Duration::from_millis(250)))
            .map_err(|e| e.to_string())?;
        let media = Self {
            socket,
            link: Mutex::new(link),
            serial: std::array::from_fn(|_| 1.into()),
        };
        let mut buf = [0; 1201];
        for _ in 0..10 {
            media.datagram(b"H").map_err(|e| e.to_string())?;
            if let Ok(n) = media.socket.recv(&mut buf) {
                if media.link.lock().unwrap().open(&buf[..n]).as_deref() == Some(b"H") {
                    return Ok(media);
                }
            }
        }
        Err("共享 UDP 47004 不通，请检查网络".into())
    }
}
fn receive(media: Arc<Media>, tx: mpsc::SyncSender<Vec<u8>>, state: Arc<State>) {
    let mut buf = [0; 1201];
    let mut join = Join::default();
    let mut pending = BTreeMap::new();
    let mut expected = 0;
    let mut last = Instant::now();
    while !state.stop.load(Ordering::Acquire) && last.elapsed() < Duration::from_secs(5) {
        let n = match media.socket.recv(&mut buf) {
            Ok(n) => n,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Err(_) => break,
        };
        let Some(data) = media.link.lock().unwrap().open(&buf[..n]) else {
            continue;
        };
        if data == b"H" {
            last = Instant::now();
            continue;
        }
        let Some((seq, frame)) = join.push(&data) else {
            continue;
        };
        if seq < expected {
            continue;
        }
        if expected == 0 {
            expected = seq
        }
        pending.insert(seq, (Instant::now(), frame));
        while let Some((&id, (since, _))) = pending.first_key_value() {
            if id != expected && since.elapsed() < Duration::from_millis(65) && pending.len() < 16 {
                break;
            }
            let (_, (_, frame)) = pending.pop_first().unwrap();
            state
                .missed
                .fetch_add(id.saturating_sub(expected), Ordering::Relaxed);
            state.received.fetch_add(1, Ordering::Relaxed);
            state
                .lost
                .fetch_add(id.saturating_sub(expected), Ordering::Relaxed);
            expected = id + 1;
            if tx.try_send(frame).is_err() {
                state.stop.store(true, Ordering::Release);
                return;
            }
        }
    }
    state.stop.store(true, Ordering::Release);
}
pub fn workers(
    ws: ScreenSocket,
    media: Arc<Media>,
    state: Arc<State>,
    publish: bool,
) -> Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::sync_channel(64);
    let (m, t, s) = (media.clone(), tx.clone(), state.clone());
    thread::spawn(move || receive(m, t, s));
    thread::spawn(move || {
        while !state.stop.load(Ordering::Acquire) {
            let mut b = vec![if publish { b't' } else { b'W' }];
            if publish {
                b.push(b'L');
                b.push(state.failed.load(Ordering::Acquire));
            }
            if !publish {
                let n = state.received.swap(0, Ordering::Relaxed);
                let lost = state.lost.swap(0, Ordering::Relaxed);
                b.push(crate::rate::quality(n, lost));
            }
            if media.datagram(b"H").is_err() || ws.send(&b).is_err() {
                break;
            }
            let Ok(reply) = ws.receive() else { break };
            if !publish && reply == b"END" {
                state.session.stop.store(true, Ordering::Release);
                break;
            }
            if !publish && reply == b"FULL" {
                state.failed.store(1, Ordering::Release);
                break;
            }
            if !(if publish {
                matches!(reply.len(), 8 | 9)
            } else {
                reply.len() == 2
            }) || reply[0] != b'K'
            {
                break;
            }
            if publish && tx.try_send(reply).is_err() {
                break;
            }
            for _ in 0..10 {
                if state.stop.load(Ordering::Acquire) {
                    break;
                }
                thread::sleep(Duration::from_millis(50))
            }
        }
        state.stop.store(true, Ordering::Release);
        if publish && state.session.stop.load(Ordering::Acquire) {
            let _ = ws.send(b"END");
        }
        ws.shutdown();
    });
    rx
}

// Keep paced packet bursts off the GPU capture thread. Backpressure limits latency and memory.
pub struct Sender {
    lanes: [Option<mpsc::SyncSender<Vec<u8>>>; 5],
    media: Arc<Media>,
    state: Arc<State>,
}
impl Sender {
    pub fn start(media: Arc<Media>, state: Arc<State>) -> Self {
        Self {
            lanes: Default::default(),
            media,
            state,
        }
    }
    pub fn retain(&mut self, mask: u8) {
        for (i, lane) in self.lanes.iter_mut().enumerate() {
            if mask & (1 << i) == 0 {
                *lane = None;
            }
        }
    }
    pub fn send(&mut self, tier: usize, b: Vec<u8>) -> Result<()> {
        let lane = self.lanes[tier].get_or_insert_with(|| {
            let media = self.media.clone();
            let state = self.state.clone();
            let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(6);
            thread::spawn(move || {
                while let Ok(data) = rx.recv() {
                    if state.stop.load(Ordering::Acquire)
                        || state.session.paused.load(Ordering::Acquire)
                        || state.session.stop.load(Ordering::Acquire)
                    {
                        break;
                    }
                    if media.send(tier, &data).is_err() {
                        state.stop.store(true, Ordering::Release);
                        break;
                    }
                }
            });
            tx
        });
        lane.send(b).map_err(|_| fail("共享 UDP 连接中断"))
    }
}
