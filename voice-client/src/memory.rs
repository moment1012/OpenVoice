//! Diagnostic build only. Never record arbitrary text, device IDs, or audio.
//! Startup checkpoints also collect DLL basenames. The writer owns all disk I/O.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    fs::File,
    io::{self, Write},
    sync::{
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc, OnceLock,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
struct Count;
#[global_allocator]
static GLOBAL: Count = Count;
static HEAP: AtomicUsize = AtomicUsize::new(0);
// Delegate every allocation to the system unchanged, including in-place reallocations.
unsafe impl GlobalAlloc for Count {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = System.alloc(l);
        if !p.is_null() {
            HEAP.fetch_add(l.size(), Relaxed);
        }
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let p = System.alloc_zeroed(l);
        if !p.is_null() {
            HEAP.fetch_add(l.size(), Relaxed);
        }
        p
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        let p = System.realloc(p, l, n);
        if !p.is_null() {
            HEAP.fetch_add(n.wrapping_sub(l.size()), Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        HEAP.fetch_sub(l.size(), Relaxed);
        System.dealloc(p, l)
    }
}
pub static MODELS: AtomicUsize = AtomicUsize::new(0);
pub static DEVICES: AtomicUsize = AtomicUsize::new(0);
pub static PATHS: AtomicUsize = AtomicUsize::new(0);
pub static LIVE: AtomicUsize = AtomicUsize::new(0);
pub struct Active(&'static AtomicUsize);
impl Active {
    pub fn new(n: &'static AtomicUsize) -> Self {
        n.fetch_add(1, Relaxed);
        Self(n)
    }
}
impl Drop for Active {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}
#[derive(Default, Clone)]
struct Process {
    ws: usize,
    private_ws: Option<usize>,
    commit: usize,
    handles: u32,
}
#[cfg(windows)]
fn process() -> Option<Process> {
    use windows_sys::Win32::System::{ProcessStatus::*, Threading::*};
    unsafe {
        let h = GetCurrentProcess();
        let mut handles = 0;
        GetProcessHandleCount(h, &mut handles);
        let mut p = PROCESS_MEMORY_COUNTERS_EX2 {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
            ..Default::default()
        };
        if K32GetProcessMemoryInfo(h, std::ptr::from_mut(&mut p).cast(), p.cb) != 0 {
            return Some(Process {
                ws: p.WorkingSetSize,
                private_ws: (p.PrivateWorkingSetSize > 0).then_some(p.PrivateWorkingSetSize),
                commit: p.PrivateUsage,
                handles,
            });
        }
        let mut p = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        (K32GetProcessMemoryInfo(h, std::ptr::from_mut(&mut p).cast(), p.cb) != 0).then_some(
            Process {
                ws: p.WorkingSetSize,
                private_ws: None,
                commit: p.PrivateUsage,
                handles,
            },
        )
    }
}
#[cfg(windows)]
fn resident() -> Option<usize> {
    use windows_sys::Win32::System::{ProcessStatus::*, Threading::GetCurrentProcess};
    // x64 Windows base pages. Query addresses without touching the model.
    const PAGE: usize = 4096;
    let (p, len) = voice_client::model_mapping();
    let mut addr = p as usize & !(PAGE - 1);
    let end = p as usize + len;
    let mut bytes = 0;
    let mut pages = [PSAPI_WORKING_SET_EX_INFORMATION::default(); 128];
    while addr < end {
        let count = pages.len().min((end - addr).div_ceil(PAGE));
        let batch = &mut pages[..count];
        for page in batch.iter_mut() {
            page.VirtualAddress = addr as _;
            addr += PAGE;
        }
        unsafe {
            if K32QueryWorkingSetEx(
                GetCurrentProcess(),
                batch.as_mut_ptr().cast(),
                std::mem::size_of_val(batch) as u32,
            ) == 0
            {
                return None;
            }
            bytes += batch
                .iter()
                .filter(|p| p.VirtualAttributes.Flags & 1 != 0)
                .count()
                * PAGE;
        }
    }
    Some(bytes)
}
#[cfg(not(windows))]
fn process() -> Option<Process> {
    None
}
#[cfg(not(windows))]
fn resident() -> Option<usize> {
    None
}
type Modules = std::collections::BTreeSet<String>;

#[cfg(windows)]
fn modules() -> Option<Modules> {
    use windows_sys::Win32::System::{ProcessStatus::*, Threading::GetCurrentProcess};
    unsafe {
        let h = GetCurrentProcess();
        let mut handles = [std::ptr::null_mut(); 1024];
        let capacity = size_of_val(&handles) as u32;
        let mut needed = 0;
        if K32EnumProcessModules(h, handles.as_mut_ptr(), capacity, &mut needed) == 0
            || needed > capacity
        {
            return None;
        }
        let mut names = Modules::new();
        for &module in &handles[..needed as usize / size_of::<usize>()] {
            let mut buf = [0u16; 260];
            let n = K32GetModuleBaseNameW(h, module, buf.as_mut_ptr(), buf.len() as u32) as usize;
            if n == 0 || n >= buf.len() {
                continue;
            }
            let name = String::from_utf16_lossy(&buf[..n]).to_ascii_lowercase();
            if name.ends_with(".dll") && !name.contains(['/', '\\']) {
                names.insert(name.replace(char::is_whitespace, "_"));
            }
        }
        Some(names)
    }
}
#[cfg(not(windows))]
fn modules() -> Option<Modules> {
    Some(Modules::new())
}

// Only low-frequency startup checkpoints enumerate modules, never audio callbacks.
pub fn stage(event: &'static str) {
    if let Some((start, tx)) = LOG.get() {
        let mut s = sample(*start, event);
        s.modules = Some(modules());
        if tx.try_send(Some(s)).is_err() {
            DROPPED.fetch_add(1, Relaxed);
        }
    }
}
#[derive(Default)]
struct Stages {
    previous: Option<Process>,
    modules: Modules,
}
impl Stages {
    fn note(&mut self, s: &Sample) -> String {
        let Some(snapshot) = &s.modules else {
            return String::new();
        };
        let delta = |a: Option<usize>, b: Option<usize>| match (a, b) {
            (Some(a), Some(b)) => format!("{:+.2}", (b as f64 - a as f64) / 1048576.),
            _ => "-".to_owned(),
        };
        let old = self.previous.as_ref();
        let new = s.proc.as_ref();
        let ws = delta(
            old.and_then(|p| p.private_ws),
            new.and_then(|p| p.private_ws),
        );
        let commit = delta(old.map(|p| p.commit), new.map(|p| p.commit));
        self.previous = s.proc.clone();
        let dll = match snapshot {
            None => "unavailable".to_owned(),
            Some(names) => {
                let added = names
                    .difference(&self.modules)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" ");
                self.modules.clone_from(names);
                if added.is_empty() {
                    "-".to_owned()
                } else {
                    added
                }
            }
        };
        format!(
            "# stage {} {} deltaPrivateWS={ws} deltaCommit={commit} addedDLL={dll}\r\n",
            s.ms, s.event
        )
    }
}
struct Sample {
    modules: Option<Option<Modules>>,
    ms: u128,
    event: &'static str,
    proc: Option<Process>,
    heap: usize,
    counts: [usize; 4],
    state: usize,
}
static PRIVATE_WS: AtomicUsize = AtomicUsize::new(0);
pub fn title() -> Option<String> {
    let ws = PRIVATE_WS.swap(0, Relaxed);
    (ws != 0).then(|| {
        format!(
            "V3 · 私有工作集 {:.1} MiB · Rust 堆 {:.1} MiB",
            ws as f64 / 1048576.,
            HEAP.load(Relaxed) as f64 / 1048576.
        )
    })
}
static STATE: AtomicUsize = AtomicUsize::new(0);
static DROPPED: AtomicUsize = AtomicUsize::new(0);
static LOG: OnceLock<(Instant, mpsc::SyncSender<Option<Sample>>)> = OnceLock::new();
pub fn state(online: bool, muted: bool, monitor: bool, echo: bool, screen: bool) {
    let bits = online as usize
        | (muted as usize) << 1
        | (monitor as usize) << 2
        | (echo as usize) << 3
        | (screen as usize) << 4;
    if bits != STATE.swap(bits, Relaxed) {
        mark("controls");
    }
}
fn sample(start: Instant, event: &'static str) -> Sample {
    Sample {
        modules: None,
        ms: start.elapsed().as_millis(),
        event,
        proc: process(),
        heap: HEAP.load(Relaxed),
        counts: [&MODELS, &DEVICES, &PATHS, &LIVE].map(|n| n.load(Relaxed)),
        state: STATE.load(Relaxed),
    }
}
pub fn mark(event: &'static str) {
    if let Some((start, tx)) = LOG.get() {
        if tx.try_send(Some(sample(*start, event))).is_err() {
            DROPPED.fetch_add(1, Relaxed);
        }
    }
}
fn mib(bytes: Option<usize>) -> String {
    bytes.map_or_else(|| "-".into(), |v| format!("{:.2}", v as f64 / 1048576.))
}
fn line(s: Sample, model: Option<usize>) -> String {
    let p = s.proc.as_ref();
    let [models, devices, paths, live] = s.counts;
    let [online, mute, listen, echo, screen] = [0, 1, 2, 3, 4].map(|b| (s.state >> b) & 1);
    format!("{} {} {} {} {} {} {} {} {models} {devices} {paths} {live} {online} {mute} {listen} {echo} {screen} {}\r\n",s.ms,s.event,mib(p.map(|p|p.ws)),mib(p.and_then(|p|p.private_ws)),mib(p.map(|p|p.commit)),mib(Some(s.heap)),mib(model),p.map_or(0,|p|p.handles),DROPPED.load(Relaxed))
}
fn write_log(mut file: File, rx: mpsc::Receiver<Option<Sample>>, start: Instant) -> io::Result<()> {
    let mut next = Instant::now() + Duration::from_secs(2);
    let mut stages = Stages::default();
    let mut total = 0;
    loop {
        let (snap, pages) = match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(Some(s)) => (s, None),
            Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                next = Instant::now() + Duration::from_secs(2);
                (sample(start, "sample"), resident())
            }
        };
        if snap.event == "sample" {
            if let Some(p) = &snap.proc {
                PRIVATE_WS.store(p.private_ws.unwrap_or_default(), Relaxed);
            }
        }
        let note = stages.note(&snap);
        let row = line(snap, pages) + &note;
        file.write_all(row.as_bytes())?;
        total += row.len();
        if total >= 2 * 1024 * 1024 {
            file.write_all(b"# size limit reached\r\n")?;
            break;
        }
    }
    file.flush()
}
pub fn start() -> io::Result<thread::JoinHandle<io::Result<()>>> {
    #[cfg(windows)]
    let path = crate::image::Image::open()?.path;
    #[cfg(not(windows))]
    let path = std::env::current_exe()?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let path = path.with_file_name(format!("memory-v3-{now}.txt"));
    start_at(path)
}
fn start_at(path: std::path::PathBuf) -> io::Result<thread::JoinHandle<io::Result<()>>> {
    let mut file = File::create_new(path)?;
    write!(file,"# {} {} memory diagnostic V3 | MiB | - unavailable or not sampled | columns overlap, do not sum\r\nms event WS privateWS privateCommit rustHeap modelWS handles models loopbacks echoPaths liveSockets online muted monitor echoSetting screen dropped\r\n",env!("CARGO_PKG_NAME"),env!("CARGO_PKG_VERSION"))?;
    let (tx, rx) = mpsc::sync_channel(64);
    let start = Instant::now();
    let worker = thread::Builder::new()
        .name("memory-report".into())
        .spawn(move || write_log(file, rx, start))?;
    LOG.set((start, tx))
        .map_err(|_| io::Error::other("already started"))?;
    stage("startup");
    Ok(worker)
}
pub fn finish(worker: thread::JoinHandle<io::Result<()>>) -> io::Result<()> {
    mark("exit");
    if let Some((_, tx)) = LOG.get() {
        let _ = tx.send(None);
    }
    worker
        .join()
        .map_err(|_| io::Error::other("diagnostic writer"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn snapshot_format() {
        let row = line(
            Sample {
                modules: None,
                ms: 101,
                event: "test",
                proc: Some(Process {
                    ws: 3145728,
                    private_ws: None,
                    commit: 4194304,
                    handles: 112,
                }),
                heap: 524288,
                counts: [1, 2, 3, 1],
                state: 13,
            },
            Some(1048576),
        );
        assert_eq!(
            row.trim(),
            "101 test 3.00 - 4.00 0.50 1.00 112 1 2 3 1 1 0 1 1 0 0"
        );
    }
    #[test]
    fn stage_deltas() {
        let mut stages = Stages::default();
        let mut s = sample(Instant::now(), "check");
        s.proc = Some(Process {
            private_ws: Some(2097152),
            commit: 1048576,
            ..Default::default()
        });
        s.modules = Some(Some(Modules::from(["a.dll".into()])));
        assert!(stages.note(&s).contains("addedDLL=a.dll"));
        s.modules = None;
        assert_eq!(stages.note(&s), "");
        s.proc = Some(Process {
            private_ws: Some(1048576),
            commit: 3145728,
            ..Default::default()
        });
        s.modules = Some(Some(Modules::from(["a.dll".into(), "b.dll".into()])));
        assert!(stages
            .note(&s)
            .contains("deltaPrivateWS=-1.00 deltaCommit=+2.00 addedDLL=b.dll"));
    }
    #[test]
    fn smoke() {
        let path = std::env::temp_dir().join(format!("voice-mem-test-{}.txt", std::process::id()));
        let worker = start_at(path.clone()).unwrap();
        let active = Active::new(&MODELS);
        state(true, false, false, true, false);
        mark("b4_ready");
        thread::sleep(Duration::from_millis(2200));
        drop(active);
        mark("b4_released");
        finish(worker).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let header = format!(
            "# {} {} memory diagnostic V3 ",
            env!("CARGO_PKG_NAME"),
            env!("CARGO_PKG_VERSION")
        );
        assert!(text.starts_with(&header), "{header}");
        assert!(text.contains(" sample "));
        assert!(text.contains(" b4_released "));
        assert!(text.lines().last().unwrap().contains(" exit "));
        assert!(text.contains("startup deltaPrivateWS=-"));
        for row in text.lines().skip(2).filter(|s| !s.starts_with('#')) {
            assert_eq!(row.split_whitespace().count(), 18);
        }
        let _ = title();
        let _ = start;
        std::fs::remove_file(path).unwrap();
    }
}
