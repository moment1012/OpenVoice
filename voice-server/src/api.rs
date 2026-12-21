//! Loopback-only JSON API. Put an HTTPS reverse proxy in front for remote use.
use crate::{accounts::*, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use tiny_http::{Header, Method, Request, Response, Server};
use voice_server::{random, Key};

const LOGIN_TTL: u64 = 30 * 86400;
const VOICE_TTL: u64 = 8 * 3600;
struct Lease {
    connected: bool,
    previous: Option<voice_server::Session>,
    seen: Instant,
    channel: usize,
    token: Key,
    key: Key,
    until: u64,
}
#[derive(Clone, Default)]
pub struct Grants(Arc<Mutex<BTreeMap<u32, Lease>>>, Arc<AtomicBool>);
impl Grants {
    pub fn owns(&self, id: u32, ch: usize, sid: voice_server::Session, token: &Key) -> bool {
        self.0.lock().unwrap().get(&id).is_some_and(|l| {
            l.token == *token && l.channel == ch && l.until > now() && l.previous != Some(sid)
        })
    }
    // The UDP owner only snapshots keys on changes, never on every audio packet.
    pub fn changes(&self) -> Option<BTreeMap<u32, (usize, Key)>> {
        if !self.1.swap(false, Ordering::AcqRel) {
            return None;
        }
        Some(
            self.0
                .lock()
                .unwrap()
                .iter()
                .map(|(&id, l)| (id, (l.channel, l.key)))
                .collect(),
        )
    }
    fn revoke(&self, id: u32) {
        self.0.lock().unwrap().remove(&id);
        self.1.store(true, Ordering::Release);
    }
    fn check(&self, path: &Path, d: &crate::channels::Directory) {
        // Database first, then grants, same lock ordering as the HTTP worker.
        let db = Db::open(path);
        let time = now();
        let mut live = self.0.lock().unwrap();
        let count = live.len();
        live.retain(|id, l| {
            if d.get(*id)
                .is_some_and(|v| v.0 == l.channel && Some(v.1) != l.previous)
            {
                l.connected = true;
                l.seen = Instant::now();
            }
            l.seen.elapsed()
                < if l.connected {
                    Duration::from_millis(500)
                } else {
                    Duration::from_secs(15)
                }
                && l.until > time
                && db.as_ref().is_ok_and(|d| {
                    d.users
                        .iter()
                        .any(|u| u.id == *id && u.valid(&l.token, time))
                })
        });
        let mut sizes = vec![0; d.config.read().unwrap().len()];
        for l in live.values() {
            sizes[l.channel] += 1
        }
        d.policy.reserve_voice(&sizes, false);
        if count != live.len() {
            self.1.store(true, Ordering::Release);
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    name: String,
    password: String,
    invite: Option<String>,
}
struct Api {
    online: BTreeMap<u32, BTreeMap<Key, Instant>>,
    directory: crate::channels::Directory,
    path: PathBuf,
    grants: Grants,
    dummy: String,
    attempts: VecDeque<Instant>,
    registrations: VecDeque<Instant>,
}
type Reply = (u16, Value);
const DENIED: Reply = (401, Value::Null);
fn issue_session(u: &mut User) -> (Key, Value) {
    let token = hex(&random());
    let key = digest(&token);
    let expires = now() + LOGIN_TTL;
    u.add_login(key, expires, Voice::Idle);
    (
        key,
        json!({"id":u.id,"name":u.display(),"token":token,"expires":expires}),
    )
}
fn payload(req: &mut Request) -> Option<Value> {
    if !matches!(req.body_length(), Some(1..=2048)) {
        return None;
    }
    let mut data = Vec::new();
    req.as_reader().read_to_end(&mut data).ok()?;
    serde_json::from_slice(&data).ok()
}
impl Api {
    fn manage(&mut self, db: &mut Db, id: u32, req: &mut Request) -> Result<Reply> {
        if !db.users.iter().any(|u| u.id == id && u.owner) {
            return Ok((403, Value::Null));
        }
        let Some(v) = payload(req) else {
            return Ok((400, Value::Null));
        };
        let conflict = (409, Value::Null);
        let invalid = (422, Value::Null);
        let Some(op) = v["action"].as_str() else {
            return Ok(invalid);
        };
        let policy = &self.directory.policy;
        if policy.name().is_empty() && !matches!(op, "status" | "configure") {
            return Ok(conflict);
        }
        match op {
            "status" => {
                let mut data = policy.status();
                data["packages"] = db.package_list()?;
                data["online"] = json!(self.online.len());
                data["channels"] = self.directory.list();
                data["users"]=json!(db.users.iter().map(|u|json!({"id":u.id,"name":u.display(),"owner":u.owner,"enabled":u.enabled,"online":self.online.contains_key(&u.id)})).collect::<Vec<_>>());
                return Ok((200, data));
            }
            "configure" => {
                if !policy.configure(&self.path, &v["config"], self.online.len())? {
                    return Ok(invalid);
                }
            }
            "package" => {
                let (Some(hours), Some(limit)) = (
                    v["hours"].as_u64(),
                    v["limit"].as_u64().and_then(|n| usize::try_from(n).ok()),
                ) else {
                    return Ok(invalid);
                };
                return Ok(match db.issue_package(hours, limit)? {
                    Some(reply) => (200, reply),
                    None => conflict,
                });
            }
            "revoke_package" => {
                let Some(key) = v["package"].as_str() else {
                    return Ok(invalid);
                };
                db.revoke_package(Some(key))?;
            }
            "invite" => return Ok((200, json!({"token":db.rotate(false)?}))),
            "revoke" => db.invalidate()?,
            "channel" => {
                let Some(i) = v["index"].as_u64().filter(|i| *i < 32) else {
                    return Ok(invalid);
                };
                let Some(c) = v.get("channel") else {
                    return Ok(invalid);
                };
                let seats = self
                    .grants
                    .0
                    .lock()
                    .unwrap()
                    .values()
                    .filter(|l| l.channel == i as usize)
                    .count();
                // Editing the permanent room must not evict existing calls.
                if (i == 0 && (c.is_null() || c["capacity"].as_u64().unwrap_or(0) < seats as u64))
                    || (i != 0 && seats != 0)
                {
                    return Ok(conflict);
                }
                if !self.directory.edit(&self.path, i as usize, c)? {
                    return Ok(invalid);
                }
            }
            "transfer" | "kick" | "ban" | "enable" => {
                let Some(idx) = db
                    .users
                    .iter()
                    .position(|u| Some(u.id as u64) == v["id"].as_u64() && !u.owner)
                else {
                    return Ok(conflict);
                };
                let target = db.users[idx].id;
                if op == "transfer" {
                    if !db.users[idx].enabled {
                        return Ok(conflict);
                    }
                    db.invalidate()?;
                    db.revoke_package(None)?;
                    for user in &mut db.users {
                        user.owner = user.id == target
                    }
                } else {
                    let u = &mut db.users[idx];
                    match op {
                        "ban" => u.enabled = false,
                        "enable" => u.enabled = true,
                        _ => (),
                    }
                    if op != "enable" {
                        u.revoke();
                        self.online.remove(&target);
                        self.grants.revoke(target);
                    }
                }
                db.save()?;
            }
            _ => return Ok(invalid),
        }
        Ok((200, json!({"ok":true})))
    }

    fn full(&self, id: u32) -> bool {
        !self.online.contains_key(&id) && self.online.len() >= self.directory.policy.max()
    }

    fn login(&mut self, req: &mut Request) -> Result<Reply> {
        let json_type = req.headers().iter().any(|h| {
            h.field.equiv("Content-Type")
                && h.value
                    .as_str()
                    .split(';')
                    .next()
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
        });
        if !json_type || !matches!(req.body_length(), Some(1..=2048)) {
            return Ok((400, Value::Null));
        }
        let mut body = Vec::new();
        req.as_reader().read_to_end(&mut body)?;
        let Ok(input) = serde_json::from_slice::<Login>(&body) else {
            return Ok((400, Value::Null));
        };
        if input.password.len() > 256 {
            return Ok(DENIED);
        }
        let start = Instant::now();
        let register = req.url() == "/v1/register";
        let attempts = if register {
            &mut self.registrations
        } else {
            &mut self.attempts
        };
        attempts.retain(|t| start.duration_since(*t) < Duration::from_secs(60));
        if attempts.len() >= 30 {
            return Ok((429, Value::Null));
        }
        attempts.push_back(start);
        if register {
            let invite = input.invite.as_deref().unwrap_or_default();
            if Db::open(&self.path)?.role(invite)?.is_none() {
                return Ok((403, Value::Null));
            }
            if !valid_name(&input.name) || !valid_password(&input.password) {
                return Ok((422, Value::Null));
            }
            if self.full(0) {
                return Ok((503, Value::Null));
            }
            let password = hash(&input.password)?;
            let mut db = Db::open(&self.path)?;
            let Some(owner) = db.role(invite)? else {
                return Ok((403, Value::Null));
            };
            if db.users.iter().any(|u| u.name == input.name) || db.display_taken(0, &input.name) {
                return Ok((409, Value::Null));
            }
            if db.users.len() >= 256 {
                return Ok((507, Value::Null));
            }
            let user = db.insert(input.name, password);
            user.owner = owner;
            if invite.len() == 65 {
                user.package = Some(digest(invite));
            }
            let id = user.id;
            let (token, reply) = issue_session(user);
            db.save()?;
            self.online
                .entry(id)
                .or_default()
                .insert(token, Instant::now());
            return Ok((200, reply));
        }
        if input.invite.is_some() {
            return Ok((400, Value::Null));
        }
        let expected = Db::open(&self.path)?
            .users
            .into_iter()
            .find(|u| u.name == input.name && u.enabled)
            .map(|u| u.password_hash);
        if !verify(expected.as_deref().unwrap_or(&self.dummy), &input.password) {
            return Ok(DENIED);
        }
        // Recheck after expensive hashing in case an administrator changed the record.
        let mut db = Db::open(&self.path)?;
        let Some(u) = db.users.iter_mut().find(|u| {
            u.name == input.name && u.enabled && Some(&u.password_hash) == expected.as_ref()
        }) else {
            return Ok(DENIED);
        };
        let id = u.id;
        if self.full(id) {
            return Ok((503, Value::Null));
        }
        let (token, reply) = issue_session(u);
        db.save()?;
        self.online
            .entry(id)
            .or_default()
            .insert(token, Instant::now());
        self.attempts.pop_back();
        Ok((200, reply))
    }
    fn handle(&mut self, req: &mut Request) -> Result<Reply> {
        self.online.retain(|id, devices| {
            devices.retain(|_, t| t.elapsed() < Duration::from_secs(75));
            !devices.is_empty() || self.directory.get(*id).is_some()
        });
        if req.method() == &Method::Post && req.url() == "/v1/check" {
            let Some(v) = payload(req) else {
                return Ok((400, Value::Null));
            };
            return Ok(
                match Db::open(&self.path)?.role(v["invite"].as_str().unwrap_or(""))? {
                    Some(owner) => (
                        200,
                        json!({"owner":owner,"name":self.directory.policy.name()}),
                    ),
                    None => (403, Value::Null),
                },
            );
        }
        if req.method() == &Method::Post && matches!(req.url(), "/v1/login" | "/v1/register") {
            return self.login(req);
        }
        let Some(token) = req
            .headers()
            .iter()
            .find(|h| h.field.equiv("Authorization"))
            .and_then(|h| h.value.as_str().strip_prefix("Bearer "))
            .filter(|v| v.len() == 64)
        else {
            return Ok(DENIED);
        };
        let token = digest(token);
        let mut db = Db::open(&self.path)?;
        let time = now();
        let Some((u, expires, voice)) = db.users.iter_mut().find_map(|u| {
            let login = u.login(&token, time)?;
            let state = (login.expires, login.voice);
            Some((u, state.0, state.1))
        }) else {
            return Ok(DENIED);
        };
        let id = u.id;
        let owner = u.owner;
        if !(req.method() == &Method::Post && req.url() == "/v1/logout") {
            if self.full(id) {
                return Ok((503, Value::Null));
            }
            self.online
                .entry(id)
                .or_default()
                .insert(token, Instant::now());
        }
        match (req.method(), req.url()) {
            (&Method::Post, "/v1/owner") => self.manage(&mut db, id, req),
            (&Method::Post, "/v1/me") => {
                let Some(value) = payload(req) else {
                    return Ok((400, Value::Null));
                };
                let Some(name) = value["display"]
                    .as_str()
                    .filter(|s| s.chars().count() <= 16 && valid_name(s))
                else {
                    return Ok((422, Value::Null));
                };
                if !db.rename(id, name)? {
                    return Ok((409, Value::Null));
                }
                self.directory
                    .renamed
                    .write()
                    .unwrap()
                    .insert(id, name.to_owned());
                Ok((200, json!({"id":id,"name":name})))
            }
            (&Method::Get, "/v1/me") => {
                Ok((200, json!({"id":id,"name":u.display(),"expires":expires})))
            }
            (&Method::Post, "/v1/logout") => {
                u.sessions.retain(|s| s.token != token);
                db.save()?;
                let mut grants = self.grants.0.lock().unwrap();
                if grants.get(&id).is_some_and(|l| l.token == token) {
                    grants.remove(&id);
                    self.grants.1.store(true, Ordering::Release);
                }
                if let Some(devices) = self.online.get_mut(&id) {
                    devices.remove(&token);
                    if devices.is_empty() && !grants.contains_key(&id) {
                        self.online.remove(&id);
                    }
                }
                Ok((200, json!({"ok":true})))
            }
            (&Method::Get, "/v1/channels") => {
                let mut list = self.directory.list();
                let joined = self.directory.get(id).map(|v| v.0);
                for (i, c) in list.as_array_mut().unwrap().iter_mut().enumerate() {
                    c["occupied_by_me"] = json!(joined == Some(i));
                    c["owner"] = json!(owner);
                    c["server_name"] = json!(self.directory.policy.name());
                    c["server_online"] = json!(self.online.len());
                    c["server_limit"] = json!(self.directory.policy.max())
                }
                Ok((200, list))
            }
            (&Method::Post, "/v1/voice") => {
                // An explicit tap may take over. Background retries (including
                // update recovery) must never displace another device.
                match req.body_length() {
                    None | Some(0) => {
                        // Older builds send identical empty POSTs for taps and
                        // retries. A terminal 409 stops their first stale retry.
                        if voice == Voice::Displaced {
                            u.sessions
                                .iter_mut()
                                .find(|s| s.token == token)
                                .unwrap()
                                .voice = Voice::Idle;
                            db.save()?;
                            return Ok((409, Value::Null));
                        }
                    }
                    Some(_) => {
                        let Some(resume) = payload(req).and_then(|v| v["resume"].as_bool()) else {
                            return Ok((400, Value::Null));
                        };
                        if resume && voice != Voice::Current {
                            return Ok((423, Value::Null));
                        }
                    }
                }
                let channel = match req.headers().iter().find(|h| h.field.equiv("X-Channel")) {
                    None => 0,
                    Some(h) => match h.value.as_str().parse::<usize>() {
                        Ok(n) => n,
                        Err(_) => return Ok((400, Value::Null)),
                    },
                };
                let config = self.directory.config.read().unwrap();
                let Some(c) = config.get(channel) else {
                    return Ok((404, Value::Null));
                };
                let mut grants = self.grants.0.lock().unwrap();
                let mut sizes = vec![0; config.len()];
                for (&other, l) in grants.iter() {
                    if other != id {
                        sizes[l.channel] += 1
                    }
                }
                if sizes[channel] >= c.capacity as u64 {
                    return Ok((409, Value::Null));
                }
                sizes[channel] += 1;
                let joining = grants.get(&id).is_none_or(|l| l.channel != channel);
                if !self.directory.policy.reserve_voice(&sizes, joining) {
                    return Ok((509, Value::Null));
                }
                // Persist ownership only on a handoff. Rejecting a full or
                // missing channel above leaves the existing grant untouched.
                if voice != Voice::Current {
                    for login in &mut u.sessions {
                        if login.token == token {
                            login.voice = Voice::Current;
                        } else if login.voice == Voice::Current {
                            login.voice = if grants.get(&id).is_some_and(|l| l.token == login.token)
                            {
                                Voice::Displaced
                            } else {
                                Voice::Idle
                            };
                        }
                    }
                    db.save()?;
                }
                let until = expires.min(time + VOICE_TTL);
                let key = random();
                grants.insert(
                    id,
                    Lease {
                        connected: false,
                        previous: self.directory.get(id).map(|v| v.1),
                        seen: Instant::now(),
                        token,
                        key,
                        until,
                        channel,
                    },
                );
                self.grants.1.store(true, Ordering::Release);
                Ok((
                    200,
                    json!({"id":id,"key":hex(&key),"expires":until,"protocol":"VSR1","names":db.users.iter().filter(|u|u.enabled && (u.id==id || self.directory.get(u.id).is_some_and(|v|v.0==channel))).map(|u|json!({"id":u.id,"name":u.display()})).collect::<Vec<_>>()}),
                ))
            }
            (&Method::Get, "/v1/users") => {
                let ch = self
                    .directory
                    .get(id)
                    .filter(|&(c, s)| self.grants.owns(id, c, s, &token))
                    .map(|p| p.0);
                Ok((
                    200,
                    json!(db
                        .users
                        .iter()
                        .filter(|u| u.enabled
                            && (u.id == id
                                || ch.is_some() && self.directory.get(u.id).map(|p| p.0) == ch))
                        .map(|u| json!({"id":u.id,"name":u.display()}))
                        .collect::<Vec<_>>()),
                ))
            }
            _ => Ok((404, Value::Null)),
        }
    }
}
pub fn start(
    path: &Path,
    port: u16,
    directory: crate::channels::Directory,
) -> Result<(Grants, u16)> {
    {
        let db = Db::open(path)?;
        if !db.managed() {
            db.invite(false)?;
        }
    }
    let http = Server::http((Ipv4Addr::LOCALHOST, port)).map_err(|e| e.to_string())?;
    let port = http.server_addr().to_ip().unwrap().port();
    let grants = Grants::default();
    let state = directory.clone();
    let mut api = Api {
        online: Default::default(),
        directory,
        path: path.into(),
        grants: grants.clone(),
        dummy: hash(&hex(&random()))?,
        attempts: VecDeque::new(),
        registrations: VecDeque::new(),
    };
    let watch = grants.clone();
    let dir = path.to_owned();
    thread::spawn(move || loop {
        thread::sleep(Duration::from_millis(250));
        watch.check(&dir, &state);
    });
    thread::spawn(move || {
        for mut req in http.incoming_requests() {
            let (code, data) = api.handle(&mut req).unwrap_or_else(|_| {
                eprintln!("account operation failed");
                (500, Value::Null)
            });
            let response = Response::from_string(data.to_string())
                .with_status_code(code)
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap());
            let _ = req.respond(response);
        }
    });
    Ok((grants, port))
}
