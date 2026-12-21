mod accounts;
mod api;
mod bridge;
mod channels;
mod chat;
mod gateway;
mod identity;
mod packages;
mod resources;
mod share;
mod updates;
use std::{
    collections::BTreeMap,
    env,
    error::Error,
    fs,
    io::{self, Write},
    net::UdpSocket,
    time::{Duration, Instant},
};
use voice_server::{random, Key, Room, MAX_PACKET};
type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn init(path: &str, count: u32) -> Result<()> {
    if !(1..=32).contains(&count) {
        return Err("user count must be 1..32".into());
    }
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    for id in 1..=count {
        write!(file, "{id} ")?;
        for b in random::<32>() {
            write!(file, "{b:02x}")?;
        }
        writeln!(file)?;
    }
    file.sync_all()?;
    Ok(())
}
fn load(path: &str) -> Result<Room> {
    let mut keys = BTreeMap::new();
    for line in fs::read_to_string(path)?.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        let [id, hex] = fields.as_slice() else {
            return Err("expected ID and hex key".into());
        };
        if hex.len() != 64 || !hex.bytes().all(|x| x.is_ascii_hexdigit()) {
            return Err("invalid key".into());
        }
        let mut key: Key = [0; 32];
        for (i, b) in key.iter_mut().enumerate() {
            *b = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)?;
        }
        if keys.insert(id.parse()?, key).is_some() {
            return Err("duplicate user ID".into());
        }
    }
    Ok(Room::new(keys)?)
}
fn serve(path: &str, bind: &str, api_port: Option<u16>, public: Option<&str>) -> Result<()> {
    let directory = channels::Directory::load(path.as_ref(), public.is_some())?;
    let mut rooms: Vec<_> = if api_port.is_some() {
        (0..directory.config.read().unwrap().len())
            .map(|_| Room::limited(32))
            .collect()
    } else {
        vec![load(path)?]
    };
    let mut active: BTreeMap<u32, (usize, Key)> = BTreeMap::new();
    let socket = UdpSocket::bind(bind)?;
    socket.set_read_timeout(Some(Duration::from_millis(250)))?;
    let local_test = socket.local_addr()?.ip().is_loopback();
    let auth = if let Some(port) = api_port {
        let (grants, port) = api::start(path.as_ref(), port, directory.clone())?;
        if let Some(tls) = public {
            let hub = share::Hub::start(
                directory.clone(),
                grants.clone(),
                UdpSocket::bind((socket.local_addr()?.ip(), voice_server::screen::PORT))?,
            );
            gateway::start(
                path.into(),
                std::net::TcpListener::bind(tls)?,
                port,
                socket.local_addr()?.port(),
                hub,
            )?;
        } else {
            println!("accounts 127.0.0.1:{port}");
        }
        Some(grants)
    } else {
        None
    };
    println!("listening {}", socket.local_addr()?);
    io::stdout().flush()?;
    let mut buf = [0; MAX_PACKET + 1];
    let mut errors = 0u64;
    let mut timeout = Duration::from_millis(250);
    loop {
        let next = rooms
            .iter()
            .filter_map(|r| r.batch_wait(Instant::now()))
            .min()
            .unwrap_or(Duration::from_millis(250));
        if timeout != next {
            socket.set_read_timeout(Some(next))?;
            timeout = next;
        }
        let incoming = socket.recv_from(&mut buf);
        let mut out = Vec::new();
        if let Some(keys) = auth.as_ref().and_then(api::Grants::changes) {
            let required = directory.config.read().unwrap().len();
            while rooms.len() < required {
                rooms.push(Room::limited(32));
            }
            for (&id, &(ch, _)) in &active {
                if keys.get(&id) != active.get(&id) {
                    out.extend(rooms[ch].authorize(id, None));
                }
            }
            for (&id, &(ch, key)) in &keys {
                if active.get(&id) != keys.get(&id) {
                    out.extend(rooms[ch].authorize(id, Some(key)));
                }
            }
            active = keys;
        }
        let received = match incoming {
            Ok((n, addr)) => {
                let index = if auth.is_none() {
                    Some(0)
                } else {
                    voice_server::recipient(&buf[..n]).and_then(|id| active.get(&id).map(|v| v.0))
                };
                let now = Instant::now();
                if let Some(i) = index {
                    out.extend(rooms[i].receive(addr, &buf[..n], now));
                }
                rooms
                    .iter_mut()
                    .enumerate()
                    .filter(|(i, _)| Some(*i) != index)
                    .flat_map(|(_, r)| r.expire(now))
                    .collect::<Vec<_>>()
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionRefused
                ) =>
            {
                rooms
                    .iter_mut()
                    .flat_map(|r| r.expire(Instant::now()))
                    .collect()
            }
            Err(e) => return Err(e.into()),
        };
        out.extend(received);
        directory.refresh(&rooms);
        for (addr, data) in out {
            if let Err(e) = socket.send_to(&data, addr) {
                errors += 1;
                if errors.is_power_of_two() {
                    eprintln!("UDP send errors {errors}, last error {e}");
                }
            } else if !addr.ip().is_loopback() || local_test {
                directory
                    .policy
                    .other
                    .fetch_add(data.len() as u64 + 28, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
}
fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [cmd, path, endpoint, args @ ..]
            if cmd == "setup" || (cmd == "invite" && args.is_empty()) =>
        {
            let dir = std::path::Path::new(path);
            if !voice_server::invitation::address(endpoint) {
                return Err("expected HOST:PORT".into());
            }
            if cmd == "setup" {
                let text = resources::setup(args)?;
                accounts::admin(dir, &["init".into()])?;
                fs::write(dir.join("config.toml"), text)?;
                let config = channels::Directory::load(dir, false)?;
                fs::write(
                    dir.join("channels.json"),
                    serde_json::to_vec_pretty(&*config.config.read().unwrap())?,
                )?;
            }
            let db = accounts::Db::open(dir)?;
            let code = db.rotate(!db.users.iter().any(|u| u.owner))?;
            let (_, pin) = identity::load(dir)?;
            println!(
                "{}",
                voice_server::invitation::encode(endpoint, &pin, &code)
                    .ok_or("invalid endpoint")?
            );
            Ok(())
        }
        [cmd, path] if cmd == "start" => {
            serve(path, "0.0.0.0:47000", Some(0), Some("0.0.0.0:47443"))
        }
        [cmd, path, tls] if cmd == "start" => {
            let address = tls.parse::<std::net::SocketAddrV4>()?;
            serve(path, &format!("{}:47000", address.ip()), Some(0), Some(tls))
        }
        [cmd, path, count] if cmd == "init" => init(path, count.parse()?),
        [cmd, path] if cmd == "serve" => serve(path, "127.0.0.1:47000", None, None),
        [cmd, path, bind] if cmd == "serve" => serve(path, bind, None, None),
        [cmd, path, rest @ ..] if cmd == "admin" => accounts::admin(path.as_ref(), rest),
        [cmd, path] if cmd == "run" => serve(path, "127.0.0.1:47000", Some(47001), None),
        [cmd, path, bind, port] if cmd == "run" => serve(path, bind, Some(port.parse()?), None),
        _ => Err(concat!(
            "voice-server setup|invite DIR HOST:PORT | start DIR [BIND:PORT] | ",
            "admin DIR ACTION [NAME] | run DIR [BIND:PORT API_PORT] | ",
            "init KEYS COUNT | serve KEYS [BIND:PORT]"
        )
        .into()),
    }
}
