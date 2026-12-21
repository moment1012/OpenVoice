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
mod hevc;
mod net;
mod view_video;
mod window;

mod timing;
mod worker;
pub use worker::run as run_worker;
mod remote;
pub use remote::Remote;
const ALLOW_WATCH: bool = true;
fn worker_mark(_event: &'static str) {}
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
mod inspect;
mod media_api;
pub(crate) use inspect::media_issues;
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
pub fn presence(account: Account) -> Receiver<Option<voice_server::chat_wire::Feed>> {
    let (tx, rx) = mpsc::sync_channel(2);
    thread::spawn(move || loop {
        if let Ok(ws) = account.screen() {
            if ws.send(b"FEED5").is_ok() {
                #[cfg(feature = "memory-diag")]
                let _active = crate::memory::Active::new(&crate::memory::LIVE);
                #[cfg(feature = "memory-diag")]
                crate::memory::mark("presence_connected");

                while let Ok(data) = ws.receive() {
                    let Ok(feed) = serde_json::from_slice(&data) else {
                        break;
                    };
                    if tx.send(Some(feed)).is_err() {
                        return;
                    }
                }
            }
        }
        if tx.send(None).is_err() {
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
    hevc_failed: AtomicBool,
    paused: AtomicBool,
    stop: AtomicBool,
    peers: Mutex<Vec<u32>>,
    source: Mutex<Option<Arc<Source>>>,
    host: u32,
}
#[derive(Default)]
struct State {
    cap: u8,
    failed: std::sync::atomic::AtomicU8,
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
            cap: viewer.as_ref().map_or(0, window::Viewer::cap),
            failed: 0.into(),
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
        if viewer.as_ref().is_some_and(|v| v.cap() != state.cap) {
            retries = 0;
            let _ = info.send("正在切换观看码率".into());
            continue;
        }
        if !publish && state.failed.load(Ordering::Acquire) != 0 {
            return Err("共享端编码资源不足，请重新观看或选择其他档位".into());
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
fn supports_hevc(publish: bool, profile: Option<Profile>) -> bool {
    unsafe {
        if media_api::startup().is_err() {
            return false;
        }
        let result = if publish {
            profile.is_some_and(|profile| {
                gpu::Gpu::new(None, None, profile)
                    .and_then(|gpu| {
                        codec::Encoder::for_subtype(&gpu.mgr, 6000, profile, MFVideoFormat_HEVC)
                    })
                    .is_ok()
            })
        } else {
            CoCreateInstance::<_, IMFTransform>(&CLSID_MSH265DecoderMFT, None, CLSCTX_INPROC_SERVER)
                .is_ok()
        };
        let _ = media_api::shutdown();
        result
    }
}

fn screen_role(
    account: &Account,
    publish: bool,
    state: &State,
    extended: bool,
) -> Outcome<(ScreenSocket, Vec<u8>)> {
    let ws = account.screen()?;
    let version = if extended { b'6' } else { b'5' };
    if publish {
        ws.send(&[
            b'P',
            b'U',
            b'B',
            version,
            account.quality[0],
            account.quality[1],
        ])?;
    } else {
        let mut role = vec![b'S', b'U', b'B', version];
        role.extend(state.session.host.to_le_bytes());
        if state.cap != 0 {
            role.push(state.cap);
        }
        ws.send(&role)?;
    }
    let reply = ws.receive()?;
    Ok((ws, reply))
}

fn connect(
    account: &Account,
    publish: bool,
    state: Arc<State>,
    info: mpsc::Sender<String>,
    viewer: &mut Option<window::Viewer>,
) -> Outcome<()> {
    state.network.store(true, Ordering::Release);
    let capable = (!publish || !state.session.hevc_failed.load(Ordering::Acquire))
        && supports_hevc(publish, Profile::parse(&account.quality).ok());
    let (ws, reply, extended) = if capable {
        match screen_role(account, publish, &state, true) {
            Ok((ws, reply)) if !publish || reply != b"CODEC" => (ws, reply, true),
            _ => {
                let (ws, reply) = screen_role(account, publish, &state, false)?;
                (ws, reply, false)
            }
        }
    } else {
        let (ws, reply) = screen_role(account, publish, &state, false)?;
        (ws, reply, false)
    };
    state.network.store(false, Ordering::Release);
    match reply.as_slice() {
        b"CODEC" => return Err("此直播需要 H.265 解码支持".into()),
        b"OLD" => return Err("共享端暂不支持限码率，请重新观看原画".into()),
        b"LIMIT" => return Err("服务器资源不足，暂时无法共享或观看".into()),
        b"BUSY" => return Err("频道已有共享，请点击观看".into()),
        b"NONE" => return Err("暂无共享或尚未同步频道成员".into()),
        _ => (),
    }
    let subtype = match (publish, extended, reply.len(), reply.get(56).copied()) {
        (true, true, 56, _) | (false, true, 57, Some(2)) => MFVideoFormat_HEVC,
        (_, false, 56, _) | (false, true, 57, Some(1)) => MFVideoFormat_H264,
        _ => return Err("共享编码协商失败".into()),
    };
    let profile = Profile::parse(&reply[54..56])?;
    let link = voice_server::screen::Link::client(&reply[..54])
        .filter(|l| l.id == account.id)
        .ok_or("共享握手失败")?;
    state.network.store(true, Ordering::Release);
    // The first UDP hello makes the publisher visible. Confirm layer support
    // first so even an immediate SUB5 cannot see an uninitialized ceiling.
    if publish {
        ws.send(b"tL\0")?;
        let ack = ws.receive()?;
        if !matches!(ack.len(), 8 | 9) || ack[0] != b'K' {
            return Err("共享码率协商失败".into());
        }
    }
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
        let period = windows::Win32::Media::timeBeginPeriod(1);
        let result = if publish {
            broadcast(
                &mut net::Sender::start(media, state.clone()),
                &state,
                &rx,
                info,
                profile,
                account.system_sound,
                account.upload_mbps,
                subtype,
            )
        } else {
            watch(
                &state,
                &rx,
                info,
                viewer.as_ref().unwrap(),
                profile,
                subtype,
            )
        };
        // Release only a period that was granted (TIMERR_NOERROR is 0).
        if period == 0 {
            let _ = windows::Win32::Media::timeEndPeriod(1);
        }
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
fn media(
    ws: &mut impl FnMut(Vec<u8>) -> Result<()>,
    kind: u8,
    pts: i64,
    data: &[u8],
) -> Result<()> {
    let mut b = Vec::with_capacity(9 + data.len());
    b.push(kind);
    b.extend(pts.to_le_bytes());
    b.extend(data);
    ws(b)
}
unsafe fn broadcast(
    ws: &mut net::Sender,
    state: &State,
    rx: &Receiver<Vec<u8>>,
    info: mpsc::Sender<String>,
    mut profile: Profile,
    system_sound: bool,
    upload_mbps: u8,
    subtype: GUID,
) -> Result<()> {
    let mut source = state.session.source.lock().unwrap().clone().unwrap();
    let mut compressed = false;
    let mut control = crate::rate::Control::default();
    let start = std::time::Instant::now();
    let mut kbps = if profile.height == 720 { 3000 } else { 6000 };
    let mut count = 0;
    let mut mask = 0u8;
    let mut announced = false;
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
            Ok(b) if matches!(b.len(), 8 | 9) && b[0] == b'K' => {
                compressed = b[3] != 0;
                let n = b[1];
                let mode = if b.len() == 9 {
                    "分档共享"
                } else {
                    "仅原画"
                };
                let limit = u32::from(u16::from_le_bytes([b[4], b[5]]))
                    .clamp(400, voice_server::screen::MAX_VIDEO_KBPS);
                let selected = Profile::parse(&b[6..8]).map_err(|e| fail(&e))?;
                let requested = if n == 0 {
                    0
                } else {
                    b.get(8).copied().unwrap_or(1) & 31
                };
                let changed = count != n || selected != profile || mask != requested;
                mask = requested;
                ws.retain(mask);
                if (n != 0) != (mask != 0) {
                    return Err(fail("共享档位无效"));
                }
                if selected != profile {
                    pipeline = None;
                    profile = selected;
                    control = Default::default();
                }
                if n == 0 {
                    if count != 0 || !announced {
                        announced = true;
                        let _ = info.send(format!("{mode} · 等待观看"));
                    }
                    pipeline = None;
                    state.failed.store(0, Ordering::Release);
                    control = Default::default();
                    kbps = if profile.height == 720 { 3000 } else { 6000 };
                } else {
                    let previous = kbps;
                    kbps = if b.len() == 9 {
                        limit
                    } else {
                        control
                            .observe(start.elapsed().as_millis() as u64, b[2], kbps)
                            .unwrap_or(kbps)
                            .min(limit)
                    };
                    let changed = changed || previous != kbps || pipeline.is_none();
                    if pipeline.is_none() {
                        let mut capture =
                            Capture::new(&source.item, origin, profile, system_sound)?;
                        capture.subtype = subtype;
                        pipeline = Some(capture);
                    }
                    let cap = pipeline.as_mut().unwrap();
                    let failed = cap.configure(mask, kbps, upload_mbps, n > count);
                    if failed != 0 && subtype == MFVideoFormat_HEVC {
                        state.session.hevc_failed.store(true, Ordering::Release);
                        state.network.store(true, Ordering::Release);
                        return Err(fail("H.265 编码器启动失败，正在切换 H.264"));
                    }
                    state.failed.store(failed, Ordering::Release);
                    let active = mask & !failed;
                    ws.retain(active);
                    let rates = cap
                        .tracks
                        .iter()
                        .flatten()
                        .map(|t| format!("{:.1}", t.rate as f32 / 1000.))
                        .collect::<Vec<_>>()
                        .join("/");
                    if failed != 0 {
                        let _ = info.send("编码资源不足 · 已保留可用档位".into());
                    } else if changed {
                        let _ = info.send(format!("{mode} · {n} 人 · {rates} Mbps"));
                    }
                }
                count = n;
            }
            Err(mpsc::TryRecvError::Empty) => (),
            _ => return Err(fail("转发服务断开")),
        }
        if let Some(cap) = pipeline.as_mut() {
            if let Err(error) = cap.step(&mut |tier, packet| ws.send(tier, packet), compressed) {
                if subtype == MFVideoFormat_HEVC {
                    state.session.hevc_failed.store(true, Ordering::Release);
                    state.network.store(true, Ordering::Release);
                }
                return Err(error);
            }
        } else {
            thread::sleep(Duration::from_millis(25))
        }
    }
    Ok(())
}
struct Track {
    enc: codec::Encoder,
    rate: u32,
    key: i64,
    cfg: Vec<u8>,
}
struct Capture {
    subtype: GUID,
    g: gpu::Gpu,
    tracks: [Option<Track>; 5],
    audio: Option<sound::Audio>,
    compress: crate::share_audio::Encoder,
    frames: Receiver<()>,
    start: i64,
    next: i64,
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
    // One WGC session, one NV12 conversion, one system-audio capture.
    // Keep ongoing encoders alive when a different viewer changes tiers.
    unsafe fn configure(&mut self, mask: u8, source: u32, upload_mbps: u8, key: bool) -> u8 {
        for (i, track) in self.tracks.iter_mut().enumerate() {
            if mask & (1 << i) == 0 {
                *track = None;
            }
        }
        let rates = crate::upload::targets(mask, source, upload_mbps);
        let mut failed = 0;
        for (i, slot) in self.tracks.iter_mut().enumerate() {
            if mask & (1 << i) == 0 {
                continue;
            }
            let rate = rates[i];
            if let Some(track) = slot {
                if key {
                    track.key = 0;
                }
                if track.rate == rate || track.enc.bitrate(rate).is_ok() {
                    track.rate = rate;
                    continue;
                }
            }
            *slot = None;
            let new = codec::Encoder::for_subtype(&self.g.mgr, rate, self.g.profile, self.subtype)
                .and_then(|enc| {
                    let cfg = Self::configuration(&enc)?;
                    Ok(Track {
                        enc,
                        rate,
                        key: 0,
                        cfg,
                    })
                });
            match new {
                Ok(track) => *slot = Some(track),
                Err(_) => failed |= 1 << i,
            }
        }
        failed
    }
    unsafe fn new(
        item: &GraphicsCaptureItem,
        start: i64,
        profile: Profile,
        system_sound: bool,
    ) -> Result<Self> {
        let g = gpu::Gpu::new(None, Some(item), profile)?;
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
            subtype: MFVideoFormat_H264,
            g,
            tracks: Default::default(),
            audio,
            compress: Default::default(),
            frames,
            start,
            next: 0,
        })
    }
    unsafe fn step(
        &mut self,
        ws: &mut impl FnMut(usize, Vec<u8>) -> Result<()>,
        compressed: bool,
    ) -> Result<()> {
        if let Some(audio) = &mut self.audio {
            audio.pump(self.start, |pts, b| {
                let encoded;
                let (kind, data) = if compressed && b.len().is_multiple_of(8) && b.len() <= 38400 {
                    encoded = self.compress.packet(b);
                    (b'C', encoded.as_slice())
                } else {
                    (b'A', b)
                };
                for (i, track) in self.tracks.iter().enumerate() {
                    if track.is_some() {
                        media(&mut |packet| ws(i, packet), kind, pts, data)?;
                    }
                }
                Ok(())
            })?;
        }
        for (i, track) in self.tracks.iter_mut().enumerate() {
            let Some(track) = track else { continue };
            let ws = &mut |packet| ws(i, packet);
            while let Some(s) = track.enc.pop()? {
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
                let h265 = self.subtype == MFVideoFormat_HEVC;
                let (header, nal_length) = if h265 {
                    hevc::header(&track.cfg).ok_or_else(|| fail("H.265 参数集无效"))?
                } else {
                    (std::borrow::Cow::Borrowed(track.cfg.as_slice()), 4)
                };
                let data = if h265 {
                    hevc::sample(&data, nal_length).ok_or_else(|| fail("H.265 视频帧无效"))?
                } else {
                    std::borrow::Cow::Borrowed(data.as_slice())
                };
                let key = s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0
                    || data.windows(4).any(|w| {
                        w[..3] == [0, 0, 1]
                            && if h265 {
                                (16..=23).contains(&((w[3] >> 1) & 63))
                            } else {
                                w[3] & 31 == 5
                            }
                    });
                if key {
                    let mut frame =
                        vec![(self.g.profile.height / 10) as u8, self.g.profile.fps as u8];
                    frame.extend((header.len() as u32).to_le_bytes());
                    frame.extend_from_slice(&header);
                    frame.extend_from_slice(&data);
                    media(ws, b'J', pts, &frame)?;
                } else {
                    media(ws, b'V', pts, &data)?;
                }
            }
        }
        if self.tracks.iter().flatten().all(|t| t.enc.credits == 0) {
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
                for track in self.tracks.iter_mut().flatten() {
                    track.key = 0;
                }
                return Ok(());
            }
            let pts = f.SystemRelativeTime()?.Duration - self.start;
            if timing::due(pts, self.next) {
                let s = self.g.convert(&f, pts)?;
                for track in self
                    .tracks
                    .iter_mut()
                    .flatten()
                    .filter(|t| t.enc.credits > 0)
                {
                    if pts >= track.key {
                        if let Ok(api) = track.enc.transform.cast::<ICodecAPI>() {
                            let _ = api.SetValue(
                                &CODECAPI_AVEncVideoForceKeyFrame,
                                &windows::Win32::System::Variant::VARIANT::from(true),
                            );
                        }
                        track.key = pts + 10_000_000;
                    }
                    if let Err(error) = track.enc.transform.ProcessInput(0, &s, 0) {
                        if !self.g.pooled || error.code() == MF_E_NOTACCEPTING {
                            return Err(error);
                        }
                        self.g.disable_pool();
                        let fallback = self.g.convert(&f, pts)?;
                        track.enc.transform.ProcessInput(0, &fallback, 0)?;
                    }
                    track.enc.credits -= 1;
                }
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
    subtype: GUID,
) -> Result<()> {
    let mut player = sound::Player::new()?;
    let mut video = view_video::Video::with_subtype(viewer.surface, profile, true, subtype)?;

    let _ = info.send(
        if video.hardware() {
            "正在观看频道共享"
        } else {
            "正在观看频道共享 · 兼容解码"
        }
        .into(),
    );
    let mut playout = crate::stream_buffer::Playout::default();
    let mut report = now();
    let mut shown = 0;
    while !state.stop.load(Ordering::Acquire)
        && !state.session.stop.load(Ordering::Acquire)
        && !state.session.paused.load(Ordering::Acquire)
    {
        if !viewer.visible() || viewer.cap() != state.cap {
            break;
        }

        match video.display(now()) {
            Ok(true) => {
                shown += 1;
            }
            Ok(false) => (),
            Err(e) => video.downgrade(e, &info)?,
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
                profile = next;
                video.resize(profile)?;
            }
        }
        let mut config = &[][..];
        if key {
            if body.len() < 4 {
                continue;
            }
            let len = u32::from_le_bytes(body[..4].try_into().unwrap()) as usize;
            if len > 65536 || len + 4 >= body.len() {
                continue;
            }
            config = &body[4..4 + len];
            body = &body[4 + len..];
        } else if b[0] != b'V' || body.is_empty() {
            continue;
        }

        if let Err(e) = video.input(key, config, body, pts, base) {
            video.downgrade(e, &info)?;
            if key {
                video.input(true, config, body, pts, base)?;
            }
        }
    }
    Ok(())
}
