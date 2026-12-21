//! One helper for one share or viewer. It cannot start media until the UI commits.
use crate::{
    api::Account,
    screen_ipc::{receive, send, Command, Reply},
};
use std::{
    cell::Cell,
    io::{self, BufReader},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    process::{Child, Stdio},
    ptr::null,
    rc::Rc,
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
};
use windows_sys::Win32::{
    System::JobObjects::*, UI::WindowsAndMessaging::AllowSetForegroundWindow,
};

type Picked = (u64, Result<Option<String>, ()>);
pub struct Remote {
    pub publish: bool,
    pub host: Cell<u32>,
    pub status: Receiver<String>,
    pub done: Receiver<Result<(), String>>,
    picks: Receiver<Picked>,
    serial: Cell<u64>,
    writer: SyncSender<Command>,
    process: Option<(Child, OwnedHandle)>,
    active: Cell<bool>,
}

fn job(child: &Child) -> io::Result<OwnedHandle> {
    unsafe {
        let h = CreateJobObjectW(null(), null());
        if h.is_null() {
            return Err(io::Error::last_os_error());
        }
        let handle = OwnedHandle::from_raw_handle(h);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            h,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&info).cast(),
            size_of_val(&info) as u32,
        ) == 0
            || AssignProcessToJobObject(h, child.as_raw_handle()) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(handle)
    }
}

impl Remote {
    pub fn new(publish: bool) -> io::Result<Rc<Self>> {
        let mut child = crate::image::spawn("--screen-worker", |cmd| {
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
        })?;
        let guard = match job(&child) {
            Ok(h) => h,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let (writer, rx) = mpsc::sync_channel(32);
        let (p, picks) = mpsc::channel();
        let (s, status) = mpsc::channel();
        let (d, done) = mpsc::channel();
        thread::Builder::new().spawn(move || {
            while let Ok(cmd) = rx.recv() {
                if send(&mut input, &cmd).is_err() || matches!(cmd, Command::Quit) {
                    break;
                }
            }
        })?;
        thread::Builder::new().spawn(move || {
            let mut result = Err("共享进程意外退出".to_owned());
            while let Ok(event) = receive::<Reply>(&mut output) {
                match event {
                    Reply::Picked(id, item) => {
                        let _ = p.send((id, item));
                    }
                    Reply::Status(msg) => {
                        let _ = s.send(msg);
                    }
                    Reply::Volume(v) => super::VOLUME.set(v),
                    Reply::Done(outcome) => {
                        result = outcome;
                        break;
                    }
                }
            }
            let _ = d.send(result);
        })?;
        let worker = Rc::new(Self {
            publish,
            host: Cell::new(0),
            status,
            done,
            picks,
            serial: Cell::new(0),
            writer,
            process: Some((child, guard)),
            active: Cell::new(false),
        });
        worker.command(Command::Init(std::process::id()))?;
        Ok(worker)
    }
    fn command(&self, cmd: Command) -> io::Result<()> {
        self.writer.try_send(cmd).map_err(|_| {
            // Fail closed if channel membership or a pause cannot be delivered.
            if let Some((_, guard)) = &self.process {
                unsafe {
                    TerminateJobObject(guard.as_raw_handle(), 1);
                }
            }
            io::ErrorKind::BrokenPipe.into()
        })
    }
    fn foreground(&self) {
        if let Some((child, _)) = &self.process {
            unsafe {
                AllowSetForegroundWindow(child.id());
            }
        }
    }
    pub fn pick(&self, owner: isize) -> io::Result<u64> {
        let id = self.serial.get() + 1;
        self.serial.set(id);
        self.foreground();
        self.command(Command::Pick(id, owner))?;
        Ok(id)
    }
    pub fn poll(&self, id: u64) -> Option<Result<Option<String>, String>> {
        loop {
            match self.picks.try_recv() {
                Ok((n, result)) if id == n => {
                    return Some(result.map_err(|_| "选择失败，请重试".to_string()))
                }
                Ok(_) => continue,
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(_) => {
                    // A startup failure arrives as Done before the picker channel
                    // closes. Active shares still need Done in the normal UI loop.
                    if !self.active.get() {
                        if let Ok(Err(reason)) = self.done.try_recv() {
                            return Some(Err(reason));
                        }
                    }
                    return Some(Err("共享进程已退出".into()));
                }
            }
        }
    }
    pub fn cancel(&self, id: u64) {
        let _ = self.command(Command::Cancel(id));
    }
    pub fn start(
        &self,
        a: &Account,
        selection: Option<u64>,
        peers: &[(u32, String, bool)],
        host: u32,
    ) -> io::Result<()> {
        if selection.is_some() != self.publish || self.active.get() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.foreground();
        self.command(Command::Start {
            selection,
            host,
            login: a.screen_login(),
            peers: ids(peers),
            volume: super::VOLUME.percent(),
        })?;
        self.host.set(host);
        self.active.set(true);
        super::worker_mark(if self.publish {
            "cast_start"
        } else {
            "watch_start"
        });
        Ok(())
    }
    pub fn switch(&self, id: u64) -> io::Result<()> {
        self.command(Command::Switch(id))
    }
    pub fn pause(&self) {
        let _ = self.command(Command::Pause(true));
    }
    pub fn resume(&self) {
        let _ = self.command(Command::Pause(false));
    }
    pub fn roster(&self, peers: &[(u32, String, bool)]) {
        if self.publish {
            let _ = self.command(Command::Roster(ids(peers)));
        }
    }
}
fn ids(peers: &[(u32, String, bool)]) -> Vec<u32> {
    peers.iter().map(|x| x.0).collect()
}
impl Drop for Remote {
    fn drop(&mut self) {
        if self.active.get() {
            super::worker_mark(if self.publish {
                "cast_stop"
            } else {
                "watch_stop"
            });
        }
        let _ = self.command(Command::Quit);
        let Some((mut child, guard)) = self.process.take() else {
            return;
        };
        // The last job handle also closes on parent exit/crash. Never wait for
        // a blocked driver or network read on the voice UI thread.
        let _ = thread::Builder::new().spawn(move || {
            use windows_sys::Win32::System::Threading::WaitForSingleObject;
            let exited = unsafe { WaitForSingleObject(child.as_raw_handle(), 1500) } == 0;
            drop(guard);
            let _ = child.wait();
            super::worker_mark(if exited {
                "worker_exited"
            } else {
                "worker_timeout"
            });
        });
    }
}
