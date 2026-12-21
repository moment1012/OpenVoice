//! V5 clients receive presence and a channel cursor, never message bodies, while collapsed.
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Broadcast {
    pub channel: usize,
    pub room: String,
    pub host: u32,
    pub name: String,
}
#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Feed {
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub aliases: std::collections::BTreeMap<u32, String>,
    pub streams: Vec<Broadcast>,
    pub head: u64,
}
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub id: u64,
    pub time: u64,
    pub user: u32,
    pub name: String,
    pub text: String,
}
#[derive(Debug, Serialize, Deserialize)]
pub enum Query {
    Before(u64),
    Say(String),
}
pub type Answer = Result<Vec<Line>, String>;
pub const PAGE: usize = 50;
pub fn valid(text: &str) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= 500
        && !text.chars().any(|c| {
            c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}')
        })
}
