mod codec;
#[derive(Clone, Copy, PartialEq)]
struct Profile {
    width: u32,
    height: u32,
    fps: u32,
}
impl Profile {
    fn parse(data: &[u8]) -> Outcome<Self> {
        match data {
            [h @ (72 | 108), f @ (30 | 60)] => {
                let height = *h as u32 * 10;
                Ok(Self {
                    width: height * 16 / 9,
                    height,
                    fps: *f as u32,
                })
            }
            _ => Err("共享参数无效".into()),
        }
    }
    fn period(self) -> i64 {
        (10_000_000 + self.fps as i64 / 2) / self.fps as i64
    }
}
mod fit;
mod net;
mod window;

mod timing;
mod worker;
pub use worker::run as run_worker;
mod remote;
pub use remote::Remote;
const ALLOW_WATCH: bool = true;
fn worker_mark(_event: &'static str) {}
fn worker_command() -> std::io::Result<std::process::Command> {
    let mut c = std::process::Command::new(std::env::current_exe()?);
    c.arg("--screen-worker");
    Ok(c)
}
use std::{mem::ManuallyDrop as MD, time::Duration};
use windows::{
    Graphics::{
        Capture::*,
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Foundation::*,
        Graphics::{
            Direct3D::*,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
        Media::MediaFoundation::*,
        System::{
            Com::*,
            Performance::*,
            WinRT::{Direct3D11::*, *},
        },
    },
};
use windows_core::{Result, *};
mod gpu;
mod media_api;
mod sound;
pub use sound::VOLUME;

unsafe fn now() -> i64 {
    let (mut q, mut f) = (0, 0);
    QueryPerformanceFrequency(&mut f).unwrap();
    QueryPerformanceCounter(&mut q).unwrap();
    (q as i128 * 10_000_000 / f as i128) as i64
}
use crate::api::{Account, ScreenSocket};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
        Arc, Mutex,
    },
    thread,
};
type Outcome<T> = std::result::Result<T, String>;
pub struct Picker {
    _picker: GraphicsCapturePicker,
    op: windows_future::IAsyncOperation<GraphicsCaptureItem>,
}
impl Picker {
    pub unsafe fn open(owner: windows_sys::Win32::Foundation::HWND) -> Result<Self> {
        let picker = GraphicsCapturePicker::new()?;
        picker
            .cast::<windows::Win32::UI::Shell::IInitializeWithWindow>()?
            .Initialize(HWND(owner))?;
        let op = picker.PickSingleItemAsync()?;
        Ok(Self {
            _picker: picker,
            op,
        })
    }
    pub fn poll(&self) -> Option<Result<Option<GraphicsCaptureItem>>> {
        use windows_future::AsyncStatus;
        match self.op.Status() {
            Ok(AsyncStatus::Started) => None,
            Ok(AsyncStatus::Canceled) => Some(Ok(None)),
            Err(e) => Some(Err(e)),
            _ => Some(match self.op.GetResults() {
                Ok(i) => Ok(Some(i)),
                Err(e) if e.code() == Error::empty().code() => Ok(None),
                Err(e) => Err(e),
            }),
        }
    }
}
impl Drop for Picker {
    fn drop(&mut self) {
        if self.op.Status().ok() == Some(windows_future::AsyncStatus::Started) {
            let _ = self.op.Cancel();
        }
    }
}
// A separate read-only connection works even when no one is watching.
pub fn presence(account: Account) -> Receiver<u32> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || loop {
        if let Ok(ws) = account.screen() {
            if ws.send(b"LIVE").is_ok() {
                #[cfg(feature = "memory-diag")]
                let _active = crate::memory::Active::new(&crate::memory::LIVE);
                #[cfg(feature = "memory-diag")]
                crate::memory::mark("presence_connected");

                while let Ok(data) = ws.receive() {
                    let Ok(bytes) = data.try_into() else { break };
                    if tx.send(u32::from_le_bytes(bytes)).is_err() {
                        return;
                    }
                }
            }
        }
        if tx.send(0).is_err() {
            return;
        }
        thread::sleep(Duration::from_secs(4));
    });
    rx
}
pub struct Share {
    pub publish: bool,
    pub status: Receiver<String>,
    pub done: Receiver<Outcome<()>>,
    state: Arc<Session>,
}
struct Source {
    item: GraphicsCaptureItem,
    closed: Arc<AtomicBool>,
    token: i64,
}
impl Source {
    fn new(item: GraphicsCaptureItem) -> Result<Self> {
        let closed = Arc::new(AtomicBool::new(false));
        let signal = closed.clone();
        let token = item.Closed(&windows::Foundation::TypedEventHandler::new(move |_, _| {
            signal.store(true, Ordering::Release);
            Ok(())
        }))?;
        Ok(Self {
            item,
            closed,
            token,
        })
    }
}
impl Drop for Source {
    fn drop(&mut self) {
        let _ = self.item.RemoveClosed(self.token);
    }
}
#[derive(Default)]
struct Session {
    paused: AtomicBool,
    stop: AtomicBool,
    peers: Mutex<Vec<u32>>,
    source: Mutex<Option<Arc<Source>>>,
    host: u32,
}
#[derive(Default)]
struct State {
    session: Arc<Session>,
    network: AtomicBool,
    stop: AtomicBool,
    received: std::sync::atomic::AtomicU32,
    lost: std::sync::atomic::AtomicU32,
    missed: std::sync::atomic::AtomicU32,
}
impl Drop for Share {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::Release)
    }
}
impl Share {
    pub fn switch(&self, item: GraphicsCaptureItem) -> Result<()> {
        *self.state.source.lock().unwrap() = Some(Arc::new(Source::new(item)?));
        Ok(())
    }
    pub fn pause(&self) {
        self.state.paused.store(true, Ordering::Release);
    }
    pub fn resume(&self) {
        self.state.paused.store(false, Ordering::Release);
    }
    pub fn stop(mut self) -> Receiver<Outcome<()>> {
        std::mem::replace(&mut self.done, mpsc::channel().1)
    }
    pub fn roster(&self, peers: Vec<u32>) {
        *self.state.peers.lock().unwrap() = peers;
    }
    pub fn start(
        a: Account,
        source: Option<GraphicsCaptureItem>,
        peers: Vec<u32>,
        host: u32,
    ) -> Self {
        let publish = source.is_some();
        let (tx, done) = mpsc::channel();
        let (info, status) = mpsc::channel();
        let state = Arc::new(Session {
            host,
            ..Default::default()
        });
        let share = Self {
            publish,
            status,
            done,
            state: state.clone(),
        };
        share.roster(peers);
        // Ask from the UI thread only after the broadcaster confirmed the source.
        let access = source.as_ref().and_then(|_| {
            GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless).ok()
        });
        thread::spawn(move || {
            if let Some(op) = access {
                // Never stall the UI or announce a broadcast while consent is pending.
                if unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok() {
                    while op.Status().ok() == Some(windows_future::AsyncStatus::Started) {
                        if state.stop.load(Ordering::Acquire) {
                            let _ = op.Cancel();
                            break;
                        }
                        thread::sleep(Duration::from_millis(50));
                    }
                    let _ = op.GetResults();
                    drop(op);
                    unsafe { RoUninitialize() };
                }
            }
            if state.stop.load(Ordering::Acquire) {
                return;
            }
            let result = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }
                .map_err(|e| e.to_string())
                .and_then(|_| {
                    let result = run(a, source, state, info);
                    unsafe { RoUninitialize() };
                    result
                });
            let _ = tx.send(result);
        });
        share
    }
}
fn run(
    account: Account,
    source: Option<GraphicsCaptureItem>,
    session: Arc<Session>,
    info: mpsc::Sender<String>,
) -> Outcome<()> {
    let publish = source.is_some();
    if let Some(item) = source {
        let mut current = session.source.lock().unwrap();
        if current.is_none() {
            *current = Some(Arc::new(Source::new(item).map_err(|e| e.to_string())?));
        }
    }
    let mut retries = 0;
    let mut viewer = None;
    loop {
        while session.paused.load(Ordering::Acquire) {
            if session.stop.load(Ordering::Acquire)
                || viewer
                    .as_ref()
                    .is_some_and(|v: &window::Viewer| !v.visible())
            {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
        }
        let state = Arc::new(State {
            session: session.clone(),
            ..Default::default()
        });
        let start = std::time::Instant::now();
        let result = connect(&account, publish, state.clone(), info.clone(), &mut viewer);
        let lost =
            state.stop.swap(true, Ordering::AcqRel) || session.paused.load(Ordering::Acquire);
        if session.stop.load(Ordering::Acquire) || viewer.as_ref().is_some_and(|v| !v.visible()) {
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(30) {
            retries = 0;
        }
        if !lost
            && !state.network.load(Ordering::Acquire)
            && (retries == 0
                || !matches!(result.as_ref(),Err(e) if e.starts_with("暂无共享")||e.starts_with("频道已有共享")))
        {
            return result;
        }
        if retries >= 5
            || session
                .source
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|v| v.closed.load(Ordering::Acquire))
        {
            return result;
        }
        retries += 1;
        let _ = info.send(format!("共享连接中断 · 正在重连 {retries}/5"));
        for _ in 0..(10 * retries) {
            if session.stop.load(Ordering::Acquire) || viewer.as_ref().is_some_and(|v| !v.visible())
            {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}
fn connect(
    account: &Account,
    publish: bool,
    state: Arc<State>,
    info: mpsc::Sender<String>,
    viewer: &mut Option<window::Viewer>,
) -> Outcome<()> {
    state.network.store(true, Ordering::Release);
    let ws = account.screen()?;
    if publish {
        ws.send(&[b'P', b'U', b'B', account.quality[0], account.quality[1]])?
    } else {
        let mut role = b"SUB4".to_vec();
        role.extend(state.session.host.to_le_bytes());
        ws.send(&role)?;
    }
    let reply = ws.receive()?;
    state.network.store(false, Ordering::Release);
    match reply.as_slice() {
        b"LIMIT" => return Err("服务器资源不足，暂时无法共享或观看".into()),
        b"BUSY" => return Err("频道已有共享，请点击观看".into()),
        b"NONE" => return Err("暂无共享或尚未同步频道成员".into()),
        _ => (),
    }
    let profile = Profile::parse(reply.get(54..).ok_or("共享参数缺失")?)?;
    let link = voice_server::screen::Link::client(&reply[..54])
        .filter(|l| l.id == account.id)
        .ok_or("共享握手失败")?;
    state.network.store(true, Ordering::Release);
    let media = Arc::new(net::Media::open(&account.endpoint.host, link)?);
    state.network.store(false, Ordering::Release);
    if state.session.stop.load(Ordering::Acquire) || state.session.paused.load(Ordering::Acquire) {
        return Ok(());
    }
    if !publish && viewer.is_none() {
        *viewer = Some(window::Viewer::open().map_err(|e| e.to_string())?)
    }
    let rx = net::workers(ws, media.clone(), state.clone(), publish);
    let result = unsafe {
        media_api::startup().map_err(|e| e.to_string())?;
        let _ = windows::Win32::Media::timeBeginPeriod(1);
        let result = if publish {
            broadcast(
                &net::Sender::start(media, state.clone()),
                &state,
                &rx,
                info,
                profile,
                account.system_sound,
            )
        } else {
            watch(&state, &rx, info, viewer.as_ref().unwrap(), profile)
        };
        let _ = windows::Win32::Media::timeEndPeriod(1);
        let _ = media_api::shutdown();
        result
    };
    if state.stop.load(Ordering::Acquire) && result.is_ok() {
        return Err("共享已停止或网络中断".into());
    }
    result.map_err(|e| format!("共享结束 · {e}"))
}
fn fail(s: &str) -> Error {
    Error::new(E_FAIL, s)
}
fn media(ws: &net::Sender, kind: u8, pts: i64, data: &[u8]) -> Result<()> {
    let mut b = Vec::with_capacity(9 + data.len());
    b.push(kind);
    b.extend(pts.to_le_bytes());
    b.extend(data);
    ws.send(b)
}
unsafe fn broadcast(
    ws: &net::Sender,
    state: &State,
    rx: &Receiver<Vec<u8>>,
    info: mpsc::Sender<String>,
    mut profile: Profile,
    system_sound: bool,
) -> Result<()> {
    let mut source = state.session.source.lock().unwrap().clone().unwrap();
    let mut compressed = false;
    let mut control = crate::rate::Control::default();
    let start = std::time::Instant::now();
    let mut kbps = if profile.height == 720 { 3000 } else { 6000 };
    let mut count = 0;
    let mut pipeline = None;
    let origin = now();
    while !state.stop.load(Ordering::Acquire)
        && !state.session.stop.load(Ordering::Acquire)
        && !state.session.paused.load(Ordering::Acquire)
    {
        let selected = state.session.source.lock().unwrap().clone().unwrap();
        if !Arc::ptr_eq(&selected, &source) {
            pipeline = None;
            source = selected;
            let _ = info.send("已切换共享画面".into());
        }
        if source.closed.load(Ordering::Acquire) {
            return Err(fail("所选窗口已关闭"));
        }
        match rx.try_recv() {
            Ok(b) if b.len() == 8 && b[0] == b'K' => {
                compressed = b[3] != 0;
                let n = b[1];
                let limit = u32::from(u16::from_le_bytes([b[4], b[5]])).clamp(400, 12000);
                let selected = Profile::parse(&b[6..]).map_err(|e| fail(&e))?;
                let mut changed = count != n || selected != profile;
                if selected != profile {
                    pipeline = None;
                    profile = selected;
                    control = Default::default();
                }
                if n == 0 {
                    pipeline = None;
                    kbps = if profile.height == 720 { 3000 } else { 6000 };
                    control = crate::rate::Control::default();
                    let _ = info.send("共享已开启 · 等待观看".into());
                } else {
                    if pipeline.is_none() {
                        kbps = kbps.min(limit);
                        pipeline = Some(Capture::new(
                            &source.item,
                            kbps,
                            origin,
                            profile,
                            system_sound,
                        )?);
                    }
                    let cap = pipeline.as_mut().unwrap();
                    if n > count {
                        cap.key = 0;
                    }
                    let target = control
                        .observe(start.elapsed().as_millis() as u64, b[2], kbps)
                        .unwrap_or(kbps)
                        .min(limit);
                    if target != kbps {
                        if cap.change_rate(target).is_ok() {
                            kbps = target;
                            changed = true;
                        } else {
                            let _ = info.send(format!("驱动不支持动态调整 · {} kbps", kbps));
                        }
                    }
                    if changed {
                        let _ = info.send(format!(
                            "共享中 · {n} 人 · {}p{} · {:.1} Mbps",
                            profile.height,
                            profile.fps,
                            kbps as f32 / 1000.
                        ));
                    }
                }
                count = n;
            }
            Err(mpsc::TryRecvError::Empty) => (),
            _ => return Err(fail("转发服务断开")),
        }
        if let Some(cap) = pipeline.as_mut() {
            cap.step(ws, compressed)?
        } else {
            thread::sleep(Duration::from_millis(25))
        }
    }
    Ok(())
}
struct Capture {
    g: gpu::Gpu,
    enc: codec::Encoder,
    audio: Option<sound::Audio>,
    compress: crate::share_audio::Encoder,
    frames: Receiver<()>,
    start: i64,
    next: i64,
    key: i64,
    cfg: Vec<u8>,
}
impl Drop for Capture {
    fn drop(&mut self) {
        if let Some((p, s)) = &self.g.capture {
            let _ = s.Close();
            let _ = p.Close();
        }
    }
}
impl Capture {
    unsafe fn configuration(enc: &codec::Encoder) -> Result<Vec<u8>> {
        let ty = enc.transform.GetOutputCurrentType(0)?;
        let mut cfg = vec![];
        if let Ok(n) = ty.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
            if n > 0 && n <= 65536 {
                cfg.resize(n as usize, 0);
                ty.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut cfg, None)?;
            }
        }

        Ok(cfg)
    }
    unsafe fn change_rate(&mut self, kbps: u32) -> Result<()> {
        if self.enc.bitrate(kbps).is_err() {
            // Some hardware MFTs only accept MF_MT_AVG_BITRATE on initialization.
            // Keep the current encoder if the driver refuses a second session.
            let next = codec::Encoder::new(&self.g.mgr, kbps, self.g.profile)?;
            self.cfg = Self::configuration(&next)?;
            self.enc = next;
            self.key = 0;
        }
        Ok(())
    }
    unsafe fn new(
        item: &GraphicsCaptureItem,
        kbps: u32,
        start: i64,
        profile: Profile,
        system_sound: bool,
    ) -> Result<Self> {
        let g = gpu::Gpu::new(None, Some(item), profile)?;
        let enc = codec::Encoder::new(&g.mgr, kbps, profile)?;
        let cfg = Self::configuration(&enc)?;
        let audio = system_sound
            .then(|| sound::Audio::start(worker::voice_pid()))
            .transpose()
            .map_err(|e| fail(&format!("无法排除语音，已停止共享 {e}")))?;
        let (tx, frames) = mpsc::sync_channel(1);
        let (pool, session) = g.capture.as_ref().unwrap();
        pool.FrameArrived(&windows::Foundation::TypedEventHandler::new(move |_, _| {
            let _ = tx.try_send(());
            Ok(())
        }))?;
        // Windows enforces consent and may retain the border even on success.
        let _ = session.SetIsBorderRequired(false);
        g.limit_capture();
        session.StartCapture()?;
        Ok(Self {
            g,
            enc,
            audio,
            compress: Default::default(),
            frames,
            start,
            next: 0,
            key: 0,
            cfg,
        })
    }
    unsafe fn step(&mut self, ws: &net::Sender, compressed: bool) -> Result<()> {
        if let Some(audio) = &mut self.audio {
            audio.pump(self.start, |pts, b| {
                if compressed && b.len().is_multiple_of(8) && b.len() <= 38400 {
                    media(ws, b'C', pts, &self.compress.packet(b))
                } else {
                    media(ws, b'A', pts, b)
                }
            })?;
        }
        while let Some(s) = self.enc.pop()? {
            let pts = s.GetSampleTime()?;
            let b = s.ConvertToContiguousBuffer()?;
            let n = b.GetCurrentLength()? as usize;
            if n == 0 || n > 2097143 {
                return Err(fail("视频帧大小异常"));
            }
            let mut data = vec![0; n];
            let mut ptr = std::ptr::null_mut();
            b.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(ptr, data.as_mut_ptr(), n);
            b.Unlock()?;
            let key = s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0
                || data
                    .windows(4)
                    .any(|w| w[..3] == [0, 0, 1] && w[3] & 31 == 5);
            if key {
                let mut frame = vec![(self.g.profile.height / 10) as u8, self.g.profile.fps as u8];
                frame.extend((self.cfg.len() as u32).to_le_bytes());
                frame.extend(&self.cfg);
                frame.extend(data);
                media(ws, b'J', pts, &frame)?;
            } else {
                media(ws, b'V', pts, &data)?;
            }
        }
        if self.enc.credits == 0 {
            thread::sleep(Duration::from_millis(1));
            return Ok(());
        }
        if self.frames.recv_timeout(Duration::from_millis(2)).is_ok() {
            let pool = &self.g.capture.as_ref().unwrap().0;
            let mut f = match pool.TryGetNextFrame() {
                Ok(f) => f,
                Err(e) if e.code() == Error::empty().code() => return Ok(()),
                Err(e) => return Err(e),
            };
            if let Ok(n) = pool.TryGetNextFrame() {
                f = n
            }
            let size = f.ContentSize()?;
            if size.Width < 2 || size.Height < 2 {
                f.Close()?;
                return Ok(());
            }
            if self.g.size != (size.Width, size.Height) {
                f.Close()?;
                self.g.resize(size)?;
                self.key = 0;
                return Ok(());
            }
            let pts = f.SystemRelativeTime()?.Duration - self.start;
            if self.enc.credits > 0 && timing::due(pts, self.next) {
                if pts >= self.key {
                    if let Ok(api) = self.enc.transform.cast::<ICodecAPI>() {
                        let _ = api.SetValue(
                            &CODECAPI_AVEncVideoForceKeyFrame,
                            &windows::Win32::System::Variant::VARIANT::from(true),
                        );
                    }
                    self.key = pts + 10_000_000;
                }
                let s = self.g.convert(&f, pts)?;
                if let Err(error) = self.enc.transform.ProcessInput(0, &s, 0) {
                    if !self.g.pooled || error.code() == MF_E_NOTACCEPTING {
                        return Err(error);
                    }
                    self.g.disable_pool();
                    let fallback = self.g.convert(&f, pts)?;
                    self.enc.transform.ProcessInput(0, &fallback, 0)?;
                }
                self.enc.credits -= 1;
                self.next = timing::next(pts, self.next, self.g.profile.period());
            }
            f.Close()?;
        }
        Ok(())
    }
}
unsafe fn watch(
    state: &State,
    rx: &Receiver<Vec<u8>>,
    info: mpsc::Sender<String>,
    viewer: &window::Viewer,
    mut profile: Profile,
) -> Result<()> {
    let mut g = gpu::Gpu::new(Some(HWND(viewer.surface as _)), None, profile)?;
    let mut ty = codec::media(MFVideoFormat_H264, 6000, profile)?;
    let mut decoder = None;
    let mut player = sound::Player::new()?;

    let _ = info.send("正在观看频道共享".into());
    let mut video = std::collections::VecDeque::new();

    let mut playout = crate::stream_buffer::Playout::default();
    let mut report = now();
    let mut shown = 0;
    while !state.stop.load(Ordering::Acquire)
        && !state.session.stop.load(Ordering::Acquire)
        && !state.session.paused.load(Ordering::Acquire)
    {
        if !viewer.visible() {
            break;
        }
        let mut display = None;
        while video.front().is_some_and(|(due, _)| *due <= now()) {
            display = video.pop_front()
        }
        if let Some((_, frame)) = display {
            g.show(&frame)?;
            shown += 1;
        }
        let current = now();
        if current - report >= 10_000_000 {
            let fps = shown as f64 * 1e7 / (current - report) as f64;
            viewer.stats(fps, state.missed.swap(0, Ordering::Relaxed));
            shown = 0;
            report = current;
        }
        let Some(b) = playout.pop(current) else {
            match rx.recv_timeout(Duration::from_millis(2)) {
                Ok(packet) => playout.insert(now(), packet),
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(_) => break,
            }
            continue;
        };
        if b.len() <= 9 {
            return Err(fail("共享数据损坏"));
        }
        let pts = i64::from_le_bytes(b[1..9].try_into().unwrap());
        if !(0..=864_000_000_000).contains(&pts) {
            return Err(fail("时间戳异常"));
        }
        let base = playout.origin();
        if b[0] == b'C' {
            if let Some(pcm) = crate::share_audio::unpack(&b[9..]) {
                player.push(&pcm)?;
            }
            continue;
        }
        if b[0] == b'A' {
            player.push(&b[9..])?;
            continue;
        }
        let mut body = &b[9..];
        let key = matches!(b[0], b'I' | b'J');
        if b[0] == b'J' {
            let Some(header) = body.get(..2) else {
                continue;
            };
            let next = Profile::parse(header).map_err(|e| fail(&e))?;
            body = &body[2..];
            if next != profile {
                video.clear();
                decoder = None;
                drop(g);
                profile = next;
                g = gpu::Gpu::new(Some(HWND(viewer.surface as _)), None, profile)?;
                ty = codec::media(MFVideoFormat_H264, 6000, profile)?;
            }
        }
        if key {
            if body.len() < 4 {
                continue;
            }
            let len = u32::from_le_bytes(body[..4].try_into().unwrap()) as usize;
            if len > 65536 || len + 4 >= body.len() {
                continue;
            }
            if len > 0 && decoder.is_none() {
                ty.SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &body[4..4 + len])?;
            }
            body = &body[4 + len..];
        } else if b[0] != b'V' {
            continue;
        }
        if decoder.is_none() {
            if !key {
                continue;
            }
            decoder = Some(codec::decoder(&g.mgr, &ty)?);
        }
        let d = decoder.as_ref().unwrap();
        let n = body.len();
        let buf = media_api::buffer(n as u32)?;
        let mut ptr = std::ptr::null_mut();
        buf.Lock(&mut ptr, None, None)?;
        std::ptr::copy_nonoverlapping(body.as_ptr(), ptr, n);
        buf.Unlock()?;
        buf.SetCurrentLength(n as u32)?;
        let sample = media_api::sample()?;
        sample.AddBuffer(&buf)?;
        sample.SetSampleTime(pts)?;
        sample.SetSampleDuration(profile.period())?;
        if key {
            sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?
        }
        d.ProcessInput(0, &sample, 0)?;
        loop {
            match codec::output(d) {
                Ok(Some(frame)) => {
                    if video.len() >= 3 {
                        video.pop_front();
                    }
                    video.push_back((base + frame.GetSampleTime()? + 300000, frame));
                }
                Ok(None) => break,
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => codec::nv12(d)?,
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}
