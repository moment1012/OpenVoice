use crate::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex, RwLock},
};
use voice_server::{Room, Session};

#[derive(Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    pub name: String,
    pub capacity: usize,
    pub height: u16,
    pub fps: u16,
}
#[derive(Clone)]
pub struct Directory {
    pub renamed: Arc<RwLock<BTreeMap<u32, String>>>,
    pub chat: Arc<crate::chat::Store>,
    pub policy: Arc<crate::resources::Policy>,
    pub config: Arc<RwLock<Vec<Channel>>>,
    live: Arc<Mutex<BTreeMap<u32, (usize, Session)>>>,
}
impl Directory {
    pub fn load(path: &Path, required: bool) -> Result<Self> {
        let file = path.join("channels.json");
        let config: Vec<Channel> = if file.exists() {
            serde_json::from_slice(&std::fs::read(file)?)?
        } else {
            vec![Channel {
                name: "语音频道".into(),
                capacity: 32,
                height: 1080,
                fps: 60,
            }]
        };
        Self::validate(&config)?;
        Ok(Self {
            renamed: Default::default(),
            chat: crate::chat::Store::open(path, required),
            policy: crate::resources::Policy::open(path, required)?,
            config: Arc::new(RwLock::new(config)),
            live: Default::default(),
        })
    }
    fn validate(config: &[Channel]) -> Result<()> {
        if !(1..=32).contains(&config.len())
            || config.iter().enumerate().any(|(i, c)| {
                c.name.trim().is_empty()
                    || c.name.chars().count() > 24
                    || c.name.chars().any(char::is_control)
                    || config[..i].iter().any(|p| p.name == c.name)
                    || !(1..=32).contains(&c.capacity)
                    || !matches!(c.height, 720 | 1080)
                    || !matches!(c.fps, 30 | 60)
            })
        {
            return Err("invalid channels.json".into());
        }
        Ok(())
    }
    pub fn edit(&self, path: &Path, index: usize, value: &serde_json::Value) -> Result<bool> {
        let mut lock = self.config.write().unwrap();
        let mut next = lock.clone();
        if index > next.len() {
            return Ok(false);
        }
        if value.is_null() {
            if index == 0 || next.len() != index + 1 {
                return Ok(false);
            }
            next.pop();
        } else {
            let Ok(c) = serde_json::from_value::<Channel>(value.clone()) else {
                return Ok(false);
            };
            if index == next.len() {
                next.push(c)
            } else {
                next[index] = c
            }
        }
        if Self::validate(&next).is_err() {
            return Ok(false);
        }
        let tmp = path.join("channels.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&next)?)?;
        if index == lock.len() {
            self.chat.retire(index)?;
        }
        std::fs::rename(tmp, path.join("channels.json"))?;
        *lock = next;
        Ok(true)
    }
    pub fn refresh(&self, rooms: &[Room]) {
        let mut live = self.live.lock().unwrap();
        live.retain(|id, (index, sid)| rooms[*index].session(*id) == Some(*sid));
        for (i, r) in rooms.iter().enumerate() {
            for (id, sid) in r.sessions() {
                live.insert(id, (i, sid));
            }
        }
    }
    pub fn get(&self, id: u32) -> Option<(usize, Session)> {
        self.live.lock().unwrap().get(&id).copied()
    }
    pub fn list(&self) -> serde_json::Value {
        let config = self.config.read().unwrap();
        let live = self.live.lock().unwrap();
        serde_json::Value::Array(
            config
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let mut v = serde_json::json!(c);
                    v["online"] = serde_json::json!(live.values().filter(|x| x.0 == i).count());
                    v
                })
                .collect(),
        )
    }
}
