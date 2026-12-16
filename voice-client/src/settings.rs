use serde_json::{json, Value};
use std::sync::atomic::Ordering::Relaxed;
use std::{collections::BTreeMap, fs, path::PathBuf};
use voice_client::volume::{GainMode, Volumes};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Close {
    Ask,
    Tray,
    Exit,
}
pub struct Settings {
    path: Option<PathBuf>,
    members: BTreeMap<String, BTreeMap<u32, u8>>,
    scope: Option<String>,
    pub close: Close,
    pub share_volume: u8,
    pub devices: [String; 2],
    pub levels: std::sync::Arc<Volumes>,
}
impl Settings {
    #[cfg(windows)]
    pub fn load(profile: &str) -> Self {
        let path = std::env::var_os("LOCALAPPDATA").map(|p| {
            PathBuf::from(p)
                .join("OpenVoice")
                .join(format!("{profile}.json"))
        });
        let data = path
            .as_ref()
            .and_then(|p| fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null);
        let mut result = Self::parse(data);
        result.path = path;
        result
    }
    fn parse(data: Value) -> Self {
        let close = match data["close"].as_str() {
            Some("tray") => Close::Tray,
            Some("exit") => Close::Exit,
            _ => Close::Ask,
        };
        let levels =
            Volumes::new(serde_json::from_value(data["levels"].clone()).unwrap_or([100, 100, 0]));
        if let Some(enabled) = data["echo"].as_bool() {
            levels.echo.store(enabled, Relaxed);
        }
        levels.set_fixed(serde_json::from_value(data["fixed_db"].clone()).unwrap_or(6));
        levels.set_mode(match data["gain_mode"].as_str() {
            Some("manual") => GainMode::Manual,
            _ => GainMode::Off,
        });
        Self {
            devices: serde_json::from_value(data["devices"].clone()).unwrap_or_default(),
            members: serde_json::from_value(data["members"].clone()).unwrap_or_default(),
            scope: None,
            path: None,
            close,
            share_volume: data["share_volume"].as_u64().unwrap_or(100).min(200) as u8,
            levels: std::sync::Arc::new(levels),
        }
    }
    pub fn select(&mut self, host: &str, id: u32) {
        let scope = format!("{}:{id}", host.to_ascii_lowercase());
        let saved = self.members.get(&scope);
        for peer in 1..=256 {
            self.levels
                .peer(peer)
                .unwrap()
                .set(saved.and_then(|m| m.get(&peer)).copied().unwrap_or(100));
        }
        self.scope = Some(scope);
    }
    pub fn set_peer(&mut self, id: u32, value: u8) {
        if let (Some(scope), Some(level)) = (&self.scope, self.levels.peer(id)) {
            level.set(value);
            self.members
                .entry(scope.clone())
                .or_default()
                .insert(id, level.percent());
        }
    }
    pub fn save(&self) -> std::io::Result<()> {
        let path = self.path.as_ref().ok_or(std::io::ErrorKind::NotFound)?;
        fs::create_dir_all(path.parent().unwrap())?;
        let close = match self.close {
            Close::Ask => "ask",
            Close::Tray => "tray",
            Close::Exit => "exit",
        };
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let mode = match self.levels.mode() {
            GainMode::Off => "off",
            GainMode::Manual => "manual",
        };
        fs::write(
            &tmp,
            json!({"share_volume":self.share_volume,"echo":self.levels.echo.load(Relaxed),"devices":self.devices,"levels":self.levels.values(),"close":close,"gain_mode":mode,"fixed_db":self.levels.fixed(),"members":self.members}).to_string(),
        )?;
        fs::rename(tmp, path)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn echo_defaults_on_and_respects_saved_choice() {
        for data in [
            Value::Null,
            json!({"levels":[80,90,0]}),
            json!({"echo":true}),
        ] {
            assert!(Settings::parse(data).levels.echo.load(Relaxed));
        }
        assert!(!Settings::parse(json!({"echo":false}))
            .levels
            .echo
            .load(Relaxed));
    }
    #[test]
    fn first_close_and_restored_settings() {
        let mut settings = Settings::parse(Value::Null);
        assert_eq!(settings.close, Close::Ask);
        assert_eq!(settings.levels.values(), [100, 100, 0]);
        assert_eq!(settings.levels.mode(), GainMode::Off);
        for legacy in [
            json!({"gain_mode":"auto","agc":[true,-20,24]}),
            json!({"agc":[true,-20,24]}),
            json!({"gain_mode":"unknown"}),
        ] {
            assert_eq!(Settings::parse(legacy).levels.mode(), GainMode::Off);
        }
        assert_eq!(
            Settings::parse(json!({"agc":[false,-20,24]})).levels.mode(),
            GainMode::Off
        );
        assert!(settings.levels.echo.load(Relaxed));
        settings.levels.set_mode(GainMode::Manual);
        settings.levels.set_fixed(11);
        assert_eq!(settings.devices, ["", ""]);
        settings.devices = ["mic-a".into(), "output-b".into()];
        settings.select("host", 1);
        settings.set_peer(2, 45);
        let path = std::env::temp_dir().join(format!("voice-prefs-{}.json", std::process::id()));
        settings.path = Some(path.clone());
        for mode in [Close::Tray, Close::Exit] {
            settings.close = mode;
            settings.levels.input.set(125);
            settings.levels.output.set(70);
            settings.levels.set_threshold(30);
            settings.share_volume = 137;
            settings.save().unwrap();
            let mut saved =
                Settings::parse(serde_json::from_slice(&fs::read(&path).unwrap()).unwrap());
            assert!(saved.levels.echo.load(Relaxed));
            assert_eq!(saved.levels.mode(), GainMode::Manual);
            assert_eq!(saved.levels.fixed(), 11);
            for (host, id, expected) in [("HOST", 1, 45), ("host", 3, 100), ("other", 1, 100)] {
                saved.select(host, id);
                assert_eq!(saved.levels.peer(2).unwrap().percent(), expected);
            }
            assert_eq!(saved.devices, settings.devices);
            assert_eq!(saved.close, mode);
            assert_eq!(saved.share_volume, 137);
            assert_eq!(saved.levels.values(), [125, 70, 30]);
        }
        fs::remove_file(path).unwrap();
    }
}
