use std::{
    net::SocketAddr,
    time::{Duration, Instant},
};
use voice_server::*;
fn addr(id: u32) -> SocketAddr {
    ([127, 0, 0, 1], 10000 + id as u16).into()
}
fn key(id: u32) -> Key {
    [id as u8; 32]
}
fn peer(r: &mut Room, id: u32, now: Instant, modern: bool) -> Session {
    let p = Packet {
        id,
        session: random(),
        seq: 0,
        body: vec![HELLO],
    };
    let reply = r.receive(addr(id), &p.seal(&key(id), false), now);
    let session = Packet::open(&reply[0].1, &key(id), true).unwrap().session;
    let p = Packet {
        id,
        session,
        seq: 1,
        body: vec![JOIN, 0],
    };
    let rows = r.receive(addr(id), &p.seal(&key(id), false), now);
    assert_eq!(
        Packet::open(&rows.last().unwrap().1, &key(id), true)
            .unwrap()
            .body[0],
        ROSTER
    );
    if modern {
        let p = Packet {
            id,
            session,
            seq: 2,
            body: vec![CAP_OPUS],
        };
        r.receive(addr(id), &p.seal(&key(id), false), now);
    }
    session
}
fn packet(id: u32, session: Session, seq: u64) -> Vec<u8> {
    let mut body = vec![OPUS_PAIR];
    body.extend([id as u8; PAIR_SIZE]);
    Packet {
        id,
        session,
        seq,
        body,
    }
    .seal_audio(&key(id), false)
}
#[test]
fn fan_out_and_mtu() {
    for n in [2, 10, 32] {
        let mut room = Room::new((1..=n).map(|id| (id, key(id))).collect()).unwrap();
        let now = Instant::now();
        let sessions: Vec<_> = (1..=n).map(|id| peer(&mut room, id, now, true)).collect();
        let mut out = vec![];
        for id in 1..=n {
            let wire = packet(id, sessions[id as usize - 1], 3);
            assert_eq!(wire.len(), 113);
            out.extend(room.receive(addr(id), &wire, now));
            assert!(room.receive(addr(id), &wire, now).is_empty());
        }
        let mut received = vec![vec![]; n as usize];
        for (a, wire) in out {
            assert!(wire.len() <= 1200);
            let id = (a.port() - 10000) as u32;
            let p = Packet::open_audio(&wire, &key(id), true, sessions[id as usize - 1]).unwrap();
            for row in p.body[1..].as_chunks::<ENTRY_SIZE>().0 {
                let src = u32::from_le_bytes(row[..4].try_into().unwrap());
                assert_eq!(row[4..], [src as u8; PAIR_SIZE]);
                received[id as usize - 1].push(src);
            }
        }
        for (i, ids) in received.iter().enumerate() {
            assert_eq!(
                ids,
                &(1..=n).filter(|&s| s != i as u32 + 1).collect::<Vec<_>>()
            );
        }
    }
}
#[test]
fn deadline_and_legacy_transition() {
    let mut r = Room::new((1..=4).map(|id| (id, key(id))).collect()).unwrap();
    let t = Instant::now();
    let a = peer(&mut r, 1, t, true);
    peer(&mut r, 2, t, true);
    peer(&mut r, 3, t, true);
    assert!(r.receive(addr(1), &packet(1, a, 3), t).is_empty());
    assert_eq!(r.expire(t + Duration::from_millis(8)).len(), 2);
    let t = t + Duration::from_millis(20);
    r.receive(addr(1), &packet(1, a, 4), t);
    let legacy = peer(&mut r, 4, t, false);
    assert!(r.batch_wait(t).is_none());
    assert!(r.receive(addr(1), &packet(1, a, 5), t).is_empty());
    let control = |seq, body| {
        Packet {
            id: 4,
            session: legacy,
            seq,
            body,
        }
        .seal(&key(4), false)
    };
    let mut body = vec![AUDIO];
    body.extend([0; PCM + 4]);
    let out = r.receive(addr(4), &control(2, body), t);
    assert_eq!(out.len(), 3);
    assert_eq!(
        Packet::open(&out[0].1, &key(1), true).unwrap().body[0],
        VOICE
    );
    let out = r.receive(addr(4), &control(3, vec![LEAVE]), t);
    assert_eq!(
        Packet::open(&out[0].1, &key(1), true).unwrap().body[0],
        OPUS_ROSTER
    );
}
#[test]
fn compact_auth() {
    let sid = random();
    let wire = packet(2, sid, 0x1234abcd);
    assert_eq!(
        Packet::open_audio(&wire, &key(2), false, sid).unwrap().seq,
        0x1234abcd
    );
    assert!(Packet::open_audio(&wire, &key(2), false, random()).is_none());
    for i in 0..wire.len() {
        let mut changed = wire.clone();
        changed[i] ^= 1;
        assert!(Packet::open_audio(&changed, &key(2), false, sid).is_none());
    }
}
