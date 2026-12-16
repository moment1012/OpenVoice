//! The picker, WinRT item and all graphics objects live on this side of the pipe.
use super::{Account, Outcome, Picker, Profile, Share, VOLUME};
use crate::{
    screen_ipc::{receive, send, Command, Reply, Selection},
    wide,
};
use std::{
    io,
    ptr::{null, null_mut},
    sync::{mpsc, OnceLock},
    thread,
    time::Duration,
};
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_SINGLETHREADED};
use windows_sys::Win32::{
    Foundation::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::*, HiDpi::*, WindowsAndMessaging::*},
};

static VOICE_PID: OnceLock<u32> = OnceLock::new();
pub fn voice_pid() -> u32 {
    VOICE_PID.get().copied().unwrap_or(0)
}
fn reply(msg: Reply) -> Outcome<()> {
    send(io::stdout().lock(), &msg).map_err(|_| "主程序已退出".to_string())
}
pub fn run() {
    let mut pipe = io::stdin().lock();
    let Ok(Command::Init(pid)) = receive(&mut pipe) else {
        return;
    };
    drop(pipe);
    if pid == 0 || pid == std::process::id() || VOICE_PID.set(pid).is_err() {
        return;
    }
    if let Err(reason) = super::media_api::check() {
        let _ = reply(Reply::Done(Err(reason)));
        return;
    }
    let (tx, rx) = mpsc::sync_channel(32);
    thread::spawn(move || {
        let mut pipe = io::stdin().lock();
        while let Ok(cmd) = receive::<Command>(&mut pipe) {
            if tx.send(cmd).is_err() {
                break;
            }
        }
    });
    let result = unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_BAR_CLASSES,
        });
        RoInitialize(RO_INIT_SINGLETHREADED)
            .map_err(|e| format!("屏幕共享无法初始化 WinRT ({:08X})", e.code().0))
            .and_then(|_| {
                let result = pump(rx);
                RoUninitialize();
                result
            })
    };
    let _ = reply(Reply::Done(result));
}

// The picker needs a local STA owner. Keep it off the task bar, anchored on
// the user's share dialog, without attaching the two processes' input queues.
struct Owner(HWND);
impl Owner {
    unsafe fn new(parent: isize) -> Outcome<Self> {
        let mut r = RECT::default();
        let mut pid = 0;
        if GetWindowThreadProcessId(parent as HWND, &mut pid) == 0
            || pid != voice_pid()
            || GetWindowRect(parent as HWND, &mut r) == 0
        {
            return Err("共享窗口已关闭".into());
        }
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            windows_sys::w!("STATIC"),
            wide("请选择要共享的画面").as_ptr(),
            WS_POPUP | WS_BORDER | 0x201,
            (r.left + r.right) / 2 - 110,
            (r.top + r.bottom) / 2 - 22,
            220,
            44,
            null_mut(),
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        );
        if hwnd.is_null() {
            return Err("无法打开选择器".into());
        }
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        Ok(Self(hwnd))
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}
unsafe fn pump(rx: mpsc::Receiver<Command>) -> Outcome<()> {
    let mut pending: Option<(u64, Picker, Owner)> = None;
    let mut selection = Selection::default();
    let mut share: Option<Share> = None;
    let mut volume = VOLUME.percent();
    loop {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
            if msg.message == WM_QUIT {
                return Ok(());
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        loop {
            let cmd = match rx.try_recv() {
                Ok(c) => c,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(_) => Command::Quit,
            };
            match cmd {
                Command::Quit => {
                    if let Some(session) = share.take() {
                        let done = session.stop();
                        let _ = done.recv_timeout(Duration::from_millis(650));
                    }
                    return Ok(());
                }
                Command::Pick(id, hwnd)
                    if pending.is_none() && share.as_ref().is_none_or(|s| s.publish) =>
                {
                    super::media_api::check_capture()?;
                    let open = Owner::new(hwnd).and_then(|owner| {
                        Picker::open(owner.0)
                            .map(|p| (id, p, owner))
                            .map_err(|e| e.to_string())
                    });
                    match open {
                        Ok(p) => pending = Some(p),
                        Err(_) => reply(Reply::Picked(id, Err(())))?,
                    }
                }
                Command::Cancel(id) => {
                    if pending.as_ref().is_some_and(|p| p.0 == id) {
                        pending = None;
                    }
                    selection.take(id);
                }
                Command::Start {
                    selection: id,
                    host,
                    login,
                    peers,
                    volume: v,
                } if share.is_none() && pending.is_none() => {
                    Profile::parse(&login.quality)?;
                    let source = match id {
                        Some(n) if host == 0 => Some(selection.take(n).ok_or("请重新选择画面")?),
                        None if host != 0 && super::ALLOW_WATCH => None,
                        _ => return Err("无效的共享来源".into()),
                    };
                    VOLUME.set(v);
                    volume = VOLUME.percent();
                    share = Some(Share::start(
                        Account::for_screen(login)?,
                        source,
                        peers,
                        host,
                    ));
                }
                Command::Switch(id) if pending.is_none() => {
                    let s = share.as_ref().filter(|s| s.publish).ok_or("共享已结束")?;
                    if !selection
                        .take(id)
                        .is_some_and(|item| s.switch(item).is_ok())
                    {
                        reply(Reply::Status("切换失败，保留原画面".into()))?;
                    }
                }
                Command::Roster(peers) => {
                    if let Some(s) = &share {
                        s.roster(peers);
                    }
                }
                Command::Pause(paused) => {
                    if let Some(s) = &share {
                        if paused {
                            s.pause()
                        } else {
                            s.resume()
                        }
                    }
                }
                _ => return Err("共享控制消息顺序错误".into()),
            }
        }
        if let Some((id, picker, owner)) = pending.as_ref() {
            let result = if IsWindow(owner.0) == 0 {
                Some(Ok(None))
            } else {
                picker.poll()
            };
            if let Some(result) = result {
                let id = *id;
                pending = None;
                let title = result.map_err(|_| ()).map(|opt| {
                    opt.map(|item| {
                        let name = item
                            .DisplayName()
                            .map(|n| n.to_string())
                            .unwrap_or_default();
                        selection.replace(id, item);
                        name.chars().take(256).collect()
                    })
                });
                reply(Reply::Picked(id, title))?;
            }
        }
        if let Some(s) = &share {
            while let Ok(msg) = s.status.try_recv() {
                reply(Reply::Status(msg))?;
            }
            if !s.publish && volume != VOLUME.percent() {
                volume = VOLUME.percent();
                reply(Reply::Volume(volume))?;
            }
            match s.done.try_recv() {
                Ok(result) => return result,
                Err(mpsc::TryRecvError::Disconnected) => return Err("共享线程已停止".into()),
                _ => {}
            }
        }
        MsgWaitForMultipleObjectsEx(0, null(), 25, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
    }
}
