//! Control messages for a single private pair of inherited pipes.
//! The parent never sends a password, and media never passes through here.
#![cfg_attr(not(windows), allow(dead_code))]
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io::{self, BufRead, Read, Write};

const PREFIX: &str = "@voice-screen-1 ";
const LIMIT: u64 = 64 * 1024;
#[derive(Serialize, Deserialize)]
pub struct Login {
    pub id: u32,
    pub token: String,
    pub channel: usize,
    pub host: String,
    pub quality: [u8; 2],
    pub sound: bool,
    pub upload_mbps: u8,
}
#[derive(Serialize, Deserialize)]
pub enum Command {
    Init(u32),
    Pick(u64, isize),
    Cancel(u64),
    Start {
        selection: Option<u64>,
        host: u32,
        login: Login,
        peers: Vec<u32>,
        volume: u8,
    },
    Switch(u64),
    Roster(Vec<u32>),
    Pause(bool),
    Quit,
}
#[derive(Serialize, Deserialize)]
pub enum Reply {
    Picked(u64, Result<Option<String>, ()>),
    Status(String),
    Volume(u8),
    Done(Result<(), String>),
}

pub fn send(mut pipe: impl Write, msg: &impl Serialize) -> io::Result<()> {
    let mut bytes = Vec::from(PREFIX);
    serde_json::to_writer(&mut bytes, msg)?;
    bytes.push(b'\n');
    if bytes.len() as u64 > LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    pipe.write_all(&bytes)?;
    pipe.flush()
}
pub fn receive<T: DeserializeOwned>(pipe: &mut impl BufRead) -> io::Result<T> {
    let mut line = Vec::new();
    loop {
        line.clear();
        if pipe.by_ref().take(LIMIT).read_until(b'\n', &mut line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if !line.ends_with(b"\n") {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // Existing encoder backends can print informational lines to stdout.
        if let Some(body) = line.strip_prefix(PREFIX.as_bytes()) {
            return Ok(serde_json::from_slice(body)?);
        }
    }
}

// Keep the previous selection on picker cancellation, never start a stale draft.

impl<T> Default for Selection<T> {
    fn default() -> Self {
        Self { selected: None }
    }
}
pub struct Selection<T> {
    selected: Option<(u64, T)>,
}
impl<T> Selection<T> {
    pub fn replace(&mut self, id: u64, item: T) {
        self.selected = Some((id, item));
    }
    pub fn take(&mut self, id: u64) -> Option<T> {
        if self.selected.as_ref()?.0 != id {
            return None;
        }
        self.selected.take().map(|(_, item)| item)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn subprocess_command_roundtrip() {
        use std::process::{Command as Process, Stdio};
        const MODE: &str = "VOICE_IPC_TEST_CHILD";
        if std::env::var_os(MODE).is_some() {
            let mut input = io::stdin().lock();
            assert!(
                matches!(receive(&mut input),Ok(Command::Init(pid)) if pid!=std::process::id())
            );
            let Ok(Command::Start {
                login,
                host,
                selection,
                peers,
                volume,
            }) = receive(&mut input)
            else {
                panic!("missing start")
            };
            assert_eq!(
                (
                    login.channel,
                    login.quality,
                    login.sound,
                    volume,
                    selection,
                    host
                ),
                (7, [108, 60], true, 90, Some(10), 0)
            );
            assert_eq!(login.upload_mbps, 8);
            assert_eq!(peers, [7, 9]);
            assert!(matches!(receive(&mut input), Ok(Command::Pause(true))));
            assert!(matches!(receive(&mut input),Ok(Command::Roster(v)) if v==[7]));
            assert!(matches!(receive(&mut input), Ok(Command::Pause(false))));
            assert!(matches!(receive(&mut input), Ok(Command::Switch(11))));
            assert!(matches!(receive(&mut input), Ok(Command::Quit)));
            assert!(receive::<Command>(&mut input).is_err());
            writeln!(io::stdout()).unwrap();
            send(io::stdout(), &Reply::Done(Ok(()))).unwrap();
            return;
        }
        let mut child = Process::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "screen_ipc::tests::subprocess_command_roundtrip",
                "--nocapture",
            ])
            .env(MODE, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipe = child.stdin.take().unwrap();
        let login = Login {
            id: 1,
            token: String::new(),
            channel: 7,
            host: "local".into(),
            quality: [108, 60],
            sound: true,
            upload_mbps: 8,
        };
        for cmd in [
            Command::Init(std::process::id()),
            Command::Start {
                login,
                selection: Some(10),
                host: 0,
                peers: vec![7, 9],
                volume: 90,
            },
            Command::Pause(true),
            Command::Roster(vec![7]),
            Command::Pause(false),
            Command::Switch(11),
            Command::Quit,
        ] {
            send(&mut pipe, &cmd).unwrap();
        }
        drop(pipe);
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        assert!(matches!(
            receive(&mut output.stdout.as_slice()),
            Ok(Reply::Done(Ok(())))
        ));
    }
    #[test]
    fn control_framing_survives_unicode_and_stdout_noise() {
        let mut data = b"codec diagnostic\r\n".to_vec();
        let title = "共享\n@voice-screen-1 \"Done\"";
        send(&mut data, &Reply::Picked(23, Ok(Some(title.into())))).unwrap();
        send(&mut data, &Reply::Volume(79)).unwrap();
        let mut r = data.as_slice();
        assert!(matches!(receive(&mut r),Ok(Reply::Picked(23,Ok(Some(s)))) if s==title));
        assert!(matches!(receive(&mut r), Ok(Reply::Volume(79))));
        assert!(receive::<Reply>(&mut r).is_err());
    }
    #[test]
    fn stale_or_replayed_selection_never_commits() {
        let mut s = Selection::default();
        s.replace(4, "old");
        s.replace(5, "new");
        assert_eq!(s.take(4), None);
        assert_eq!(s.take(5), Some("new"));
        assert_eq!(s.take(5), None);
    }
    #[test]
    fn reject_truncated_and_oversized_messages() {
        let mut line = vec![];
        send(&mut line, &Command::Switch(7)).unwrap();
        line.pop();
        assert!(receive::<Command>(&mut line.as_slice()).is_err());
        assert!(send(Vec::new(), &Reply::Status("x".repeat(LIMIT as usize))).is_err());
        assert!(receive::<Command>(&mut vec![0; LIMIT as usize].as_slice()).is_err());
    }
}
