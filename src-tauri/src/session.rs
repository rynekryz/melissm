use crate::{crypto, innertube::Track, queue::Repeat};
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

#[derive(Serialize, Deserialize, Clone)]
pub struct Session {
    pub version: u32,
    pub tracks: Vec<Track>,
    pub index: isize,
    pub prev: Vec<usize>,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub source: Option<String>,
    pub cont: Option<String>,
    pub position: f64,
}

fn path() -> PathBuf {
    let base = std::env::var("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/state"));
    base.join("melissm").join("session.bin")
}

impl Session {
    pub fn save(&self) {
        let Ok(json) = serde_json::to_vec(self) else { return };
        let p = path();
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = crypto::seal_file(&p, &json);
    }

    pub fn load() -> Option<Self> {
        let raw = crypto::open_file(&path())?;
        let mut s: Session = serde_json::from_slice(&raw).ok()?;
        if s.version != 1 || s.tracks.is_empty() || s.index < 0 || s.index as usize >= s.tracks.len() {
            return None;
        }
        if !s.position.is_finite() {
            s.position = 0.0;
        }
        s.position = s.position.max(0.0);
        let len = s.tracks.len();
        s.prev.retain(|i| *i < len);
        Some(s)
    }

    pub fn clear() {
        let _ = fs::remove_file(path());
    }
}
