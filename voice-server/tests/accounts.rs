use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpStream, UdpSocket},
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};
use voice_server::*;
const BIN: &str = env!("CARGO_BIN_EXE_voice-server");
struct Store(PathBuf);
impl Drop for Store {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl Store {
    fn admin(&self, args: &[&str], password: &str) -> bool {
        let mut child = Command::new(BIN)
            .arg("admin")
            .arg(&self.0)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        if matches!(args.first(), Some(&"add" | &"passwd")) {
            writeln!(child.stdin.take().unwrap(), "{password}").unwrap();
        }
        child.wait().unwrap().success()
    }
    fn run(&self) -> Service {
        let mut child = Command::new(BIN)
            .arg("run")
            .arg(&self.0)
            .args(["127.0.0.1:0", "0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap())
            .lines()
            .map(|l| l.unwrap().split_whitespace().nth(1).unwrap().to_owned());
        Service {
            api: lines.next().unwrap(),
            udp: lines.next().unwrap(),
            child,
        }
    }
}
struct Service {
    api: String,
    udp: String,
    child: Child,
}
impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Service {
    fn call(&self, path: &str, token: &str, body: Value, code: u16) -> Value {
        let mut stream = TcpStream::connect(&self.api).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let verb = if matches!(path, "me" | "users" | "channels") {
            "GET"
        } else {
            "POST"
        };
        let data = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        write!(stream,"{verb} /v1/{path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{data}",data.len()).unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        let (h, b) = raw.split_once("\r\n\r\n").unwrap();
        assert_eq!(h.split_whitespace().nth(1).unwrap(), code.to_string());
        serde_json::from_str(b).unwrap()
    }
    fn login(&self, p: &str, code: u16) -> Value {
        self.call("login", "", json!({"name":"小明","password":p}), code)
    }
    fn grant(&self, t: &str) -> Key {
        let data = self.call("voice", t, Value::Null, 200);
        let h = data["key"].as_str().unwrap();
        std::array::from_fn(|i| u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).unwrap())
    }
    fn join(&self, key: Key) -> (UdpSocket, Session) {
        let s = UdpSocket::bind("127.0.0.1:0").unwrap();
        s.connect(&self.udp).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut b = [0; MAX_PACKET];
        let mut send = |session, seq, body| {
            s.send(
                &Packet {
                    id: 1,
                    session,
                    seq,
                    body,
                }
                .seal(&key, false),
            )
            .unwrap();
            let n = s.recv(&mut b).unwrap();
            Packet::open(&b[..n], &key, true).unwrap()
        };
        let sid = send(random(), 0, vec![HELLO]).session;
        assert_eq!(send(sid, 1, vec![JOIN, 0]).body[0], ROSTER);
        (s, sid)
    }
}
fn rejected(s: UdpSocket, session: Session, key: Key) {
    s.set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    s.send(
        &Packet {
            id: 1,
            session,
            seq: 3,
            body: vec![PING],
        }
        .seal(&key, false),
    )
    .unwrap();
    let mut b = [0; MAX_PACKET];
    let e = s.recv(&mut b).unwrap_err();
    assert!(matches!(
        e.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    ));
}
#[test]
fn account_lifecycle() {
    let store = Store(
        std::env::temp_dir().join(format!("voice-account-{:x}", u128::from_le_bytes(random()))),
    );
    assert!(store.admin(&["init"], ""));
    assert!(!store.admin(&["add", "小明"], "short"));
    assert!(!store.admin(&["add", "小明"], "1234567890123"));
    let pass = "六个中文字符";
    assert!(store.admin(&["add", "小明"], pass));
    assert!(!store.admin(&["add", "小明"], pass));
    let srv = store.run();
    srv.login("incorrect", 401);
    let first = srv.login(pass, 200);
    let token = first["token"].as_str().unwrap();
    let db = std::fs::read_to_string(store.0.join("users.json")).unwrap();
    assert!(!db.contains(pass) && !db.contains(token) && db.contains("argon2id"));
    drop(srv);
    let srv = store.run();
    assert_eq!(srv.call("me", token, Value::Null, 200)["name"], "小明");
    assert_eq!(
        srv.call("users", token, Value::Null, 200),
        json!([{"name":"小明","id":1}])
    );
    let old = srv.grant(token);
    let (s, id) = srv.join(old);
    let key = srv.grant(token);
    rejected(s, id, old);
    let (s, id) = srv.join(key);
    srv.call("logout", token, Value::Null, 200);
    srv.call("voice", token, Value::Null, 401);
    rejected(s, id, key);
    let login = srv.login(pass, 200);
    let t = login["token"].as_str().unwrap();
    let key = srv.grant(t);
    let (s, id) = srv.join(key);
    assert!(store.admin(&["disable", "小明"], ""));
    srv.call("me", t, Value::Null, 401);
    srv.login(pass, 401);
    std::thread::sleep(Duration::from_millis(550));
    rejected(s, id, key);
    assert!(store.admin(&["enable", "小明"], ""));
    srv.call("me", t, Value::Null, 401);
    let login = srv.login(pass, 200);
    let t = login["token"].as_str().unwrap();
    assert!(!store.admin(&["passwd", "小明"], "12345"));
    assert!(!store.admin(&["passwd", "小明"], "1234567890123"));
    assert!(store.admin(&["passwd", "小明"], "NewPassword1"));
    srv.login(pass, 401);
    srv.call("me", t, Value::Null, 401);
    let next = srv.login("NewPassword1", 200);
    assert!(store.admin(&["revoke", "小明"], ""));
    srv.call("me", next["token"].as_str().unwrap(), Value::Null, 401);
}

#[test]
fn invitation_registration() {
    let store = Store(
        std::env::temp_dir().join(format!("voice-invite-{:x}", u128::from_le_bytes(random()))),
    );
    assert!(store.admin(&["init"], ""));
    let old = "ABCDEFGH23456789";
    std::fs::write(store.0.join("invite"), old).unwrap();
    let srv = store.run();
    let invite = || {
        let o = Command::new(BIN)
            .arg("admin")
            .arg(&store.0)
            .arg("invite")
            .output()
            .unwrap();
        assert!(o.status.success());
        String::from_utf8(o.stdout).unwrap().trim().to_owned()
    };
    let code = invite();
    assert_eq!(code.len(), 6);
    assert!(code.bytes().all(|b| b.is_ascii_alphanumeric()));
    let reg = |s: &Service, n: &str, p: &str, i: &str, status| {
        s.call(
            "register",
            "",
            json!({"name":n,"password":p,"invite":i}),
            status,
        )
    };
    srv.call(
        "register",
        "",
        json!({"name":"小明","password":"123456"}),
        403,
    );
    reg(&srv, "小明", "123456", "bad", 403);
    reg(&srv, "小明", "123456", old, 403);
    reg(
        &srv,
        "小明",
        "123456",
        &format!("{}-{}", &code[..3], &code[3..]),
        403,
    );
    reg(&srv, "小 明", "123456", &code, 422);
    reg(&srv, "小明", "12345", &code, 422);
    reg(&srv, "小明", "1234567890123", &code, 422);
    let data = reg(&srv, "小明", "123456", &code.to_lowercase(), 200);
    assert_eq!(data["id"], 1);
    let token = data["token"].as_str().unwrap();
    let _joined = srv.join(srv.grant(token));
    reg(&srv, "小明", "654321", &code, 409);
    reg(&srv, "小明", "654321", "bad", 403);
    assert_eq!(srv.call("me", token, Value::Null, 200)["name"], "小明");
    drop(srv);
    let srv = store.run();
    assert_eq!(invite(), code);
    assert_eq!(reg(&srv, "朋友", "123456", &code, 200)["id"], 2);
    assert!(store.admin(&["rotate-invite"], ""));
    assert_ne!(invite(), code);
    assert_eq!(invite().len(), 6);
    reg(&srv, "新用户", "123456", &code, 403);
    reg(&srv, "新用户", "123456", &invite(), 200);
    srv.login("123456", 200);
    for _ in 0..27 {
        reg(&srv, "测试", "123456", "wrong", 403);
    }
    reg(&srv, "测试", "123456", "wrong", 429);
    srv.login("123456", 200);
}

#[test]
fn login_is_independent_but_voice_moves_once() {
    let store =
        Store(std::env::temp_dir().join(format!("handoff-{:x}", u128::from_le_bytes(random()))));
    assert!(store.admin(&["init"], ""));
    assert!(store.admin(&["add", "小明"], "secret1"));
    let srv = store.run();
    let pc = srv.login("secret1", 200);
    let a = pc["token"].as_str().unwrap();
    let k = srv.grant(a);
    let (udp, sid) = srv.join(k);
    let phone = srv.login("secret1", 200);
    let b = phone["token"].as_str().unwrap();
    assert_ne!(a, b);
    srv.call("me", a, Value::Null, 200);
    assert_eq!(
        srv.call("channels", b, Value::Null, 200)[0]["server_online"],
        1
    );
    let manual = json!({"resume":false});
    let resume = json!({"resume":true});
    srv.call("voice", b, resume.clone(), 423);
    srv.call("voice", b, json!({"resume":"no"}), 400);
    let check_ping = |s: &UdpSocket, session, key: &Key| {
        s.send(
            &Packet {
                id: 1,
                session,
                seq: 2,
                body: vec![PING],
            }
            .seal(key, false),
        )
        .unwrap();
        let mut buf = [0; MAX_PACKET];
        let n = s.recv(&mut buf).unwrap();
        assert!(Packet::open(&buf[..n], key, true).is_some());
    };
    check_ping(&udp, sid, &k);
    let data = srv.call("voice", b, manual.clone(), 200);
    let h = data["key"].as_str().unwrap();
    let k2 = std::array::from_fn(|i| u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).unwrap());
    let (udp2, sid2) = srv.join(k2);
    rejected(udp, sid, k);
    for _ in 0..2 {
        srv.call("voice", a, resume.clone(), 423);
    }
    srv.call("me", a, Value::Null, 200);
    check_ping(&udp2, sid2, &k2);
    drop(srv);
    let srv = store.run();
    srv.call("voice", a, resume.clone(), 423);
    srv.call("voice", b, resume.clone(), 200);
    srv.call("voice", a, manual.clone(), 200);
    srv.call("voice", b, Value::Null, 409);
    let phone_key = srv.grant(b);
    let (phone_udp, phone_sid) = srv.join(phone_key);
    srv.call("logout", a, Value::Null, 200);
    srv.call("me", a, Value::Null, 401);
    srv.call("me", b, Value::Null, 200);
    check_ping(&phone_udp, phone_sid, &phone_key);
    let c = srv.login("secret1", 200);
    assert!(store.admin(&["revoke", "小明"], ""));
    for token in [b, c["token"].as_str().unwrap()] {
        srv.call("me", token, Value::Null, 401);
    }
}
