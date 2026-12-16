//! Two real UDP clients against the server's relay using a synthetic mic.
use std::{
    net::UdpSocket,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use voice_client::{Denoiser, Link};
use voice_server::{random, Room, MAX_PACKET};
#[test]
fn channel() {
    let keys = [random(), random()];
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = sock.local_addr().unwrap();
    sock.set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let stop = done.clone();
    let relay = thread::spawn(move || {
        let mut r = Room::new([(1, keys[0]), (2, keys[1])].into()).unwrap();
        let mut buf = [0; MAX_PACKET + 1];
        while !stop.load(Ordering::Relaxed) {
            if let Ok((n, src)) = sock.recv_from(&mut buf) {
                for (dst, wire) in r.receive(src, &buf[..n], Instant::now()) {
                    sock.send_to(&wire, dst).unwrap();
                }
            }
        }
    });
    let mut a = Link::connect(addr, 1, keys[0], false).unwrap();
    assert!(a.take_rtt().is_some());
    let mut b = Link::connect(addr, 2, keys[1], false).unwrap();
    let wait = |f: &mut dyn FnMut() -> bool| {
        let t = Instant::now();
        while !f() {
            assert!(t.elapsed() < Duration::from_secs(2));
            thread::sleep(Duration::from_millis(1));
        }
    };
    wait(&mut || {
        a.poll(false).unwrap();
        b.poll(false).unwrap();
        a.members.len() == 2 && a.uses_opus() && b.uses_opus()
    });
    assert!(a.take_rtt().is_none());
    thread::sleep(Duration::from_millis(2010));
    wait(&mut || {
        a.poll(false).unwrap();
        a.take_rtt().is_some()
    });
    let mut d = Denoiser::default();
    let mut energy = 0.;
    for k in 0..24 {
        let x = std::array::from_fn(|i| {
            let t = (i + k * 480) as f32 / 48000.;
            let phase = std::f32::consts::TAU * (150. * t + 60. * t * t);
            (1..=18)
                .map(|h| (phase * h as f32).sin() * 0.2 / h as f32)
                .sum()
        });
        let output = d.push(&x);
        assert_eq!(output.is_some(), k >= 3);
        if let Some(y) = output {
            a.transmit(&y).unwrap();
            thread::sleep(Duration::from_millis(10));
            b.poll(false).unwrap();
            let heard = b.mix();
            energy += heard.iter().map(|v| v * v).sum::<f32>();
        }
    }
    assert!(energy > 0.);
    wait(&mut || {
        a.poll(true).unwrap();
        b.poll(false).unwrap();
        b.members[&1] && a.members[&1]
    });
    d.reset();
    assert!(d.finish().is_empty());
    a.transmit(&[0.5; 480]).unwrap();
    let tone = std::array::from_fn(|i| (i as f32 * 0.12).sin() * 0.25);
    b.transmit(&tone).unwrap();
    b.transmit(&tone).unwrap();
    wait(&mut || {
        a.poll(true).unwrap();
        a.mix().iter().any(|x| x.abs() > 0.05)
    });
    b.poll(false).unwrap();
    assert_eq!(b.mix(), [0.; 480]);
    wait(&mut || {
        a.poll(false).unwrap();
        b.poll(false).unwrap();
        !a.members[&1] && !b.members[&1]
    });
    a.transmit(&tone).unwrap();
    a.transmit(&tone).unwrap();
    wait(&mut || {
        b.poll(false).unwrap();
        b.mix().iter().any(|x| x.abs() > 0.05)
    });
    drop(a);
    wait(&mut || {
        b.poll(false).unwrap();
        b.members.len() == 1
    });
    let _rejoined = Link::connect(addr, 1, keys[0], true).unwrap();
    wait(&mut || {
        b.poll(false).unwrap();
        b.members.get(&1) == Some(&true)
    });
    done.store(true, Ordering::Relaxed);
    relay.join().unwrap();
}
