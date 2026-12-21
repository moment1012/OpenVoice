use crate::api::{Account, EXPIRED};
use crate::playback::{Chime, Cue};
use std::{
    net::ToSocketAddrs,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        mpsc::{self, Receiver, Sender},
        Arc, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};
use voice_client::{
    microphone::Microphone,
    monitor::Monitor,
    volume::{Gain, Volumes},
    Frame, Link, Members, Names,
};
use windows::Win32::{Media::Audio::*, System::Com::*};
use windows_sys::Win32::{
    Foundation::{WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects},
};

// Auto-reset events can coalesce. The consumer drains all pending frames.
struct Event(OwnedHandle);
impl Event {
    fn new() -> windows::core::Result<Self> {
        // SAFETY: null security descriptor and name create a private, unnamed event.
        let h = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if h.is_null() {
            return Err(windows::core::Error::from_win32());
        }
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(h) }))
    }
    fn signal(&self) {
        unsafe {
            SetEvent(self.0.as_raw_handle());
        }
    }
}
pub enum Notice {
    Status(String),
    Device(String),
    Latency(Duration),
    Roster(Members, Names),
    End(String),
}
struct Flags {
    volumes: Arc<Volumes>,
    devices: Mutex<[String; 2]>,
    switch: AtomicBool,
    wake: OnceLock<Arc<Event>>,
    joined: AtomicBool,
    stop: AtomicBool,
    monitor: AtomicBool,
    epoch: AtomicUsize,
}
pub struct Call {
    flags: Arc<Flags>,
    pub rx: Receiver<Notice>,
}
impl Call {
    pub fn start(
        account: Option<(Account, bool)>,
        muted: bool,
        monitor: bool,
        volumes: Arc<Volumes>,
        devices: [String; 2],
    ) -> Self {
        let flags = Arc::new(Flags {
            volumes,
            devices: Mutex::new(devices),
            switch: AtomicBool::new(false),
            wake: OnceLock::new(),
            joined: false.into(),
            stop: AtomicBool::new(false),
            epoch: AtomicUsize::new(muted as usize),
            monitor: AtomicBool::new(monitor),
        });
        let f = flags.clone();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let result = match account {
                Some((a, resume)) => run(a, resume, &f, &tx),
                None => stream(None, &f, &tx, &Names::new()).map_err(|e| match e {
                    Failure::Device(e) => {
                        format!("监听失败，请检查音频设备和权限（{:08X}）", e.code().0)
                    }
                    Failure::Network => "监听已停止".into(),
                }),
            };
            let _ = tx.send(Notice::End(
                result.err().unwrap_or_else(|| "已退出频道".into()),
            ));
        });
        Self { flags, rx }
    }
    fn wake(&self) {
        if let Some(event) = self.flags.wake.get() {
            event.signal();
        }
    }
    pub fn select(&self, devices: [String; 2]) {
        *self.flags.devices.lock().unwrap() = devices;
        self.flags.switch.store(true, SeqCst);
        self.wake();
    }
    pub fn monitor(&self, enabled: bool) {
        self.flags.monitor.store(enabled, SeqCst);
        // While muted, monitoring is the only consumer. Discard partial frames
        // and inference history across pauses without changing the mute bit.
        if self.flags.epoch.load(SeqCst) % 2 == 1 {
            self.flags.epoch.fetch_add(2, SeqCst);
        }
        self.wake();
    }
    pub fn toggle(&self) {
        self.flags.epoch.fetch_add(1, SeqCst);
        self.wake();
    }
    pub fn stop(&self) {
        self.flags.stop.store(true, SeqCst);
        self.wake();
    }
}
impl Drop for Call {
    fn drop(&mut self) {
        self.stop()
    }
}
fn run(a: Account, mut resume: bool, f: &Flags, tx: &Sender<Notice>) -> Result<(), String> {
    let mut retries = 0;
    while !f.stop.load(SeqCst) {
        // Only the first request of a manual join can displace another device.
        let grant = a.grant(resume);
        resume = true;
        let result = match grant {
            Err(e)
                if e == EXPIRED
                    || e == voice_client::wire::TAKEN_OVER
                    || matches!(
                        e.as_str(),
                        "频道已满" | "服务器在线人数已满" | "服务器资源不足，暂时无法加入频道"
                    ) =>
            {
                return Err(e)
            }
            Err(e) => e,
            Ok((key, names)) => {
                if f.stop.load(SeqCst) {
                    return Ok(());
                }
                let addresses = (a.endpoint.host.as_str(), 47000).to_socket_addrs();
                let mut link = None;
                if let Ok(addrs) = addresses {
                    for addr in addrs.take(4) {
                        if f.stop.load(SeqCst) {
                            return Ok(());
                        }
                        if let Ok(l) = Link::connect(addr, a.id, key, f.epoch.load(SeqCst) % 2 == 1)
                        {
                            link = Some(l);
                            break;
                        }
                    }
                }
                if link.is_none() && !f.stop.load(SeqCst) {
                    let _ = tx.send(Notice::Status("UDP 暂不可用，正在连接加密备用通道…".into()));
                    if let Ok(socket) = a.websocket() {
                        link =
                            Link::handshake(socket, a.id, key, f.epoch.load(SeqCst) % 2 == 1).ok();
                    }
                }
                if let Some(link) = link {
                    if f.stop.load(SeqCst) {
                        return Ok(());
                    }
                    let _ = tx.send(Notice::Roster(link.members.clone(), names.clone()));
                    retries = 0;
                    match stream(Some(link), f, tx, &names) {
                        Ok(()) => return Ok(()),
                        Err(Failure::Device(e)) => {
                            return Err(format!(
                                "音频设备不可用，请检查权限与默认设备（{:08X}）",
                                e.code().0
                            ))
                        }
                        Err(Failure::Network) => "语音连接中断".into(),
                    }
                } else {
                    "语音连接失败，请检查服务器和网络".into()
                }
            }
        };
        retries += 1;
        if retries > 5 {
            return Err(result);
        }
        let _ = tx.send(Notice::Status(format!("{result} · 重连 {retries}/5")));
        for _ in 0..(10 * retries) {
            if f.stop.load(SeqCst) {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
    Ok(())
}
enum Failure {
    Device(windows::core::Error),
    Network,
}
impl From<windows::core::Error> for Failure {
    fn from(e: windows::core::Error) -> Self {
        Self::Device(e)
    }
}
impl From<std::io::Error> for Failure {
    fn from(_: std::io::Error) -> Self {
        Self::Network
    }
}
struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}
unsafe fn take_string(ptr: windows::core::PWSTR) -> String {
    let text = ptr.to_string().unwrap_or_default();
    CoTaskMemFree(Some(ptr.0.cast()));
    text
}
pub(crate) unsafe fn endpoint_id(endpoint: &IMMDevice) -> windows::core::Result<String> {
    Ok(take_string(endpoint.GetId()?))
}
unsafe fn friendly(endpoint: &IMMDevice) -> windows::core::Result<String> {
    use windows::Win32::{
        Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
        System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc},
    };
    let store = endpoint.OpenPropertyStore(STGM_READ)?;
    let mut prop = store.GetValue(&PKEY_Device_FriendlyName)?;
    let value = PropVariantToStringAlloc(&prop);
    PropVariantClear(&mut prop)?;
    Ok(take_string(value?))
}
pub type Choices = [Vec<(String, String)>; 2];
pub fn enumerate() -> windows::core::Result<Choices> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _apt = Apartment;
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let mut choices: Choices = Default::default();
        for (list, flow) in choices.iter_mut().zip([eCapture, eRender]) {
            let default = devices
                .GetDefaultAudioEndpoint(flow, eConsole)
                .and_then(|d| friendly(&d))
                .ok();
            list.push((
                String::new(),
                default.map_or_else(|| "跟随系统默认".into(), |n| format!("跟随系统默认 · {n}")),
            ));
            let collection = devices.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
            for i in 0..collection.GetCount()? {
                let Ok(d) = collection.Item(i) else { continue };
                if let Ok(id) = endpoint_id(&d) {
                    list.push((id.clone(), friendly(&d).unwrap_or(id)));
                }
            }
        }
        Ok(choices)
    }
}
// Check the selected endpoints without opening a recording or playback stream.
pub fn check_endpoints() -> u32 {
    use crate::health::{MIC, OUTPUT, PRIVACY, UNKNOWN};
    unsafe {
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
            return UNKNOWN;
        }
        let _apt = Apartment;
        let Ok(devices) =
            CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return UNKNOWN;
        };
        let selected = crate::settings::Settings::load("settings").devices;
        let mut flags = 0;
        for ((flow, flag), id) in [(eCapture, MIC), (eRender, OUTPUT)]
            .into_iter()
            .zip(selected)
        {
            let result = endpoint(&devices, flow, &id).and_then(|d| {
                let client: IAudioClient = d.Activate(CLSCTX_ALL, None)?;
                client.GetDevicePeriod(Some(&mut 0), None)
            });
            if let Err(e) = result {
                flags |= if flag == MIC && e.code().0 as u32 == 0x80070005 {
                    PRIVACY
                } else {
                    flag
                };
            }
        }
        flags
    }
}
unsafe fn endpoint(
    devices: &IMMDeviceEnumerator,
    flow: EDataFlow,
    id: &str,
) -> windows::core::Result<IMMDevice> {
    if id.is_empty() {
        devices.GetDefaultAudioEndpoint(flow, eConsole)
    } else {
        devices.GetDevice(windows::core::PCWSTR(crate::wide(id).as_ptr()))
    }
}
unsafe fn device(
    d: &IMMDevice,
    channels: u16,
    event: &Event,
) -> windows::core::Result<IAudioClient> {
    let c: IAudioClient = d.Activate(CLSCTX_ALL, None)?;
    let format = WAVEFORMATEX {
        wFormatTag: 1,
        nChannels: channels,
        nSamplesPerSec: 48000,
        nAvgBytesPerSec: 96000 * channels as u32,
        nBlockAlign: channels * 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    c.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
            | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
        400000,
        0,
        &format,
        None,
    )?;
    c.SetEventHandle(windows::Win32::Foundation::HANDLE(event.0.as_raw_handle()))?;
    Ok(c)
}
use crate::capture::{CaptureFilter, Tag};
// Time is the arrival of the last required hop. The stale-output budget
// covers worker/queue delay, not the intentional 30 ms of model context.
type Block = (Tag, Instant, Frame);
type RawBlock = (Block, crate::echo::References);
fn process(input: Receiver<RawBlock>, output: mpsc::SyncSender<Block>, wake: Arc<Event>) {
    #[cfg(feature = "memory-diag")]
    crate::memory::mark("b4_init");
    let mut stream = CaptureFilter::default();
    #[cfg(feature = "memory-diag")]
    let active = crate::memory::Active::new(&crate::memory::MODELS);
    #[cfg(feature = "memory-diag")]
    let mut first = true;
    #[cfg(feature = "memory-diag")]
    crate::memory::mark("b4_ready");

    while let Ok(((tag, t, frame), references)) = input.recv() {
        if let Some(filtered) = stream.push(tag, frame, &references) {
            #[cfg(feature = "memory-diag")]
            if first {
                first = false;
                crate::memory::mark("b4_first_output");
            }
            if output.send((tag, t, filtered)).is_err() {
                break;
            }
            wake.signal();
        }
    }
    #[cfg(feature = "memory-diag")]
    {
        drop(stream);
        drop(active);
        crate::memory::mark("b4_released");
    }
    // No reflected padding on a live stop: pending speech must never be sent.
}
fn stream(
    mut link: Option<Link>,
    flags: &Flags,
    tx: &Sender<Notice>,
    names: &Names,
) -> Result<(), Failure> {
    if flags.wake.get().is_none() {
        let _ = flags.wake.set(Arc::new(Event::new()?));
    }
    // Reopen only WASAPI. Keep the authenticated channel and mute state.
    let mut retry = false;
    while !flags.stop.load(SeqCst) {
        flags.switch.store(false, SeqCst);
        let ids = flags.devices.lock().unwrap().clone();
        match session(&mut link, flags, tx, names, &ids, retry) {
            Ok(()) => retry = true,
            Err(Failure::Network) => return Err(Failure::Network),
            Err(Failure::Device(e)) => {
                let _ = tx.send(Notice::Device(format!(
                    "设备不可用（{:08X}），请在齿轮中切换，正在重试",
                    e.code().0
                )));
                retry = true;
                for _ in 0..50 {
                    if flags.stop.load(SeqCst) || flags.switch.load(SeqCst) {
                        break;
                    }
                    if let Some(l) = link.as_mut() {
                        poll(l, flags.epoch.load(SeqCst) % 2 == 1, tx, names)?;
                    }
                    thread::sleep(Duration::from_millis(40));
                }
            }
        }
    }
    Ok(())
}
fn poll(link: &mut Link, muted: bool, tx: &Sender<Notice>, names: &Names) -> Result<bool, Failure> {
    let changed = link.poll(muted)?;
    if let Some(d) = link.take_rtt() {
        let _ = tx.send(Notice::Latency(d));
    }
    if changed {
        let _ = tx.send(Notice::Roster(link.members.clone(), names.clone()));
    }
    Ok(changed)
}
unsafe fn render_samples(
    render: &IAudioRenderClient,
    count: u32,
    mut sample: impl FnMut() -> f32,
) -> windows::core::Result<()> {
    if count == 0 {
        return Ok(());
    }
    let dst = render.GetBuffer(count)?.cast::<i16>();
    for i in 0..count as usize {
        let v = (sample() * 32768.).round() as i16;
        dst.add(i * 2).write_unaligned(v);
        dst.add(i * 2 + 1).write_unaligned(v);
    }
    render.ReleaseBuffer(count, 0)
}
fn session(
    link: &mut Option<Link>,
    flags: &Flags,
    tx: &Sender<Notice>,
    names: &Names,
    ids: &[String; 2],
    retry: bool,
) -> Result<(), Failure> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let _apt = Apartment;
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        #[cfg(feature = "memory-diag")]
        crate::memory::mark("audio_endpoints");
        let endpoints = [
            endpoint(&devices, eCapture, &ids[0])?,
            endpoint(&devices, eRender, &ids[1])?,
        ];
        let opened = [endpoint_id(&endpoints[0])?, endpoint_id(&endpoints[1])?];
        // Drop the COM clients before closing their event handles.
        let capture_ready = Event::new()?;
        let render_ready = Event::new()?;
        let wake = flags.wake.get().expect("stream wake event");
        const CAPTURE: u32 = WAIT_OBJECT_0 + 1;
        const RENDER: u32 = WAIT_OBJECT_0 + 2;
        let events = [
            wake.0.as_raw_handle(),
            capture_ready.0.as_raw_handle(),
            render_ready.0.as_raw_handle(),
        ];
        let mic = device(&endpoints[0], 1, &capture_ready)?;
        #[cfg(feature = "memory-diag")]
        crate::memory::mark("mic_open");
        let speaker = device(&endpoints[1], 2, &render_ready)?;
        #[cfg(feature = "memory-diag")]
        crate::memory::mark("speaker_open");
        let mut checked = Instant::now();
        let capture: IAudioCaptureClient = mic.GetService()?;
        let render: IAudioRenderClient = speaker.GetService()?;
        let capacity = speaker.GetBufferSize()?;
        let mut period = 0;
        speaker.GetDevicePeriod(Some(&mut period), None)?;
        let target = crate::playback::period_frames(period, capacity);
        // Prime playback with one silent period before the engine starts.
        render.GetBuffer(target)?;
        render.ReleaseBuffer(target, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
        let (raw, input) = mpsc::sync_channel::<RawBlock>(2);
        let mut loopbacks = crate::loopback::Loopbacks::default();
        let mut echo_enabled = false;
        let mut frame_time = None;
        let (output, clean) = mpsc::sync_channel::<Block>(2);
        let notify = wake.clone();
        thread::spawn(move || process(input, output, notify));
        let mut frame = [0.; 480];
        let mut filled = 0;
        let mut segment = 0u64;
        let mut sent_tag = None;
        let mut generation = flags.epoch.load(SeqCst);
        let mut play = [0.; 480];
        let mut cursor = 480;
        let mut monitor = Monitor::default();
        let mut mic_processing = Microphone::new(&flags.volumes);
        let mut output_gain = Gain::new(&flags.volumes.output);
        mic.Start()?;
        speaker.Start()?;
        #[cfg(feature = "memory-diag")]
        crate::memory::mark("wasapi_started");

        let mut chime = Chime::new(
            link.as_ref().map(|l| &l.members),
            link.is_some() && !flags.joined.swap(true, SeqCst),
        );
        if retry {
            let _ = tx.send(Notice::Device("音频设备已切换".into()));
        }
        let mut last_render = Instant::now();
        let mut last_capture = last_render;
        while !flags.stop.load(SeqCst) && !flags.switch.load(SeqCst) {
            // Control and processed output share the first event. The timeout
            // is a watchdog for an invalidated endpoint, not an audio clock.
            let ready = WaitForMultipleObjects(events.len() as u32, events.as_ptr(), 0, 250);
            if ready == WAIT_FAILED {
                return Err(windows::core::Error::from_win32().into());
            }
            if flags.stop.load(SeqCst) || flags.switch.load(SeqCst) {
                break;
            }
            let now = Instant::now();
            match ready {
                CAPTURE => last_capture = now,
                RENDER => last_render = now,
                _ => {}
            }
            // One healthy endpoint can keep the wait from ever timing out
            // when the other endpoint is unplugged.
            if now.duration_since(last_render.min(last_capture)) > Duration::from_secs(1) {
                return Err(
                    windows::core::Error::from_hresult(AUDCLNT_E_DEVICE_INVALIDATED).into(),
                );
            }
            let refresh = checked.elapsed() >= Duration::from_secs(2);
            if refresh {
                checked = Instant::now();
                if [eCapture, eRender].iter().enumerate().any(|(i, &flow)| {
                    ids[i].is_empty()
                        && endpoint(&devices, flow, "")
                            .and_then(|d| endpoint_id(&d))
                            .ok()
                            .as_ref()
                            != Some(&opened[i])
                }) {
                    break;
                }
            }
            let epoch = flags.epoch.load(SeqCst);
            let muted = epoch % 2 == 1;
            let listening = flags.monitor.load(SeqCst);
            let enable = flags.volumes.echo.load(SeqCst) && (!muted || listening);
            if refresh || enable != echo_enabled {
                if let Some(message) = loopbacks.update(&devices, enable) {
                    let _ = tx.send(Notice::Device(message));
                }
                #[cfg(feature = "memory-diag")]
                if echo_enabled != enable {
                    crate::memory::mark(if enable {
                        "loopbacks_on"
                    } else {
                        "loopbacks_off"
                    });
                }
                echo_enabled = enable;
            }
            if let Some(link) = link.as_mut() {
                if poll(link, muted, tx, names)? {
                    chime.roster(&link.members);
                }
            }
            if !listening || epoch != generation {
                monitor.clear();
            }
            let changed = epoch != generation;
            if changed {
                generation = epoch;
                mic_processing = Microphone::new(&flags.volumes);
                filled = 0;
            }
            if ready == CAPTURE || ready == WAIT_TIMEOUT || changed {
                if echo_enabled && !loopbacks.drain() {
                    let _ = tx.send(Notice::Device("系统回放采集中断，正在重试".into()));
                }
                while capture.GetNextPacketSize()? > 0 {
                    let mut data = std::ptr::null_mut();
                    let (mut n, mut status) = (0, 0);
                    let mut qpc = 0;
                    capture.GetBuffer(&mut data, &mut n, &mut status, None, Some(&mut qpc))?;
                    let timestamp = crate::echo::sample_time(qpc);
                    if status & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 {
                        segment = segment.wrapping_add(1);
                        monitor.clear();
                        filled = 0;
                    }
                    let valid_time =
                        echo_enabled && status & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0;
                    if !changed && (listening || !muted) {
                        let silent =
                            status & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null();
                        for i in 0..n as usize {
                            if filled == 0 {
                                frame_time = valid_time.then_some(timestamp + i as u64);
                            }
                            // WASAPI owns n mono PCM16 samples until ReleaseBuffer.
                            frame[filled] = if silent {
                                0.
                            } else {
                                data.cast::<i16>().add(i).read_unaligned() as f32 / 32768.
                            };
                            filled += 1;
                            if filled == 480 {
                                let references = frame_time
                                    .map(|t| loopbacks.references(t))
                                    .unwrap_or_default();
                                if raw
                                    .try_send((
                                        (Tag { epoch, segment }, Instant::now(), frame),
                                        references,
                                    ))
                                    .is_err()
                                {
                                    segment = segment.wrapping_add(1);
                                    monitor.clear();
                                }
                                filled = 0;
                            }
                        }
                    }
                    capture.ReleaseBuffer(n)?;
                }
            }
            while let Ok((tag, t, mut samples)) = clean.try_recv() {
                if !flags.stop.load(SeqCst)
                    && !flags.switch.load(SeqCst)
                    && flags.epoch.load(SeqCst) == tag.epoch
                    && segment == tag.segment
                    && t.elapsed() < Duration::from_millis(40)
                {
                    mic_processing.apply(&mut samples, &flags.volumes);
                    // Local monitoring never unmutes the outgoing stream.
                    if !muted {
                        if let Some(link) = link.as_mut() {
                            if sent_tag != Some((tag.epoch, tag.segment)) {
                                link.reset_capture();
                                sent_tag = Some((tag.epoch, tag.segment));
                            }
                            link.transmit(&samples)?;
                        }
                    }
                    if listening {
                        monitor.push(samples);
                    }
                }
            }
            if ready == RENDER {
                let count = target.saturating_sub(speaker.GetCurrentPadding()?);
                if count > 0 {
                    output_gain.update(&flags.volumes.output);
                    render_samples(&render, count, || {
                        if cursor == 480 {
                            play = link
                                .as_mut()
                                .map_or([0.; 480], |l| l.mix_with(&flags.volumes));
                            cursor = 0;
                        }
                        let v = monitor.mix(play[cursor]) + chime.sample();
                        cursor += 1;
                        output_gain.sample(v)
                    })?;
                }
            }
        }
        let _ = mic.Stop();
        if flags.stop.load(SeqCst) && link.take().is_some() && flags.volumes.output.percent() > 0 {
            // The channel has already been left. Drain only the local cue,
            // with a deadline in case the device disappears while closing.
            chime.play(Cue::Left);
            let deadline = Instant::now() + Duration::from_millis(260);
            while Instant::now() < deadline {
                if windows_sys::Win32::System::Threading::WaitForSingleObject(
                    render_ready.0.as_raw_handle(),
                    50,
                ) != WAIT_OBJECT_0
                {
                    break;
                }
                let padding = speaker.GetCurrentPadding()?;
                if chime.done() {
                    if padding == 0 {
                        break;
                    }
                    continue;
                }
                render_samples(&render, target.saturating_sub(padding), || {
                    output_gain.sample(chime.sample())
                })?;
            }
        }
        let _ = speaker.Stop();
    }
    #[cfg(feature = "memory-diag")]
    crate::memory::mark("audio_closed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Threading::WaitForSingleObject;

    #[test]
    fn controls_wake_idle_session() {
        let wake = Arc::new(Event::new().unwrap());
        let call = Call {
            flags: Arc::new(Flags {
                volumes: Arc::new(Volumes::new([100, 100, 0])),
                devices: Mutex::default(),
                switch: false.into(),
                wake: OnceLock::from(wake.clone()),
                joined: false.into(),
                stop: false.into(),
                monitor: false.into(),
                epoch: 0.into(),
            }),
            rx: mpsc::channel().1,
        };
        let check = || unsafe {
            assert_eq!(
                WaitForSingleObject(wake.0.as_raw_handle(), 50),
                WAIT_OBJECT_0
            );
            assert_eq!(WaitForSingleObject(wake.0.as_raw_handle(), 0), WAIT_TIMEOUT);
        };
        call.toggle();
        check();
        call.monitor(true);
        check();
        call.select(["input".into(), "output".into()]);
        check();
        call.stop();
        check();
    }

    #[test]
    fn silent_audio_signals_processed_output_without_another_device_tick() {
        let wake = Arc::new(Event::new().unwrap());
        let (tx, input) = mpsc::sync_channel(2);
        let (output, rx) = mpsc::sync_channel(2);
        let ready = wake.clone();
        let worker = thread::spawn(move || process(input, output, ready));
        let tag = Tag {
            epoch: 0,
            segment: 0,
        };
        for _ in 0..=voice_client::LOOKAHEAD_FRAMES {
            tx.send(((tag, Instant::now(), [0.; 480]), Vec::new()))
                .unwrap();
        }
        assert_eq!(
            unsafe { WaitForSingleObject(wake.0.as_raw_handle(), 5000) },
            WAIT_OBJECT_0
        );
        assert_eq!(rx.try_recv().unwrap().0, tag);
        drop(tx);
        worker.join().unwrap();
    }
}
