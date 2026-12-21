use crate::{accounts::now, Result};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File},
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use voice_server::chat_wire::{self as wire, Answer, Line, Query, PAGE};

const TTL: u64 = 30 * 86400;
#[derive(Default)]
struct State {
    head: Option<u64>,
    recent: HashMap<u32, VecDeque<Instant>>,
}
pub struct Store {
    path: PathBuf,
    rooms: [Mutex<State>; 32],
}
fn date(t: u64) -> u64 {
    crate::resources::calendar(t).2
}
fn files(dir: &Path) -> Result<Vec<(u64, PathBuf)>> {
    let mut entries = Vec::new();
    if !dir.try_exists()? {
        return Ok(entries);
    }
    for file in fs::read_dir(dir)? {
        let file = file?;
        let name = file.file_name();
        if let Some(day) = name
            .to_str()
            .and_then(|s| s.strip_suffix(".jsonl"))
            .filter(|s| s.len() == 8)
            .and_then(|s| s.parse::<u64>().ok())
        {
            if file.file_type()?.is_file() {
                entries.push((day, file.path()));
            }
        }
    }
    entries.sort_unstable();
    Ok(entries)
}

// Read backwards in bounded blocks. A request never materializes a whole day's history.
fn page(dir: &Path, before: u64, time: u64) -> Result<Vec<Line>> {
    let mut rows = Vec::new();
    let oldest = time.saturating_sub(TTL);
    'days: for (day, path) in files(dir)?.into_iter().rev() {
        if day < date(oldest) {
            break;
        }
        let mut f = File::open(path)?;
        let mut pos = f.metadata()?.len();
        let mut buf = [0; 8192];
        let mut partial = Vec::new();
        while pos > 0 {
            let len = pos.min(buf.len() as u64) as usize;
            pos -= len as u64;
            f.seek(SeekFrom::Start(pos))?;
            f.read_exact(&mut buf[..len])?;
            for &b in buf[..len].iter().rev().chain((pos == 0).then_some(&b'\n')) {
                if b != b'\n' {
                    if partial.len() > 4096 {
                        return Err("oversize chat record".into());
                    }
                    partial.push(b);
                } else if !partial.is_empty() {
                    partial.reverse();
                    let line: Line = serde_json::from_slice(&partial)?;
                    partial.clear();
                    if line.time > oldest && (before == 0 || line.id < before) {
                        rows.push(line);
                        if rows.len() == PAGE {
                            break 'days;
                        }
                    }
                }
            }
        }
    }
    rows.reverse();
    Ok(rows)
}
fn expire(dir: &Path, time: u64) -> Result<()> {
    let cutoff = time.saturating_sub(TTL);
    let oldest = date(cutoff);
    for (day, path) in files(dir)? {
        if day < oldest {
            fs::remove_file(path)?;
            continue;
        }
        if day > oldest {
            break;
        }
        let temp = path.with_extension("trim");
        let mut out = File::create(&temp)?;
        let mut kept = 0;
        for line in BufReader::new(File::open(&path)?).lines() {
            let line = line?;
            if serde_json::from_str::<Line>(&line)?.time > cutoff {
                writeln!(out, "{line}")?;
                kept += 1;
            }
        }
        out.sync_all()?;
        if kept == 0 {
            fs::remove_file(path)?;
            fs::remove_file(temp)?;
        } else {
            fs::rename(temp, path)?;
        }
    }
    Ok(())
}
impl Store {
    pub fn open(root: &Path, active: bool) -> Arc<Self> {
        let store = Arc::new(Self {
            path: root.join("chat"),
            rooms: std::array::from_fn(|_| Mutex::default()),
        });
        if active {
            let weak = Arc::downgrade(&store);
            std::thread::spawn(move || loop {
                {
                    let Some(store) = weak.upgrade() else { break };
                    if store.sweep().is_err() {
                        eprintln!("chat retention cleanup failed")
                    }
                }
                std::thread::sleep(Duration::from_secs(3600));
            });
        }
        store
    }
    fn sweep(&self) -> Result<()> {
        if !self.path.try_exists()? {
            return Ok(());
        }
        for entry in fs::read_dir(&self.path)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if let Some(m) = s.parse::<usize>().ok().and_then(|ch| self.rooms.get(ch)) {
                let _guard = m.lock().unwrap();
                expire(&entry.path(), now())?;
            } else if s.starts_with("retired-") {
                expire(&entry.path(), now())?;
                if fs::read_dir(entry.path())?.next().is_none() {
                    fs::remove_dir(entry.path())?;
                }
            }
        }
        Ok(())
    }
    // Reusing a channel slot must never grant a new channel its predecessor's history.
    pub fn retire(&self, ch: usize) -> Result<()> {
        let mut state = self.rooms[ch].lock().unwrap();
        let dir = self.path.join(ch.to_string());
        if dir.try_exists()? {
            let suffix = u64::from_le_bytes(voice_server::random());
            fs::rename(dir, self.path.join(format!("retired-{ch}-{suffix}")))?;
        }
        *state = State::default();
        Ok(())
    }
    fn cursor(&self, ch: usize, state: &mut State) -> Result<u64> {
        if let Some(n) = state.head {
            return Ok(n);
        }
        let n = page(&self.path.join(ch.to_string()), 0, now())?
            .last()
            .map_or(0, |l| l.id);
        state.head = Some(n);
        Ok(n)
    }
    pub fn head(&self, ch: usize) -> Result<u64> {
        self.cursor(ch, &mut self.rooms[ch].lock().unwrap())
    }
    pub fn query(&self, ch: usize, id: u32, name: &str, query: Query) -> Answer {
        self.perform(ch, id, name, query)
            .unwrap_or_else(|_| Err("聊天记录暂不可用".into()))
    }
    fn perform(&self, ch: usize, id: u32, name: &str, query: Query) -> Result<Answer> {
        let mut state = self.rooms[ch].lock().unwrap();
        let dir = self.path.join(ch.to_string());
        match query {
            Query::Before(n) => Ok(Ok(page(&dir, n, now())?)),
            Query::Say(text) => {
                if !wire::valid(&text) {
                    return Ok(Err("请发送 1 至 500 字的单行文字".into()));
                }
                let recent = state.recent.entry(id).or_default();
                recent.retain(|t| t.elapsed() < Duration::from_secs(5));
                if recent.len() >= 8 {
                    return Ok(Err("发送太频繁，请稍后再试".into()));
                }
                recent.push_back(Instant::now());
                let seq = self
                    .cursor(ch, &mut state)?
                    .checked_add(1)
                    .ok_or("chat sequence overflow")?;
                let row = Line {
                    id: seq,
                    time: now(),
                    user: id,
                    name: name.into(),
                    text: text.trim().into(),
                };
                fs::create_dir_all(&dir)?;
                let mut bytes = serde_json::to_vec(&row)?;
                bytes.push(b'\n');
                let mut f = File::options()
                    .create(true)
                    .append(true)
                    .open(dir.join(format!("{}.jsonl", date(row.time))))?;
                let size = f.metadata()?.len();
                if let Err(e) = f.write_all(&bytes).and_then(|_| f.sync_data()) {
                    let _ = f.set_len(size);
                    return Err(e.into());
                }
                state.head = Some(seq);
                Ok(Ok(vec![row]))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn history_is_paginated_isolated_and_survives_restart() {
        let path = std::env::temp_dir().join(format!(
            "chat-{}",
            u64::from_le_bytes(voice_server::random())
        ));
        let db = Store::open(&path, false);
        for i in 1..=125 {
            let rows = db
                .query(0, i, "朋友", Query::Say(format!("{i}{}", "汉".repeat(480))))
                .unwrap();
            assert_eq!(rows[0].id, i as u64);
        }
        assert!(db.query(1, 1, "a", Query::Before(0)).unwrap().is_empty());
        assert!(db
            .query(0, 1, "a", Query::Say("无效\n内容".into()))
            .is_err());
        drop(db);
        let db = Store::open(&path, false);
        assert_eq!(db.head(0).unwrap(), 125);
        for (before, from, to) in [(0, 76, 125), (76, 26, 75), (26, 1, 25)] {
            let rows = db.query(0, 1, "a", Query::Before(before)).unwrap();
            assert_eq!(rows.first().unwrap().id, from);
            assert_eq!(rows.last().unwrap().id, to);
            assert_eq!(rows.len() as u64, to - from + 1);
        }
        db.retire(0).unwrap();
        assert_eq!(db.head(0).unwrap(), 0);
        assert!(db.query(0, 1, "a", Query::Before(0)).unwrap().is_empty());
        fs::remove_dir_all(path).unwrap();
    }
    #[test]
    fn utc_retention_trims_partial_days() {
        let dir = std::env::temp_dir().join(format!(
            "expiry-{}",
            u64::from_le_bytes(voice_server::random())
        ));
        fs::create_dir(&dir).unwrap();
        let now = 1_800_000_123;
        let cutoff = now - TTL;
        for (id, time) in [(1, cutoff - 86400), (2, cutoff), (3, cutoff + 1), (4, now)] {
            let f = dir.join(format!("{}.jsonl", date(time)));
            writeln!(
                File::options().create(true).append(true).open(f).unwrap(),
                "{}",
                serde_json::to_string(&Line {
                    id,
                    time,
                    user: 1,
                    name: "a".into(),
                    text: "消息".into()
                })
                .unwrap()
            )
            .unwrap();
        }
        assert_eq!(page(&dir, 0, now).unwrap().len(), 2);
        expire(&dir, now).unwrap();
        assert_eq!(files(&dir).unwrap().len(), 2);
        assert_eq!(page(&dir, 0, now - 86401).unwrap().len(), 2);
        expire(&dir, now + TTL).unwrap();
        assert!(files(&dir).unwrap().is_empty());
        fs::remove_dir(dir).unwrap();
    }
}
