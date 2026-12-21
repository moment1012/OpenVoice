use std::{net::UdpSocket, thread, time::Duration};
use tungstenite::Message;
use voice_client::{
    key,
    wire::{Endpoint, Ws},
    Link,
};
use voice_server::screen;
fn exchange(ws: &mut Ws, data: &[u8]) -> Vec<u8> {
    ws.send(Message::binary(data.to_vec())).unwrap();
    ws.read().unwrap().into_data().to_vec()
}
fn main() {
    let input = std::io::stdin().lines().next().unwrap().unwrap();
    let (server, code) = Endpoint::parse(&input).unwrap();
    let mode = std::env::args().nth(1).unwrap_or_default();
    if mode == "quota" {
        let v = server
            .request(
                "login",
                "",
                0,
                r#"{"name":"user1","password":"example123"}"#,
            )
            .unwrap();
        let token = v["token"].as_str().unwrap();
        let list = server.request("channels", token, 0, "").unwrap();
        assert_eq!(list[0]["server_online"], 1);
        assert_eq!(
            server.request("voice", token, 0, "").unwrap_err(),
            "服务器资源不足，暂时无法加入频道"
        );
        println!("PASS restart, offline accounts, exhausted monthly budget");
        return;
    }
    let mut wrong = server.clone();
    wrong.pin = Some("00".repeat(32));
    assert!(wrong.establish(|_, _| true).is_err());
    let mut manual = server.clone();
    manual.pin = None;
    assert!(manual.establish(|_, _| false).is_err());
    manual
        .establish(|_, p| Some(p) == server.pin.as_deref())
        .unwrap();
    use serde_json::json;
    let register = |i, code: &str| {
        server.request(
            "register",
            "",
            0,
            &json!({"name":format!("user{i}"),"password":"example123","invite":code}).to_string(),
        )
    };
    let admin =
        |token: &str, v: serde_json::Value| server.request("owner", token, 0, &v.to_string());
    let check = |c: &str| server.request("check", "", 0, &json!({"invite":c}).to_string());
    let boot = code.unwrap();
    assert_eq!(check(&boot).unwrap()["owner"], true);
    let first = register(1, &boot).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(register(2, &boot).is_err());
    assert!(check(&boot).is_err());
    assert!(admin(&first, json!({"action":"invite"})).is_err());
    admin(&first,json!({"action":"configure","config":{"name":"内部测试","resources":{"bandwidth_mbps":if mode=="low"{4}else{200},"monthly_traffic_gb":0,"max_online_users":4}}})).unwrap();
    let create = || {
        admin(&first, json!({"action":"invite"})).unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let old = create();
    admin(&first, json!({"action":"revoke"})).unwrap();
    assert!(check(&old).is_err());
    let code = create();
    assert_eq!(check(&code).unwrap()["owner"], false);
    let package = || {
        let p = admin(&first, json!({"action":"package","hours":24,"limit":1})).unwrap();
        let name =
            voice_client::dedicated::filename(&server, p["token"].as_str().unwrap()).unwrap();
        assert!(name.starts_with(&format!("OpenVoice-{}", &p["id"].as_str().unwrap()[..10])));
        let client = voice_client::dedicated::parse(&name.replace(".exe", " (1).exe")).unwrap();
        assert_eq!(client.endpoint.scope(), server.scope());
        assert_eq!(check(&client.grant).unwrap()["owner"], false);
        (p, client.grant)
    };
    assert!(admin(&first, json!({"action":"package","hours":0,"limit":1})).is_err());
    assert!(admin(&first, json!({"action":"package","hours":1,"limit":0})).is_err());
    let (info, cancel) = package();
    let (_, friend) = package();
    admin(
        &first,
        json!({"action":"revoke_package","package":info["id"]}),
    )
    .unwrap();
    assert!(register(2, &cancel).is_err());
    assert!(register(1, &friend).is_err());
    let t = register(2, &friend).unwrap();
    assert!(register(3, &friend).is_err());
    assert!(check(&friend).is_err());
    assert!(admin(
        t["token"].as_str().unwrap(),
        json!({"action":"package","hours":1,"limit":1})
    )
    .is_err());
    let again = server
        .request(
            "login",
            "",
            0,
            r#"{"name":"user2","password":"example123"}"#,
        )
        .unwrap();
    let mut tokens = vec![first.clone(), again["token"].as_str().unwrap().to_owned()];
    for i in 3..=4 {
        tokens.push(
            register(i, &code).unwrap()["token"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    let (_, pending) = package();
    assert!(admin(&tokens[1], json!({"action":"transfer","id":2})).is_err());
    admin(&first,json!({"action":"channel","index":2,"channel":{"name":"第三频道","capacity":4,"height":720,"fps":30}})).unwrap();
    assert_eq!(
        admin(&first, json!({"action":"status"})).unwrap()["channels"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    admin(&first, json!({"action":"channel","index":2,"channel":null})).unwrap();
    let list = server.request("channels", &tokens[0], 0, "").unwrap();
    assert_eq!(list[0]["server_online"], 4);
    assert_eq!(list[0]["server_limit"], 4);
    assert_eq!(list[0]["online"], 0);
    let fifth =
        serde_json::json!({"name":"user5","password":"example123","invite":code}).to_string();
    assert_eq!(
        server.request("register", "", 0, &fifth).unwrap_err(),
        "服务器在线人数已满"
    );
    assert!(server.websocket("screen", &tokens[0], 0).is_err());
    let join = |i: usize, ch| {
        let v = server.request("voice", &tokens[i], ch, "").unwrap();
        Link::connect(
            "127.0.0.1:47000".parse().unwrap(),
            i as u32 + 1,
            key(v["key"].as_str().unwrap()).unwrap(),
            false,
        )
        .unwrap()
    };
    let mut links: Vec<_> = (0..4).map(|i| join(i, i / 2)).collect();
    thread::sleep(Duration::from_millis(40));
    for (i, l) in links.iter_mut().enumerate() {
        l.poll(false).unwrap();
        assert!(l.uses_opus());
        assert_eq!(l.members.len(), 2);
        assert!(l.members.contains_key(&((i as u32 / 2) * 2 + 1)));
    }
    let list = server.request("channels", &tokens[0], 0, "").unwrap();
    assert_eq!(list[0]["online"], 2);
    assert_eq!(list[1]["online"], 2);
    assert!(server.request("voice", &tokens[2], 0, "").is_err());
    assert!(server.request("voice", &tokens[0], 99, "").is_err());
    use voice_server::chat_wire::{Answer, Feed, Query};
    let chat = |i: usize, ch: usize, q: Query| {
        let mut w = server.websocket("screen", &tokens[i], ch).unwrap();
        let req = [b"CHAT5".as_slice(), &serde_json::to_vec(&q).unwrap()].concat();
        serde_json::from_slice::<Answer>(&exchange(&mut w, &req))
            .unwrap()
            .unwrap()
    };
    let set_id =
        |token: &str, n: &str| server.request("me", token, 0, &json!({"display":n}).to_string());
    assert_eq!(set_id(&tokens[0], "星").unwrap()["name"], "星");
    assert!(set_id(&tokens[1], "星").is_err());
    assert!(set_id(&tokens[1], "").is_err());
    assert!(set_id(&tokens[1], "x x").is_err());
    assert!(set_id(&tokens[1], "12345678901234567").is_err());
    assert_eq!(
        server.request("me", &tokens[0], 0, "").unwrap()["name"],
        "星"
    );
    assert!(admin(&first, json!({"action":"channel","index":0,"channel":null})).is_err());
    let edit = |capacity| {
        admin(
            &first,
            json!({"action":"channel","index":0,"channel":{"name":"新大厅","capacity":capacity,"height":720,"fps":30}}),
        )
    };
    assert!(edit(1).is_err());
    edit(2).unwrap();
    let mut feed = server.websocket("screen", &tokens[1], 0).unwrap();
    let initial: Feed = serde_json::from_slice(&exchange(&mut feed, b"FEED5")).unwrap();
    assert_eq!(initial.head, 0);
    assert_eq!(initial.aliases[&1], "星");
    let sent = chat(0, 0, Query::Say("你好 https://example.org".into()));
    assert_eq!(sent[0].user, 1);
    assert_eq!(sent[0].name, "星");
    let pushed: Feed = serde_json::from_slice(&feed.read().unwrap().into_data()).unwrap();
    assert_eq!(pushed.head, 1);
    assert_eq!(chat(1, 0, Query::Before(0)), sent);
    assert!(chat(2, 1, Query::Before(0)).is_empty());
    assert!(server.websocket("screen", &tokens[0], 1).is_err());
    let mut too_high = server.websocket("screen", &tokens[0], 0).unwrap();
    too_high.send(Message::binary(b"PUBl<".to_vec())).unwrap();
    assert!(too_high.read().is_err());
    let tone = std::array::from_fn(|i| (i as f32 * 0.12).sin() * 0.25);
    for _ in 0..2 {
        links[0].transmit(&tone).unwrap();
    }
    thread::sleep(Duration::from_millis(30));
    for l in &mut links {
        l.poll(false).unwrap();
    }
    assert!(links[1].mix().iter().any(|v| v.abs() > 0.05));
    assert_eq!(links[2].mix(), [0.; 480]);
    assert_eq!(
        server
            .request("users", &tokens[1], 0, "")
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(server.websocket("screen", &tokens[1], 1).is_err());
    // Compare the old UDP-first order with announcing layers before UDP.
    // Select a cap immediately after subscribing, before any periodic heartbeat.
    if mode == "normal" {
        for announce in [false, true] {
            let ws = |i: usize| server.websocket("screen", &tokens[i], i / 2).unwrap();
            let mut host = ws(2);
            let ticket = exchange(&mut host, b"PUB5l<");
            let mut publisher = screen::Link::client(&ticket[..54]).unwrap();
            if announce {
                assert_eq!(exchange(&mut host, b"tL\0").len(), 9);
            }
            assert_eq!(exchange(&mut ws(3), b"INFO"), 0u32.to_le_bytes());
            let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
            udp.connect("127.0.0.1:47004").unwrap();
            udp.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            let mut buf = [0; 1200];
            udp.send(&publisher.seal(b"H")).unwrap();
            let n = udp.recv(&mut buf).unwrap();
            assert_eq!(publisher.open(&buf[..n]).unwrap(), b"H");
            assert_eq!(exchange(&mut ws(3), b"INFO"), 3u32.to_le_bytes());
            let sub = [b"SUB5".as_slice(), &3u32.to_le_bytes()].concat();
            for viewer in [1, 3] {
                let mut original = ws(viewer);
                assert_eq!(exchange(&mut original, &sub).len(), 56);
                for cap in [4, 8, 12, 20] {
                    let mut next = ws(viewer);
                    let reply = exchange(&mut next, &[sub.as_slice(), &[cap]].concat());
                    if announce {
                        assert_eq!(reply.len(), 56);
                        original = next;
                    } else {
                        assert_eq!(reply, b"OLD");
                    }
                    assert_eq!(exchange(&mut original, b"W")[0], b'K');
                }
            }
            host.send(Message::binary(b"END".to_vec())).unwrap();
            assert!(host.read().is_err());
        }
        println!(
            "PASS immediate SUB5 on visible host: OLD before announcement, all caps accepted after"
        );
    }
    let mut sockets: Vec<_> = (0..4)
        .map(|i| server.websocket("screen", &tokens[i], i / 2).unwrap())
        .collect();
    let mut media = Vec::new();
    for (i, socket) in sockets.iter_mut().enumerate() {
        let b = if i % 2 == 0 {
            if i == 0 {
                b"PUBH\x1e".to_vec()
            } else {
                b"PUB5l<".to_vec()
            }
        } else {
            [b"SUB4".as_slice(), &(i as u32).to_le_bytes()].concat()
        };
        let t = exchange(socket, &b);
        assert_eq!(t.len(), 56);
        assert_eq!(t[54..], if i < 2 { [72, 30] } else { [108, 60] });
        let mut ticket = screen::Link::client(&t[..54]).unwrap();
        let s = UdpSocket::bind("127.0.0.1:0").unwrap();
        s.connect("127.0.0.1:47004").unwrap();
        s.set_read_timeout(Some(Duration::from_millis(250)))
            .unwrap();
        s.send(&ticket.seal(b"H")).unwrap();
        let mut buf = [0; 1200];
        let n = s.recv(&mut buf).unwrap();
        assert_eq!(&ticket.open(&buf[..n]).unwrap(), b"H");
        media.push((s, ticket));
    }
    for i in [0, 2] {
        let k = exchange(&mut sockets[i], b"t");
        if mode == "normal" {
            assert_eq!(u16::from_le_bytes([k[4], k[5]]), 20000);
        }
        assert_eq!(&k[..2], b"K\x01");
        assert_eq!(k.len(), 8);
        if mode == "low" {
            assert!(u16::from_le_bytes([k[4], k[5]]) < 2300);
        }
        assert_eq!(
            &k[6..],
            if mode == "low" || i == 0 {
                &[72, 30]
            } else {
                &[108, 60]
            }
        );
    }
    let mut buf = [0; 1200];
    for i in [0, 2] {
        let (s, l) = &mut media[i];
        s.send(&l.seal(&[b'D', i as u8])).unwrap();
    }
    for i in [1, 3] {
        let (s, l) = &mut media[i];
        let n = s.recv(&mut buf).unwrap();
        assert_eq!(l.open(&buf[..n]).unwrap(), [b'D', i as u8 - 1]);
        assert!(s.recv(&mut buf).is_err());
    }
    let mut a = server.websocket("screen", &tokens[1], 0).unwrap();
    let list: Feed = serde_json::from_slice(&exchange(&mut a, b"FEED5")).unwrap();
    assert_eq!(
        list.streams.iter().map(|s| s.host).collect::<Vec<_>>(),
        [1, 3]
    );
    let mut b = server.websocket("screen", &tokens[3], 1).unwrap();
    let list: Feed = serde_json::from_slice(&exchange(&mut b, b"FEED5")).unwrap();
    assert_eq!(list.streams.iter().map(|s| s.host).collect::<Vec<_>>(), [3]);
    let sub = |host: u32| [b"SUB5".as_slice(), &host.to_le_bytes()].concat();
    let mut denied = server.websocket("screen", &tokens[3], 1).unwrap();
    assert_eq!(exchange(&mut denied, &sub(1)), b"NONE");
    if mode == "normal" {
        let mut legacy = server.websocket("screen", &tokens[1], 0).unwrap();
        let mut limited = sub(3);
        limited.push(4);
        assert_eq!(exchange(&mut legacy, &limited), b"OLD");
        let report: &[u8] = b"tL\0";
        assert_eq!(exchange(&mut sockets[2], report)[8], 1);
        let mut cross = server.websocket("screen", &tokens[1], 0).unwrap();
        let next = exchange(&mut cross, &sub(3));
        assert_eq!(next.len(), 56);
        let mut l = screen::Link::client(&next[..54]).unwrap();
        let s = UdpSocket::bind("127.0.0.1:0").unwrap();
        s.connect("127.0.0.1:47004").unwrap();
        s.set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        s.send(&l.seal(b"H")).unwrap();
        let n = s.recv(&mut buf).unwrap();
        assert_eq!(l.open(&buf[..n]).unwrap(), b"H");
        for frame in [b"Dscreen".as_slice(), b"Dsystem-sound"] {
            let (source, key) = &mut media[2];
            source.send(&key.seal(frame)).unwrap();
            let n = s.recv(&mut buf).unwrap();
            assert_eq!(l.open(&buf[..n]).unwrap(), frame);
            let (orig, link) = &mut media[3];
            let n = orig.recv(&mut buf).unwrap();
            assert_eq!(link.open(&buf[..n]).unwrap(), frame);
        }
        let (old, key) = &mut media[0];
        old.send(&key.seal(b"Dold")).unwrap();
        assert!(media[1].0.recv(&mut buf).is_err());
        assert_eq!(chat(1, 0, Query::Before(0)), sent);
        assert!(server.websocket("screen", &tokens[1], 1).is_err());
        assert_eq!(exchange(&mut cross, b"W")[0], b'K');
        let mut low = server.websocket("screen", &tokens[1], 0).unwrap();
        let lt = exchange(&mut low, &limited);
        let mut ll = screen::Link::client(&lt[..54]).unwrap();
        s.send(&ll.seal(b"H")).unwrap();
        let n = s.recv(&mut buf).unwrap();
        assert_eq!(ll.open(&buf[..n]).unwrap(), b"H");
        assert_eq!(exchange(&mut low, b"W\x03")[0], b'K');
        let active = exchange(&mut sockets[2], report);
        assert_eq!((active[2], active[8]), (0, 17));
        let source = u32::from(u16::from_le_bytes([active[4], active[5]]));
        assert_eq!(source, 16000, "original + 4 Mbps must fit in 20 Mbps");
        for marker in [b'V', b'C'] {
            let (source, key) = &mut media[2];
            source.send(&key.seal(&[b'D', marker, 1])).unwrap();
            source.send(&key.seal(&[0x84, marker, 4])).unwrap();
            let n = s.recv(&mut buf).unwrap();
            assert_eq!(ll.open(&buf[..n]).unwrap(), [b'D', marker, 4]);
            let (orig, link) = &mut media[3];
            let n = orig.recv(&mut buf).unwrap();
            assert_eq!(link.open(&buf[..n]).unwrap(), [b'D', marker, 1]);
        }
        let mut failed = report.to_vec();
        *failed.last_mut().unwrap() = 16;
        exchange(&mut sockets[2], &failed);
        assert_eq!(exchange(&mut low, b"W"), b"FULL");
        assert_eq!(exchange(&mut sockets[3], b"W")[0], b'K');
        println!("PASS renamed ID, default room edit, layer selection, isolated video + audio, encoder exhaustion");
    }
    println!("PASS V5 push, isolated chat, joined-only viewing, old host privacy, cross-channel UDP and source switch");
    let mut moved = join(1, 1);
    thread::sleep(Duration::from_millis(30));
    moved.poll(false).unwrap();
    assert_eq!(moved.members.len(), 3);
    let (s, l) = &mut media[0];
    s.send(&l.seal(b"Dold")).unwrap();
    assert!(media[1].0.recv(&mut buf).is_err());
    assert!(server.websocket("screen", &tokens[1], 0).is_err());
    let mut live = server.websocket("screen", &tokens[1], 1).unwrap();
    assert_eq!(exchange(&mut live, b"LIVE"), 3u32.to_le_bytes());
    // The public host ends. Both the old live cursor and new stream list must clear.
    sockets[2].send(Message::binary(b"END".to_vec())).unwrap();
    assert!(sockets[2].read().is_err());
    assert_eq!(
        live.read().unwrap().into_data().as_ref(),
        0u32.to_le_bytes()
    );
    let stopped: Feed = serde_json::from_slice(&b.read().unwrap().into_data()).unwrap();
    assert!(stopped.streams.is_empty());
    assert_eq!(exchange(&mut sockets[3], b"W"), b"END");
    assert!(chat(1, 1, Query::Before(0)).is_empty());
    println!("PASS end broadcast events and switched chat isolation");
    let mut ws = server.websocket("channel", &tokens[1], 1).unwrap();
    let v = server.request("voice", &tokens[1], 1, "").unwrap();
    let k = key(v["key"].as_str().unwrap()).unwrap();
    let hello = voice_server::Packet {
        id: 2,
        session: voice_server::random(),
        seq: 0,
        body: vec![voice_server::HELLO],
    }
    .seal(&k, false);
    assert_eq!(
        voice_server::Packet::open(&exchange(&mut ws, &hello), &k, true)
            .unwrap()
            .body[0],
        voice_server::CHALLENGE
    );
    server.request("logout", &tokens[3], 0, "").unwrap();
    assert!(server.request("register", "", 0, &fifth).is_ok());
    assert!(server.request("me", &tokens[3], 0, "").is_err());
    admin(&first, json!({"action":"kick","id":2})).unwrap();
    assert!(server.request("me", &tokens[1], 0, "").is_err());
    admin(&first, json!({"action":"ban","id":2})).unwrap();
    assert!(server
        .request(
            "login",
            "",
            0,
            r#"{"name":"user2","password":"example123"}"#
        )
        .is_err());
    admin(&first, json!({"action":"enable","id":2})).unwrap();
    admin(&first, json!({"action":"transfer","id":3})).unwrap();
    assert!(admin(&first, json!({"action":"status"})).is_err());
    assert!(admin(&tokens[2], json!({"action":"status"})).is_ok());
    assert!(check(&code).is_err());
    assert!(check(&pending).is_err());
    println!("PASS dedicated EXE quotas, revocation, login, bootstrap, owner controls, transfer, capacity, logout, dynamic profile, TLS pin + reject, register, Opus isolation, concurrent screen UDP, channel move + revocation, WSS");
}
