use std::{
    net::SocketAddr,
    time::{Duration, Instant},
};
use voice_server::*;
const KEY: Key = [42; 32];
fn pkt(s: Session, seq: u64, body: &[u8]) -> Vec<u8> {
    Packet {
        id: 1,
        session: s,
        seq,
        body: body.to_vec(),
    }
    .seal(&KEY, false)
}
fn challenge(r: &mut Room, a: SocketAddr, t: Instant) -> Session {
    let nonce = random();
    let reply = r.receive(a, &pkt(nonce, 0, &[HELLO]), t);
    let p = Packet::open(&reply[0].1, &KEY, true).unwrap();
    assert_eq!(p.body[1..], nonce);
    p.session
}
#[test]
fn authentication_and_reconnect() {
    let mut r = Room::new([(1, KEY)].into()).unwrap();
    let a = "127.0.0.1:1234".parse().unwrap();
    let b = "127.0.0.1:5678".parse().unwrap();
    let t = Instant::now();
    let s = challenge(&mut r, a, t);
    let join = pkt(s, 1, &[JOIN, 0]);
    let mut bad = join.clone();
    bad[32] ^= 1;
    assert!(r.receive(a, &bad, t).is_empty());
    assert!(r.receive(b, &join, t).is_empty());
    let reply = r.receive(a, &join, t);
    assert_eq!(reply.len(), 1);
    assert!(r.receive(a, &reply[0].1, t).is_empty());
    assert!(r.receive(a, &join, t).is_empty());
    let ping = pkt(s, 2, &[PING]);
    assert_eq!(r.receive(a, &ping, t).len(), 1);
    assert!(r.receive(a, &ping, t).is_empty());
    let new = challenge(&mut r, b, t);
    assert_eq!(r.receive(b, &pkt(new, 1, &[JOIN, 1]), t).len(), 1);
    assert!(r.receive(a, &pkt(s, 3, &[PING]), t).is_empty());
    assert!(r
        .receive(b, &pkt(new, 2, &[PING]), t + Duration::from_secs(10))
        .is_empty());
    let s = challenge(&mut r, a, t + Duration::from_secs(11));
    assert!(r
        .receive(a, &pkt(s, 1, &[JOIN, 0]), t + Duration::from_secs(14))
        .is_empty());
}
#[test]
fn invalid_input() {
    assert!(Room::new([(1, KEY), (2, KEY)].into()).is_err());
    for len in 0..=MAX_PACKET + 1 {
        assert!(Packet::open(&vec![0; len], &KEY, false).is_none());
    }
}

#[test]
fn burst_limit_recovery_and_idle_membership() {
    let key2 = [73; 32];
    let mut room = Room::new([(1, KEY), (2, key2)].into()).unwrap();
    let a = "127.0.0.1:1234".parse().unwrap();
    let b = "127.0.0.1:5678".parse().unwrap();
    let t = Instant::now();
    let s = challenge(&mut room, a, t);
    room.receive(a, &pkt(s, 1, &[JOIN, 0]), t);
    let hello = Packet {
        id: 2,
        session: random(),
        seq: 0,
        body: vec![HELLO],
    }
    .seal(&key2, false);
    let reply = room.receive(b, &hello, t);
    let sid = Packet::open(&reply[0].1, &key2, true).unwrap().session;
    let second = |seq, body| {
        Packet {
            id: 2,
            session: sid,
            seq,
            body,
        }
        .seal(&key2, false)
    };
    room.receive(b, &second(1, vec![JOIN, 0]), t);
    let mut frame = vec![0; PCM + 5];
    frame[0] = AUDIO;
    for seq in 2..22 {
        assert_eq!(room.receive(a, &pkt(s, seq, &frame), t).len(), 1);
    }
    assert!(room.receive(a, &pkt(s, 22, &frame), t).is_empty());
    assert_eq!(
        room.receive(a, &pkt(s, 23, &frame), t + Duration::from_millis(11))
            .len(),
        1
    );
    room.receive(b, &second(2, vec![PING]), t + Duration::from_secs(5));
    let updates = room.expire(t + Duration::from_secs(11));
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].0, b);
    assert_eq!(
        Packet::open(&updates[0].1, &key2, true).unwrap().body,
        [ROSTER, 2, 0, 0, 0, 0]
    );
}
