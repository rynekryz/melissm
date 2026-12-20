use crate::innertube::Track;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    env, fs,
    io::{self, Read, Write},
    os::unix::{fs::MetadataExt, net::UnixStream},
    path::PathBuf,
    process,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Manager};

const APP_ID: &str = "1584120291288948798";
const ICON: &str = "https://raw.githubusercontent.com/rynekryz/melissm/main/icons/icon-512.png";
const MAX_FRAME: usize = 1024 * 1024;
const MAX_TEXT: usize = 128;
const LYRIC_PLACEHOLDER: &str = "♪♪♪";
const PUSH_INTERVAL: Duration = Duration::from_secs(15);
const LYRIC_INTERVAL: Duration = Duration::from_secs(5);
const CLEAR_DELAY: Duration = Duration::from_secs(5);
const RETRY_INTERVAL: Duration = Duration::from_secs(15);
const SEEK_TOLERANCE: f64 = 2.0;

static NONCE: AtomicU64 = AtomicU64::new(1);

enum Command {
    Refresh,
    Shutdown,
}

pub struct Discord {
    tx: Sender<Command>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl Discord {
    pub fn start(app: AppHandle) -> Self {
        let (tx, rx) = mpsc::channel();
        let join = thread::spawn(move || Worker::new(app, rx).run());
        Self { tx, join: Mutex::new(Some(join)) }
    }

    pub fn refresh(&self) {
        let _ = self.tx.send(Command::Refresh);
    }

    pub fn shutdown(&self) {
        let _ = self.tx.send(Command::Shutdown);
        if let Ok(mut guard) = self.join.lock() {
            if let Some(join) = guard.take() {
                let _ = join.join();
            }
        }
    }
}

#[derive(Clone)]
struct Snapshot {
    enabled: bool,
    id: String,
    title: String,
    artist: String,
    lyric: String,
    thumbnail: String,
    duration: f64,
    position: f64,
    playing: bool,
    profile: String,
}

struct Worker {
    app: AppHandle,
    rx: Receiver<Command>,
    conn: Option<Connection>,
    last: Option<Snapshot>,
    payload: Option<String>,
    pending: Option<Snapshot>,
    last_set: Option<Instant>,
    clear_at: Option<Instant>,
    next_heartbeat: Instant,
    next_retry: Instant,
    enabled: bool,
    warned: bool,
}

impl Worker {
    fn new(app: AppHandle, rx: Receiver<Command>) -> Self {
        let now = Instant::now();
        Self {
            app,
            rx,
            conn: None,
            last: None,
            payload: None,
            pending: None,
            last_set: None,
            clear_at: None,
            next_heartbeat: now,
            next_retry: now,
            enabled: true,
            warned: false,
        }
    }

    fn run(mut self) {
        loop {
            let wait = self.wait_time();
            match self.rx.recv_timeout(wait) {
                Ok(Command::Refresh) => self.refresh(),
                Ok(Command::Shutdown) => {
                    self.clear_now();
                    break;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.clear_now();
                    break;
                }
            }
            self.tick();
        }
    }

    fn wait_time(&self) -> Duration {
        let now = Instant::now();
        let mut wait = Duration::from_secs(1);
        if let Some(clear) = self.clear_at {
            wait = wait.min(clear.saturating_duration_since(now));
        } else if self.payload.is_some() {
            wait = wait.min(self.next_heartbeat.saturating_duration_since(now));
        } else if self.last.as_ref().map_or(false, |s| s.playing) {
            wait = wait.min(self.next_retry.saturating_duration_since(now));
        }
        wait
    }

    fn refresh(&mut self) {
        let Some(snapshot) = snapshot(&self.app) else { return };
        self.enabled = snapshot.enabled;
        if !self.enabled || snapshot.id.is_empty() {
            self.last = Some(snapshot);
            self.clear_now();
            return;
        }
        let previous = self.last.replace(snapshot.clone());
        let core_changed = match &previous {
            Some(prev) => {
                prev.id != snapshot.id
                    || prev.playing != snapshot.playing
                    || (snapshot.playing && (snapshot.position - prev.position).abs() > SEEK_TOLERANCE)
            }
            None => true,
        };
        let lyric_changed = previous.as_ref().map_or(false, |prev| prev.lyric != snapshot.lyric);
        if !snapshot.playing {
            self.pending = None;
            if self.payload.is_some() && self.clear_at.is_none() {
                self.clear_at = Some(Instant::now() + CLEAR_DELAY);
            }
            return;
        }
        self.clear_at = None;
        if !core_changed && !lyric_changed && self.payload.is_some() {
            return;
        }
        if !core_changed && lyric_changed {
            let ready = matches!(self.last_set, None)
                || self.last_set.is_some_and(|t| Instant::now().duration_since(t) >= LYRIC_INTERVAL);
            if !ready {
                self.pending = Some(snapshot);
                return;
            }
        }
        self.pending = None;
        self.set_activity(&snapshot);
    }

    fn tick(&mut self) {
        if !self.enabled {
            return;
        }
        let now = Instant::now();
        if let Some(clear) = self.clear_at {
            if now >= clear {
                self.clear_now();
                return;
            }
        }
        if self.pending.is_some()
            && (matches!(self.last_set, None) || self.last_set.is_some_and(|t| now.duration_since(t) >= LYRIC_INTERVAL))
        {
            if let Some(snapshot) = self.pending.take() {
                self.set_activity(&snapshot);
            }
        }
        if let Some(payload) = self.payload.clone() {
            if now >= self.next_heartbeat || (self.conn.is_none() && now >= self.next_retry) {
                self.send_payload(&payload);
                self.next_heartbeat = now + PUSH_INTERVAL;
            }
        } else if self.last.as_ref().map_or(false, |s| s.playing) && now >= self.next_retry {
            self.refresh();
        }
    }

    fn set_activity(&mut self, snapshot: &Snapshot) {
        let payload = activity_command(snapshot);
        self.payload = Some(payload.clone());
        self.last_set = Some(Instant::now());
        self.send_payload(&payload);
        self.next_heartbeat = Instant::now() + PUSH_INTERVAL;
    }

    fn send_payload(&mut self, payload: &str) {
        if self.conn.is_none() {
            if Instant::now() < self.next_retry {
                return;
            }
            match Connection::connect() {
                Ok(conn) => {
                    self.conn = Some(conn);
                    self.warned = false;
                }
                Err(e) => {
                    if !self.warned {
                        crate::log::line(&format!("discord connect failed: {e}"));
                        self.warned = true;
                    }
                    self.next_retry = Instant::now() + RETRY_INTERVAL;
                    return;
                }
            }
        }
        if let Some(conn) = self.conn.as_mut() {
            if let Err(e) = conn.set_activity(payload) {
                crate::log::line(&format!("discord update failed: {e}"));
                self.conn = None;
                self.next_retry = Instant::now() + RETRY_INTERVAL;
            }
        }
    }

    fn clear_now(&mut self) {
        self.pending = None;
        if let Some(conn) = self.conn.as_mut() {
            if let Err(e) = conn.clear() {
                crate::log::line(&format!("discord clear failed: {e}"));
            }
        }
        self.conn = None;
        self.payload = None;
        self.clear_at = None;
    }
}

struct Connection {
    stream: UnixStream,
}

impl Connection {
    fn connect() -> io::Result<Self> {
        let mut last_err = None;
        for path in socket_paths() {
            let stream = match UnixStream::connect(&path) {
                Ok(stream) => stream,
                Err(e) => {
                    last_err = Some(e);
                    continue;
                }
            };
            stream.set_write_timeout(Some(Duration::from_secs(3)))?;
            stream.set_read_timeout(Some(Duration::from_secs(3)))?;
            let mut conn = Self { stream };
            let handshake = json!({ "v": 1, "client_id": APP_ID }).to_string();
            if let Err(e) = conn.write(0, &handshake) {
                last_err = Some(e);
                continue;
            }
            match conn.read() {
                Ok((op, value)) => {
                    if op == 1 && value.get("evt").and_then(Value::as_str) != Some("ERROR") {
                        conn.stream.set_read_timeout(Some(Duration::from_millis(250)))?;
                        return Ok(conn);
                    }
                    last_err = Some(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("discord handshake failed: {value}"),
                    ));
                }
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, "discord ipc not found")))
    }

    fn write(&mut self, op: u32, payload: &str) -> io::Result<()> {
        let bytes = payload.as_bytes();
        if bytes.len() > MAX_FRAME {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "discord frame too large"));
        }
        let mut frame = Vec::with_capacity(8 + bytes.len());
        frame.extend_from_slice(&op.to_le_bytes());
        frame.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        frame.extend_from_slice(bytes);
        self.stream.write_all(&frame)
    }

    fn read(&mut self) -> io::Result<(u32, Value)> {
        let mut header = [0u8; 8];
        self.stream.read_exact(&mut header)?;
        let op = u32::from_le_bytes(header[..4].try_into().unwrap());
        let len = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
        if len > MAX_FRAME {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "discord frame too large"));
        }
        let mut data = vec![0u8; len];
        self.stream.read_exact(&mut data)?;
        let value = serde_json::from_slice(&data)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok((op, value))
    }

    fn set_activity(&mut self, payload: &str) -> io::Result<()> {
        self.write(1, payload)?;
        self.drain()
    }

    fn clear(&mut self) -> io::Result<()> {
        let payload = json!({
            "cmd": "SET_ACTIVITY",
            "args": { "pid": process::id(), "activity": Value::Null },
            "nonce": nonce()
        })
        .to_string();
        self.write(1, &payload)?;
        self.drain()
    }

    fn drain(&mut self) -> io::Result<()> {
        loop {
            match self.read() {
                Ok((op, value)) => {
                    if op == 1 && value.get("evt").and_then(Value::as_str) == Some("ERROR") {
                        crate::log::line(&format!("discord error: {value}"));
                    }
                }
                Err(e) if is_timeout(&e) => return Ok(()),
                Err(e) => return Err(e),
            }
        }
    }
}

fn is_timeout(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
}

fn snapshot(app: &AppHandle) -> Option<Snapshot> {
    let state = app.try_state::<crate::AppState>()?;
    let enabled = state.store.setting("discord_rp").as_deref() != Some("0");
    let track: Option<Track> = {
        let queue = state.queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.current().cloned()
    };
    let playing = state.info.lock().unwrap_or_else(|e| e.into_inner()).playing;
    let position = *state.position.lock().unwrap_or_else(|e| e.into_inner());
    let profile = state.store.setting("profile_name").unwrap_or_default();
    let (id, title, artist, thumbnail, duration, explicit) = match track {
        Some(track) => (
            track.id,
            track.title,
            track.artist,
            track.thumbnail,
            track.duration.max(0.0),
            track.explicit,
        ),
        None => (String::new(), String::new(), String::new(), String::new(), 0.0, false),
    };
    let stored = state.discord_lyric.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let lyric = if explicit || stored.0 != id { String::new() } else { stored.1 };
    let position = if duration > 0.0 {
        position.clamp(0.0, duration)
    } else {
        position.max(0.0)
    };
    Some(Snapshot {
        enabled,
        playing: playing && !id.is_empty(),
        id,
        title,
        artist,
        lyric,
        thumbnail,
        duration,
        position,
        profile,
    })
}

fn activity_command(snapshot: &Snapshot) -> String {
    let title = truncate(&snapshot.title, MAX_TEXT);
    let artist = if snapshot.artist.trim().is_empty() {
        "Unknown artist".to_string()
    } else {
        snapshot.artist.trim().to_string()
    };
    let profile = snapshot.profile.trim().trim_start_matches('@').trim();
    let name = if profile.is_empty() {
        "Melissm".to_string()
    } else {
        truncate(&format!("Melissm • @{profile}"), MAX_TEXT)
    };
    let state_text = truncate(&artist, MAX_TEXT);
    let now = unix_ms();
    let start = now.saturating_sub((snapshot.position.max(0.0) * 1000.0) as u64);
    let duration = (snapshot.duration.max(0.0) * 1000.0) as u64;
    let timestamps = if duration > 0 {
        json!({ "start": start, "end": start.saturating_add(duration) })
    } else {
        json!({ "start": start })
    };
    let thumbnail = snapshot.thumbnail.trim();
    let large_image = if thumbnail.is_empty() { ICON } else { thumbnail };
    let lyric = snapshot.lyric.trim();
    let large_text = if lyric.is_empty() { LYRIC_PLACEHOLDER.to_string() } else { truncate(lyric, MAX_TEXT) };
    let activity = json!({
        "type": 2,
        "name": name,
        "details": title,
        "state": state_text,
        "timestamps": timestamps,
        "assets": {
            "large_image": large_image,
            "large_text": large_text,
            "small_image": ICON,
            "small_text": "Melissm"
        },
        "buttons": [
            { "label": "Get Melissm", "url": "https://github.com/rynekryz/melissm" }
        ],
        "instance": true
    });
    json!({
        "cmd": "SET_ACTIVITY",
        "args": { "pid": process::id(), "activity": activity },
        "nonce": nonce()
    })
    .to_string()
}

fn truncate(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        value.to_string()
    } else {
        value.chars().take(max).collect()
    }
}

fn nonce() -> String {
    format!("{}", NONCE.fetch_add(1, Ordering::Relaxed))
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn socket_paths() -> Vec<PathBuf> {
    let mut runtime = Vec::new();
    if let Ok(dir) = env::var("XDG_RUNTIME_DIR") {
        if !dir.is_empty() {
            runtime.push(PathBuf::from(dir));
        }
    }
    if let Some(uid) = current_uid() {
        runtime.push(PathBuf::from(format!("/run/user/{uid}")));
    }
    let mut bases = runtime.clone();
    if let Ok(dir) = env::var("TMPDIR") {
        if !dir.is_empty() {
            bases.push(PathBuf::from(dir));
        }
    }
    bases.push(PathBuf::from("/tmp"));
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    let mut add = |path: PathBuf| {
        if seen.insert(path.clone()) {
            paths.push(path);
        }
    };
    for base in &bases {
        for i in 0..10 {
            add(base.join(format!("discord-ipc-{i}")));
        }
    }
    for base in &runtime {
        if let Ok(entries) = fs::read_dir(base) {
            for entry in entries.flatten() {
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    for i in 0..10 {
                        add(entry.path().join(format!("discord-ipc-{i}")));
                    }
                }
            }
        }
    }
    paths
}

fn current_uid() -> Option<u32> {
    fs::metadata("/proc/self").ok().map(|m| m.uid())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Snapshot {
        Snapshot {
            enabled: true,
            id: "abc".into(),
            title: "Song".into(),
            artist: "Artist".into(),
            lyric: "Current line".into(),
            thumbnail: String::new(),
            duration: 180.0,
            position: 30.0,
            playing: true,
            profile: String::new(),
        }
    }

    #[test]
    fn frame_activity() {
        let value: Value = serde_json::from_str(&activity_command(&sample())).unwrap();
        assert_eq!(value["cmd"].as_str(), Some("SET_ACTIVITY"));
        let activity = &value["args"]["activity"];
        assert_eq!(activity["type"].as_u64(), Some(2));
        assert_eq!(activity["name"].as_str(), Some("Melissm"));
        assert_eq!(activity["details"].as_str(), Some("Song"));
        assert_eq!(activity["state"].as_str(), Some("Artist"));
        assert_eq!(activity["assets"]["large_text"].as_str(), Some("Current line"));
        assert_eq!(activity["assets"]["large_image"].as_str(), Some(ICON));
        assert_eq!(activity["assets"]["small_text"].as_str(), Some("Melissm"));
        assert_eq!(activity["buttons"].as_array().map(|b| b.len()), Some(1));
        assert_eq!(activity["buttons"][0]["label"].as_str(), Some("Get Melissm"));
        assert_eq!(activity["buttons"][0]["url"].as_str(), Some("https://github.com/rynekryz/melissm"));
        assert_eq!(activity["instance"].as_bool(), Some(true));
    }

    #[test]
    fn profile_name_leads() {
        let mut snapshot = sample();
        snapshot.profile = "@Ryne".into();
        let value: Value = serde_json::from_str(&activity_command(&snapshot)).unwrap();
        let activity = &value["args"]["activity"];
        assert_eq!(activity["name"].as_str(), Some("Melissm • @Ryne"));
        assert_eq!(activity["details"].as_str(), Some("Song"));
        assert_eq!(activity["state"].as_str(), Some("Artist"));
    }

    #[test]
    fn empty_lyric_shows_placeholder() {
        let mut snapshot = sample();
        snapshot.lyric.clear();
        let value: Value = serde_json::from_str(&activity_command(&snapshot)).unwrap();
        assert_eq!(value["args"]["activity"]["assets"]["large_text"].as_str(), Some(LYRIC_PLACEHOLDER));
    }

    #[test]
    fn art_url_wins() {
        let mut snapshot = sample();
        snapshot.thumbnail = "https://example.com/art.jpg".into();
        let value: Value = serde_json::from_str(&activity_command(&snapshot)).unwrap();
        assert_eq!(value["args"]["activity"]["assets"]["large_image"].as_str(), Some("https://example.com/art.jpg"));
    }

    #[test]
    fn truncates_by_chars() {
        assert_eq!(truncate("abcdef", 3), "abc");
        assert_eq!(truncate("åäö", 2), "åä");
    }
}
