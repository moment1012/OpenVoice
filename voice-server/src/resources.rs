//! All rates in kbit/s, traffic in decimal bytes. Media workers never do disk I/O.
use crate::Result;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    name: String,
    resources: Limits,
}
#[derive(Deserialize, Serialize, Clone, Copy)]
#[serde(deny_unknown_fields)]
struct Limits {
    bandwidth_mbps: u64,
    monthly_traffic_gb: u64,
    max_online_users: usize,
}
fn parse(text: &str) -> Result<Config> {
    let config = toml::from_str::<Config>(text)?;
    let r = config.resources;
    if !(1..=1_000_000).contains(&r.bandwidth_mbps)
        || r.monthly_traffic_gb > 1_000_000_000
        || !(1..=256).contains(&r.max_online_users)
    {
        return Err(
            "invalid [resources]: bandwidth 1..1000000, traffic 0..1000000000, online 1..256"
                .into(),
        );
    }
    Ok(config)
}
pub fn setup(args: &[String]) -> Result<String> {
    let [bandwidth, traffic, online] = match args {
        [] => [10, 0, 8],
        [a, b, c] => [a.parse::<u64>()?, b.parse()?, c.parse()?],
        _ => return Err("expected Mbps GB USERS".into()),
    };
    let out=format!("[resources]\nbandwidth_mbps = {bandwidth}\nmonthly_traffic_gb = {traffic}\nmax_online_users = {online}\n");
    parse(&out)?;
    Ok(out)
}
// UTC civil month, including leap years.
fn month(seconds: u64) -> (u64, u64) {
    let (m, s, _) = calendar(seconds);
    (m, s)
}
pub fn calendar(seconds: u64) -> (u64, u64, u64) {
    let mut days = seconds / 86400;
    for year in 1970.. {
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let n = 365 + u64::from(leap);
        if days >= n {
            days -= n;
            continue;
        }
        for (i, n) in [
            31,
            28 + u64::from(leap),
            31,
            30,
            31,
            30,
            31,
            31,
            30,
            31,
            30,
            31,
        ]
        .into_iter()
        .enumerate()
        {
            if days < n {
                return (
                    year * 100 + i as u64 + 1,
                    (n - days) * 86400 - seconds % 86400,
                    year * 10000 + (i as u64 + 1) * 100 + days + 1,
                );
            }
            days -= n;
        }
    }
    unreachable!()
}
fn clock() -> (u64, u64) {
    month(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    )
}
fn read(path: &str) -> String {
    fs::read_to_string(path).unwrap_or_default()
}
#[derive(Default)]
struct Machine {
    cpu: u64,
    mem: u64,
    last: (u64, u64),
}
impl Machine {
    fn pressure(&mut self) -> u64 {
        let line = read("/proc/stat");
        let times: Vec<u64> = line
            .lines()
            .next()
            .unwrap_or("")
            .split_whitespace()
            .skip(1)
            .take(8)
            .filter_map(|s| s.parse().ok())
            .collect();
        let mut pct = 0;
        if times.len() >= 5 {
            let current = (times.iter().sum::<u64>(), times[3] + times[4]);
            let (total, idle) = std::mem::replace(&mut self.last, current);
            if total > 0 && current.0 > total {
                pct = 100u64
                    .saturating_sub(current.1.saturating_sub(idle) * 100 / (current.0 - total))
            }
        }
        self.cpu = pct;
        pct = 0;
        let mem = read("/proc/meminfo");
        let value = |k: &str| {
            mem.lines()
                .find_map(|s| {
                    s.strip_prefix(k)?
                        .split_whitespace()
                        .next()?
                        .parse::<u64>()
                        .ok()
                })
                .unwrap_or_default()
        };
        let total = value("MemTotal:");
        if let Some(free) = (value("MemAvailable:") * 100).checked_div(total) {
            pct = pct.max(100u64.saturating_sub(free))
        }
        if let (Ok(limit), Ok(used)) = (
            read("/sys/fs/cgroup/memory.max").trim().parse::<u64>(),
            read("/sys/fs/cgroup/memory.current").trim().parse::<u64>(),
        ) {
            pct = pct.max(used.saturating_mul(100) / limit.max(1));
        }
        self.mem = pct;
        self.cpu.max(pct)
    }
}
#[derive(Default)]
struct Load {
    voice: u64,
    measured_voice: u64,
    viewers: u64,
    hosts: u64,
    pressure: u64,
    recovery: u8,
    exhausted: bool,
}
impl Load {
    fn update(&mut self, pct: u64) {
        let level = match pct {
            96.. => 3,
            90.. => 2,
            80.. => 1,
            _ => 0,
        };
        if level >= self.pressure {
            self.pressure = level;
            self.recovery = 0
        } else if pct + 5 < [0, 80, 90, 96][self.pressure as usize] {
            self.recovery += 1;
            if self.recovery >= 15 {
                self.pressure -= 1;
                self.recovery = 0
            }
        } else {
            self.recovery = 0
        }
    }
    fn free(&self, budget: u64) -> u64 {
        budget.saturating_sub(self.voice.max(self.measured_voice))
            * [100, 75, 45, 20][self.pressure as usize]
            / 100
    }
}
pub struct Policy {
    config: Mutex<Config>,
    used: AtomicU64,
    cpu: AtomicU64,
    mem: AtomicU64,
    budget: AtomicU64,
    load: Mutex<Load>,
    pub other: AtomicU64,
    pub shared: AtomicU64,
}
fn budget(l: Limits, used: u64, left: u64) -> u64 {
    let max = l.bandwidth_mbps * 900;
    if l.monthly_traffic_gb == 0 {
        return max;
    }
    // Permit bursts, but progressively throttle when remaining traffic is scarce.
    let remaining = (l.monthly_traffic_gb * 1_000_000_000).saturating_sub(used);
    max.min(remaining / left.max(1) * 8 / 125)
}
impl Policy {
    pub fn open(path: &Path, required: bool) -> Result<Arc<Self>> {
        let file = path.join("config.toml");
        let config = if required || file.exists() {
            parse(&fs::read_to_string(file)?)?
        } else {
            Config {
                name: String::new(),
                resources: Limits {
                    bandwidth_mbps: 1000,
                    monthly_traffic_gb: 0,
                    max_online_users: 256,
                },
            }
        };
        let limits = config.resources;
        let file = path.join("traffic.json");
        let (mut period, left) = clock();
        let mut used = 0;
        if file.exists() {
            let (m, n): (u64, u64) = serde_json::from_slice(&fs::read(&file)?)?;
            if m == period {
                used = n
            }
        }
        let rate = budget(limits, used, left);
        let p = Arc::new(Self {
            config: Mutex::new(config),
            used: used.into(),
            cpu: 0.into(),
            mem: 0.into(),
            budget: AtomicU64::new(rate),
            load: Default::default(),
            other: 0.into(),
            shared: 0.into(),
        });
        if !required {
            return Ok(p);
        }
        let worker = p.clone();
        std::thread::spawn(move || {
            let mut machine = Machine::default();
            let mut last = Instant::now();
            let mut saved = (period, used);
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let (m, left) = clock();
                if period != m {
                    period = m;
                    used = 0
                }
                let other = worker.other.swap(0, Relaxed);
                used = used
                    .saturating_add(other)
                    .saturating_add(worker.shared.swap(0, Relaxed));
                let measured = (other as f64 / 125. / last.elapsed().as_secs_f64()) as u64;
                last = Instant::now();
                let pct = machine.pressure();
                worker.used.store(used, Relaxed);
                worker.cpu.store(machine.cpu, Relaxed);
                worker.mem.store(machine.mem, Relaxed);
                let config = worker.config.lock().unwrap();
                let rate = budget(config.resources, used, left);
                worker.budget.store(rate, Relaxed);
                drop(config);
                {
                    let mut l = worker.load.lock().unwrap();
                    l.measured_voice = (l.measured_voice * 3 + measured) / 4;
                    l.update(pct);
                }
                if saved != (period, used) {
                    let tmp = file.with_extension("tmp");
                    if let Err(e) = fs::write(&tmp, format!("[{period},{used}]\n"))
                        .and_then(|_| fs::rename(tmp, &file))
                    {
                        eprintln!("traffic checkpoint failed: {e}");
                        worker.load.lock().unwrap().exhausted = true;
                    } else {
                        saved = (period, used);
                        worker.load.lock().unwrap().exhausted = false;
                    }
                }
            }
        });
        Ok(p)
    }
    pub fn name(&self) -> String {
        self.config.lock().unwrap().name.clone()
    }
    pub fn status(&self) -> serde_json::Value {
        let c = self.config.lock().unwrap();
        let l = self.load.lock().unwrap();
        serde_json::json!({"name":c.name,"resources":c.resources,"used":self.used.load(Relaxed),"cpu":self.cpu.load(Relaxed),"memory":self.mem.load(Relaxed),"shares":l.hosts,"viewers":l.viewers})
    }
    pub fn configure(&self, path: &Path, v: &serde_json::Value, online: usize) -> Result<bool> {
        let Ok(next) = serde_json::from_value::<Config>(v.clone()) else {
            return Ok(false);
        };
        let n = &next.name;
        if n.trim() != n
            || n.is_empty()
            || n.chars().count() > 24
            || n.chars().any(char::is_control)
            || next.resources.max_online_users < online
        {
            return Ok(false);
        }
        let r = next.resources;
        let Ok(text) = setup(&[
            r.bandwidth_mbps.to_string(),
            r.monthly_traffic_gb.to_string(),
            r.max_online_users.to_string(),
        ]) else {
            return Ok(false);
        };
        let text = format!("name = {}\n{text}", serde_json::to_string(n)?);
        toml::from_str::<Config>(&text)?;
        let tmp = path.join("config.tmp");
        fs::write(&tmp, text)?;
        fs::rename(tmp, path.join("config.toml"))?;
        let mut c = self.config.lock().unwrap();
        *c = next;
        self.budget
            .store(budget(r, self.used.load(Relaxed), clock().1), Relaxed);
        Ok(true)
    }
    pub fn max(&self) -> usize {
        self.config.lock().unwrap().resources.max_online_users
    }
    pub fn reserve_voice(&self, counts: &[u64], join: bool) -> bool {
        let mut l = self.load.lock().unwrap();
        let cost = counts
            .iter()
            .map(|&n| n * n.saturating_sub(1) * 57)
            .sum::<u64>();
        if join
            && (l.exhausted
                || l.pressure >= 3
                || self.budget.load(Relaxed) <= cost.max(l.measured_voice))
        {
            return false;
        }
        l.voice = cost;
        true
    }
    pub fn admit(self: &Arc<Self>, host: bool) -> Option<Seat> {
        let mut l = self.load.lock().unwrap();
        let free = l.free(self.budget.load(Relaxed));
        let needed = if host {
            l.viewers * 1200 + 600
        } else {
            (l.viewers + 1) * 1200
        };
        if l.exhausted || l.pressure >= 2 || free < needed {
            return None;
        }
        if host {
            l.hosts += 1
        } else {
            l.viewers += 1
        }
        Some(Seat(self.clone(), host))
    }
    pub fn allowance(&self) -> u64 {
        let l = self.load.lock().unwrap();
        l.free(self.budget.load(Relaxed)) / l.viewers.max(1)
    }
}
pub struct Seat(Arc<Policy>, bool);
impl Drop for Seat {
    fn drop(&mut self) {
        let mut l = self.0.load.lock().unwrap();
        if self.1 {
            l.hosts -= 1
        } else {
            l.viewers -= 1
        }
    }
}
#[derive(Default)]
pub struct Target {
    rate: u16,
    profile: [u8; 2],
    since: Option<Instant>,
}
impl Target {
    pub fn choose(&mut self, want: [u8; 2], available: u64, now: Instant) -> (u16, [u8; 2]) {
        let rate = (available.saturating_sub(240) * 75 / 100)
            .clamp(400, u64::from(voice_server::screen::MAX_VIDEO_KBPS)) as u16;
        let mut q = want;
        if rate < 4200 {
            q[1] = 30
        }
        if rate < 2300 {
            q[0] = 72
        }
        if self.rate == 0 || rate < self.rate.saturating_sub(self.rate / 20) || q < self.profile {
            self.since = None;
            self.rate = rate;
            self.profile = q;
        } else if rate > self.rate + self.rate / 10 || q > self.profile {
            if now.duration_since(*self.since.get_or_insert(now)) >= Duration::from_secs(15) {
                self.rate = rate;
                self.profile = q;
                self.since = None
            }
        } else {
            self.since = None
        }
        (self.rate, self.profile)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn policy() -> Arc<Policy> {
        Arc::new(Policy {
            config: Mutex::new(Config {
                name: String::new(),
                resources: Limits {
                    bandwidth_mbps: 10,
                    monthly_traffic_gb: 0,
                    max_online_users: 4,
                },
            }),
            used: 0.into(),
            cpu: 0.into(),
            mem: 0.into(),
            budget: 9000.into(),
            load: Default::default(),
            other: 0.into(),
            shared: 0.into(),
        })
    }
    #[test]
    fn calendar() {
        assert_eq!(month(0), (197001, 31 * 86400));
        assert_eq!(month(1706745600), (202402, 29 * 86400));
        assert_eq!(month(1709251199), (202402, 1));
        assert_eq!(month(1709251200), (202403, 31 * 86400));
    }
    #[test]
    fn settings() {
        let text = setup(&["10".into(), "0".into(), "4".into()]).unwrap();
        assert_eq!(parse(&text).unwrap().resources.max_online_users, 4);
        assert!(parse(&text.replace("= 4", "= 0")).is_err());
        assert!(parse(&text.replace("= 10", "= 0")).is_err());
        assert!(parse(&(text + "unexpected=1")).is_err());
    }
    #[test]
    fn fair_share() {
        let p = policy();
        assert!(!p.reserve_voice(&[14], true));
        assert!(p.reserve_voice(&[7, 7], true));
        let free = 9000 - 84 * 57;
        let _a = p.admit(true).unwrap();
        let _b = p.admit(false).unwrap();
        let c = p.admit(false).unwrap();
        assert_eq!(p.allowance(), free / 2);
        drop(c);
        assert_eq!(p.allowance(), free);
        p.budget.store(0, Relaxed);
        assert!(p.admit(false).is_none());
        assert!(!p.reserve_voice(&[7, 8], true));
        assert!(p.reserve_voice(&[7, 7], false));
    }
    #[test]
    fn hysteresis() {
        let mut t = Target::default();
        let now = Instant::now();
        let want = [108, 60];
        assert_eq!(t.choose(want, 80000, now), (20000, want));
        assert_eq!(t.choose(want, 18000, now), (13320, want));
        assert_eq!(t.choose(want, 5000, now).1, [108, 30]);
        assert_eq!(t.choose(want, 2500, now).1, [72, 30]);
        assert_eq!(t.choose(want, 18000, now).1, [72, 30]);
        assert_eq!(
            t.choose(want, 18000, now + Duration::from_secs(14)).1,
            [72, 30]
        );
        assert_eq!(t.choose(want, 18000, now + Duration::from_secs(15)).1, want);
        let mut l = Load::default();
        l.update(99);
        for _ in 0..14 {
            l.update(30)
        }
        assert_eq!(l.pressure, 3);
        l.update(20);
        assert_eq!(l.pressure, 2);
    }
    #[test]
    fn monthly() {
        let mut l = policy().config.lock().unwrap().resources;
        assert_eq!(budget(l, u64::MAX, 1000), 9000);
        l.monthly_traffic_gb = 1;
        assert_eq!(budget(l, 1_000_000_000, 1000), 0);
        assert_eq!(budget(l, 900_000_000, 1000), 6400);
    }
}
