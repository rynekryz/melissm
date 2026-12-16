use crate::crypto;
use crate::innertube::Track;
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Mutex;

pub struct Store {
    conn: Mutex<Connection>,
    dirty: AtomicBool,
    last_ts: AtomicI64,
    work: PathBuf,
}

fn state_dir() -> PathBuf {
    let base = std::env::var("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/state"));
    base.join("melissm")
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct PlaylistMeta {
    pub id: i64,
    pub name: String,
    pub count: i64,
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct BackupPlaylist {
    pub id: i64,
    pub name: String,
    pub created_at: i64,
    pub tracks: Vec<Track>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct BackupLyric {
    pub id: String,
    pub text: String,
    pub updated_at: i64,
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct BackupData {
    pub settings: BTreeMap<String, String>,
    pub likes: Vec<Track>,
    pub history: Vec<Track>,
    pub playlists: Vec<BackupPlaylist>,
    pub lyrics: Vec<BackupLyric>,
    pub local: serde_json::Value,
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct Backup {
    pub app: String,
    pub version: u32,
    pub created_at: i64,
    pub data: BackupData,
}

fn tcols() -> &'static str {
    "id, title, artist, album, duration, thumbnail, artist_id, is_album, is_explicit"
}

fn row_track(r: &rusqlite::Row) -> rusqlite::Result<Track> {
    Ok(Track {
        id: r.get(0)?,
        title: r.get(1)?,
        artist: r.get(2)?,
        album: r.get(3)?,
        duration: r.get(4)?,
        thumbnail: r.get(5)?,
        artist_id: r.get(6)?,
        is_album: r.get::<_, i64>(7)? != 0,
        is_artist: false,
        is_playlist: false,
        is_video: false,
        is_profile: false,
        explicit: r.get::<_, i64>(8)? != 0,
    })
}

fn shift_up(tx: &rusqlite::Transaction<'_>, pid: i64, target: i64) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE playlist_tracks SET pos = pos + 1000000 WHERE pid = ? AND pos >= ?",
        params![pid, target],
    )?;
    tx.execute(
        "UPDATE playlist_tracks SET pos = pos - 999999 WHERE pid = ? AND pos >= ?",
        params![pid, target + 1000000],
    )?;
    Ok(())
}

fn shift_down(tx: &rusqlite::Transaction<'_>, pid: i64, removed: i64) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE playlist_tracks SET pos = pos + 1000000 WHERE pid = ? AND pos > ? AND pos < 1000000",
        params![pid, removed],
    )?;
    tx.execute(
        "UPDATE playlist_tracks SET pos = pos - 1000001 WHERE pid = ? AND pos >= ? AND pos < 2000000",
        params![pid, removed + 1000000],
    )?;
    Ok(())
}

impl Store {
    pub fn new() -> Self {
        let shm = std::path::Path::new("/dev/shm").is_dir();
        let work = if shm {
            PathBuf::from("/dev/shm/melissm")
        } else {
            state_dir()
        };
        let _ = fs::create_dir_all(&work);
        let _ = fs::create_dir_all(state_dir());
        let db = work.join("store.db");
        if !db.is_file() {
            if let Some(blob) = crypto::open_file(&state_dir().join("vault.bin")) {
                let _ = fs::write(&db, blob);
            }
        }
        let conn = match Connection::open(&db) {
            Ok(c) => c,
            Err(e) => {
                crate::log::line(&format!("store open failed: {e}"));
                let _ = fs::rename(&db, work.join("store.db.broken"));
                Connection::open(&db).unwrap_or_else(|e| {
                    crate::log::line(&format!("store reopen failed: {e}"));
                    Connection::open_in_memory().expect("in-memory store")
                })
            }
        };
        if let Err(e) = conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS likes(
                pos INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT UNIQUE NOT NULL, title TEXT, artist TEXT,
                album TEXT, duration REAL, thumbnail TEXT, artist_id TEXT, is_album INTEGER, is_explicit INTEGER DEFAULT 0);
            CREATE TABLE IF NOT EXISTS history(
                played_at INTEGER PRIMARY KEY, id TEXT, title TEXT, artist TEXT, album TEXT,
                duration REAL, thumbnail TEXT, artist_id TEXT, is_album INTEGER, is_explicit INTEGER DEFAULT 0,
                plays INTEGER DEFAULT 1);
            CREATE TABLE IF NOT EXISTS playlists(id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, created_at INTEGER);
            CREATE TABLE IF NOT EXISTS playlist_tracks(
                pid INTEGER, pos INTEGER, id TEXT, title TEXT, artist TEXT, album TEXT,
                duration REAL, thumbnail TEXT, artist_id TEXT, is_album INTEGER, is_explicit INTEGER DEFAULT 0, PRIMARY KEY(pid,pos));
            CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT);
            CREATE TABLE IF NOT EXISTS lyrics(id TEXT PRIMARY KEY, text TEXT NOT NULL, updated_at INTEGER);
            CREATE TABLE IF NOT EXISTS lyrics_cache(id TEXT PRIMARY KEY, json TEXT NOT NULL, updated_at INTEGER);
            CREATE TABLE IF NOT EXISTS cached_tracks(
                id TEXT PRIMARY KEY, title TEXT, artist TEXT, album TEXT, duration REAL,
                thumbnail TEXT, artist_id TEXT, is_album INTEGER, is_explicit INTEGER DEFAULT 0, cached_at INTEGER NOT NULL);",
        ) {
            crate::log::line(&format!("store schema failed: {e}"));
        }
        for table in ["likes", "history", "playlist_tracks"] {
            let _ = conn.execute(&format!("ALTER TABLE {table} ADD COLUMN is_explicit INTEGER DEFAULT 0"), []);
        }
        let _ = conn.execute("ALTER TABLE history ADD COLUMN plays INTEGER DEFAULT 1", []);
        let _ = conn.execute("DELETE FROM settings WHERE key IN ('fusion', 'fusion_ui', 'lyr_netease')", []);
        let _ = conn.execute("DELETE FROM lyrics_cache WHERE json LIKE '%\"provider\":\"NetEase\"%'", []);
        Self { conn: Mutex::new(conn), dirty: AtomicBool::new(false), last_ts: AtomicI64::new(0), work }
    }

    pub fn touch(&self) {
        self.dirty.store(true, Ordering::SeqCst);
    }

    pub fn save(&self) {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let snap = self.work.join("snap.db");
        let _ = fs::remove_file(&snap);
        let mut ok = false;
        if conn.execute("VACUUM INTO ?", params![snap.to_string_lossy()]).is_ok() {
            if let Ok(bytes) = fs::read(&snap) {
                if fs::create_dir_all(state_dir()).is_ok()
                    && crypto::seal_file(&state_dir().join("vault.bin"), &bytes).is_ok()
                {
                    ok = true;
                }
            }
            let _ = fs::remove_file(&snap);
        }
        if ok {
            self.dirty.store(false, Ordering::SeqCst);
        }
    }

    pub fn spawn_saver(self: std::sync::Arc<Self>) {
        std::thread::spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_secs(30));
            if self.dirty.load(Ordering::SeqCst) {
                self.save();
            }
        });
    }

    pub fn setting(&self, key: &str) -> Option<String> {
        self.conn
            .lock()
            .unwrap()
            .query_row("SELECT value FROM settings WHERE key = ?", params![key], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }

    pub fn set_setting(&self, key: &str, value: &str) {
        let _ = self.conn.lock().unwrap_or_else(|e| e.into_inner()).execute(
            "INSERT INTO settings(key, value) VALUES(?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        );
        self.touch();
    }

    pub fn likes(&self) -> Vec<Track> {
        self.conn
            .lock()
            .unwrap()
            .prepare(&format!("SELECT {} FROM likes ORDER BY pos DESC", tcols()))
            .and_then(|mut s| s.query_map([], row_track)?.collect())
            .unwrap_or_default()
    }

    pub fn like_toggle(&self, t: &Track) -> bool {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let liked: Option<i64> = conn
            .query_row("SELECT 1 FROM likes WHERE id = ?", params![t.id], |r| r.get(0))
            .optional()
            .ok()
            .flatten();
        let liked = if liked.is_some() {
            let _ = conn.execute("DELETE FROM likes WHERE id = ?", params![t.id]);
            false
        } else {
            let min: Option<i64> = conn.query_row("SELECT MIN(pos) FROM likes", [], |r| r.get(0)).ok();
            let pos = min.unwrap_or(0) - 1;
            let _ = conn.execute(
                "INSERT OR IGNORE INTO likes(pos, id, title, artist, album, duration, thumbnail, artist_id, is_album, is_explicit)
                 VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![pos, t.id, t.title, t.artist, t.album, t.duration, t.thumbnail, t.artist_id, t.is_album as i64, t.explicit as i64],
            );
            true
        };
        drop(conn);
        self.touch();
        liked
    }

    pub fn likes_clear(&self) {
        let _ = self.conn.lock().unwrap_or_else(|e| e.into_inner()).execute("DELETE FROM likes", []);
        self.touch();
    }

    pub fn history(&self) -> Vec<Track> {
        self.conn
            .lock()
            .unwrap()
            .prepare(&format!("SELECT {} FROM history ORDER BY played_at DESC LIMIT 200", tcols()))
            .and_then(|mut s| s.query_map([], row_track)?.collect())
            .unwrap_or_default()
    }

    pub fn history_push(&self, t: &Track) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as i64;
        let mut prev = self.last_ts.load(Ordering::SeqCst);
        let mut ts = now.max(prev + 1);
        while let Err(cur) = self.last_ts.compare_exchange(prev, ts, Ordering::SeqCst, Ordering::SeqCst) {
            prev = cur;
            ts = now.max(prev + 1);
        }
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let plays: i64 = conn
            .query_row("SELECT plays FROM history WHERE id = ?", params![t.id], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
            .unwrap_or(0)
            + 1;
        let _ = conn.execute("DELETE FROM history WHERE id = ?", params![t.id]);
        let _ = conn.execute(
            "INSERT OR REPLACE INTO history(played_at, id, title, artist, album, duration, thumbnail, artist_id, is_album, is_explicit, plays)
             VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                ts,
                t.id, t.title, t.artist, t.album, t.duration, t.thumbnail, t.artist_id, t.is_album as i64, t.explicit as i64, plays
            ],
        );
        let _ = conn.execute(
            "DELETE FROM history WHERE played_at NOT IN (SELECT played_at FROM history ORDER BY played_at DESC LIMIT 200)",
            [],
        );
        drop(conn);
        self.touch();
    }

    pub fn history_remove(&self, id: &str) {
        let _ = self.conn.lock().unwrap_or_else(|e| e.into_inner()).execute("DELETE FROM history WHERE id = ?", params![id]);
        self.touch();
    }

    pub fn history_clear(&self) {
        let _ = self.conn.lock().unwrap_or_else(|e| e.into_inner()).execute("DELETE FROM history", []);
        self.touch();
    }

    pub fn import(&self, likes: &[Track], history: &[Track]) {
        self.touch();
        for t in likes {
            let _ = self.conn.lock().unwrap_or_else(|e| e.into_inner()).execute(
                "INSERT OR IGNORE INTO likes(id, title, artist, album, duration, thumbnail, artist_id, is_album, is_explicit)
                 VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![t.id, t.title, t.artist, t.album, t.duration, t.thumbnail, t.artist_id, t.is_album as i64, t.explicit as i64],
            );
        }
        for t in history {
            self.history_push(t);
        }
    }

    pub fn playlists(&self) -> Vec<PlaylistMeta> {
        self.conn
            .lock()
            .unwrap()
            .prepare(
                "SELECT p.id, p.name, COUNT(t.id) FROM playlists p
                 LEFT JOIN playlist_tracks t ON t.pid = p.id GROUP BY p.id ORDER BY p.created_at DESC",
            )
            .and_then(|mut s| {
                s.query_map([], |r| {
                    Ok(PlaylistMeta { id: r.get(0)?, name: r.get(1)?, count: r.get(2)? })
                })?
                .collect()
            })
            .unwrap_or_default()
    }

    pub fn playlist_create(&self, name: &str) -> i64 {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let _ = conn.execute(
            "INSERT INTO playlists(name, created_at) VALUES(?, ?)",
            params![
                name,
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as i64
            ],
        );
        let id = conn.last_insert_rowid();
        drop(conn);
        self.touch();
        id
    }

    pub fn playlist_rename(&self, id: i64, name: &str) {
        let _ = self.conn.lock().unwrap_or_else(|e| e.into_inner()).execute("UPDATE playlists SET name = ? WHERE id = ?", params![name, id]);
        self.touch();
    }

    pub fn playlist_delete(&self, id: i64) {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let _ = conn.execute("DELETE FROM playlists WHERE id = ?", params![id]);
        let _ = conn.execute("DELETE FROM playlist_tracks WHERE pid = ?", params![id]);
        drop(conn);
        self.touch();
    }

    pub fn playlist_tracks(&self, pid: i64) -> Vec<Track> {
        self.conn
            .lock()
            .unwrap()
            .prepare(&format!("SELECT {} FROM playlist_tracks WHERE pid = ? ORDER BY pos", tcols()))
            .and_then(|mut s| s.query_map(params![pid], row_track)?.collect())
            .unwrap_or_default()
    }

    pub fn playlist_add(&self, pid: i64, t: &Track, after_id: Option<&str>) {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(tx) = conn.unchecked_transaction() else { return };
        let existing: Option<i64> = tx
            .query_row("SELECT pos FROM playlist_tracks WHERE pid = ? AND id = ?", params![pid, t.id], |r| r.get(0))
            .optional()
            .ok()
            .flatten();
        if let Some(p) = existing {
            if tx.execute("DELETE FROM playlist_tracks WHERE pid = ? AND pos = ?", params![pid, p]).is_err() {
                return;
            }
            if shift_down(&tx, pid, p).is_err() {
                return;
            }
        }
        let count: i64 = tx.query_row("SELECT COUNT(*) FROM playlist_tracks WHERE pid = ?", params![pid], |r| r.get(0)).unwrap_or(0);
        let target = after_id
            .and_then(|aid| {
                tx.query_row("SELECT pos FROM playlist_tracks WHERE pid = ? AND id = ?", params![pid, aid], |r| r.get(0))
                    .optional()
                    .ok()
                    .flatten()
            })
            .map(|p: i64| p + 1)
            .unwrap_or(count + 1)
            .min(count + 1);
        if shift_up(&tx, pid, target).is_err() {
            return;
        }
        if tx
            .execute(
                "INSERT INTO playlist_tracks(pid, pos, id, title, artist, album, duration, thumbnail, artist_id, is_album, is_explicit)
                 VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    pid,
                    target,
                    t.id,
                    t.title,
                    t.artist,
                    t.album,
                    t.duration,
                    t.thumbnail,
                    t.artist_id,
                    t.is_album as i64,
                    t.explicit as i64
                ],
            )
            .is_err()
        {
            return;
        }
        if tx.commit().is_ok() {
            drop(conn);
            self.touch();
        }
    }

    pub fn playlist_remove(&self, pid: i64, track_id: &str) {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(tx) = conn.unchecked_transaction() else { return };
        let pos: Option<i64> = tx
            .query_row("SELECT pos FROM playlist_tracks WHERE pid = ? AND id = ?", params![pid, track_id], |r| r.get(0))
            .optional()
            .ok()
            .flatten();
        if let Some(p) = pos {
            if tx.execute("DELETE FROM playlist_tracks WHERE pid = ? AND pos = ?", params![pid, p]).is_err() {
                return;
            }
            if shift_down(&tx, pid, p).is_err() {
                return;
            }
        }
        if pos.is_some() && tx.commit().is_ok() {
            drop(conn);
            self.touch();
        }
    }

    pub fn playlist_move(&self, pid: i64, from: usize, to: usize) -> bool {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(tx) = conn.unchecked_transaction() else { return false };
        let count: i64 = tx.query_row("SELECT COUNT(*) FROM playlist_tracks WHERE pid = ?", params![pid], |r| r.get(0)).unwrap_or(0);
        if from == to || from >= count as usize || to >= count as usize {
            return false;
        }
        let src = from as i64 + 1;
        let dst = to as i64 + 1;
        if tx
            .execute("UPDATE playlist_tracks SET pos = -1000000000 - pos WHERE pid = ? AND pos = ?", params![pid, src])
            .is_err()
        {
            return false;
        }
        if shift_down(&tx, pid, src).is_err() {
            return false;
        }
        if shift_up(&tx, pid, dst).is_err() {
            return false;
        }
        if tx
            .execute(
                "UPDATE playlist_tracks SET pos = ? WHERE pid = ? AND pos = -1000000000 - ?",
                params![dst, pid, src],
            )
            .is_err()
        {
            return false;
        }
        if tx.commit().is_ok() {
            drop(conn);
            self.touch();
            true
        } else {
            false
        }
    }

    pub fn custom_lyrics(&self, id: &str) -> Option<String> {
        self.conn
            .lock()
            .unwrap()
            .query_row("SELECT text FROM lyrics WHERE id = ?", params![id], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }

    pub fn save_custom_lyrics(&self, id: &str, text: &str) {
        let _ = self.conn.lock().unwrap_or_else(|e| e.into_inner()).execute(
            "INSERT INTO lyrics(id, text, updated_at) VALUES(?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET text = excluded.text, updated_at = excluded.updated_at",
            params![id, text, std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as i64],
        );
        self.touch();
    }

    pub fn delete_custom_lyrics(&self, id: &str) {
        let _ = self.conn.lock().unwrap_or_else(|e| e.into_inner()).execute("DELETE FROM lyrics WHERE id = ?", params![id]);
        self.touch();
    }

    pub fn cache_add(&self, t: &Track) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as i64;
        let _ = self.conn.lock().unwrap_or_else(|e| e.into_inner()).execute(
            "INSERT INTO cached_tracks(id, title, artist, album, duration, thumbnail, artist_id, is_album, is_explicit, cached_at)
             VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET title = excluded.title, artist = excluded.artist, album = excluded.album,
             duration = excluded.duration, thumbnail = excluded.thumbnail, artist_id = excluded.artist_id,
             is_album = excluded.is_album, is_explicit = excluded.is_explicit, cached_at = excluded.cached_at",
            params![t.id, t.title, t.artist, t.album, t.duration, t.thumbnail, t.artist_id, t.is_album as i64, t.explicit as i64, now],
        );
        self.touch();
    }

    pub fn cache_remove(&self, id: &str) {
        let _ = self.conn.lock().unwrap_or_else(|e| e.into_inner()).execute("DELETE FROM cached_tracks WHERE id = ?", params![id]);
        self.touch();
    }

    pub fn cache_clear(&self) {
        let _ = self.conn.lock().unwrap_or_else(|e| e.into_inner()).execute("DELETE FROM cached_tracks", []);
        self.touch();
    }

    pub fn cached_tracks(&self) -> Vec<Track> {
        self.conn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .prepare(&format!("SELECT {} FROM cached_tracks ORDER BY cached_at DESC", tcols()))
            .and_then(|mut s| s.query_map([], row_track)?.collect())
            .unwrap_or_default()
    }

    pub fn cached_entries(&self) -> Vec<(Track, i64)> {
        self.conn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .prepare(&format!("SELECT {}, cached_at FROM cached_tracks ORDER BY cached_at DESC", tcols()))
            .and_then(|mut s| {
                s.query_map([], |r| Ok((row_track(r)?, r.get::<_, i64>(9)?)))?
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn play_counts(&self) -> HashMap<String, i64> {
        self.conn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .prepare("SELECT id, plays FROM history")
            .and_then(|mut s| s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect())
            .unwrap_or_default()
    }

    pub fn cache_reconcile(&self, valid: &HashSet<String>) {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let rows: Vec<String> = conn
            .prepare("SELECT id FROM cached_tracks")
            .and_then(|mut s| s.query_map([], |r| r.get(0))?.collect())
            .unwrap_or_default();
        for id in rows {
            if !valid.contains(&id) {
                let _ = conn.execute("DELETE FROM cached_tracks WHERE id = ?", params![id]);
            }
        }
        for id in valid {
            for table in ["history", "likes", "playlist_tracks"] {
                let _ = conn.execute(
                    &format!(
                        "INSERT OR IGNORE INTO cached_tracks(id, title, artist, album, duration, thumbnail, artist_id, is_album, is_explicit, cached_at)
                         SELECT id, title, artist, album, duration, thumbnail, artist_id, is_album, is_explicit, CAST(strftime('%s','now') AS INTEGER) * 1000
                         FROM {table} WHERE id = ?"
                    ),
                    params![id],
                );
            }
        }
        drop(conn);
        self.touch();
    }

    pub fn backup_settings(&self) -> BTreeMap<String, String> {
        self.conn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .prepare("SELECT key, value FROM settings")
            .and_then(|mut s| s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect())
            .unwrap_or_default()
    }

    pub fn backup_playlists(&self) -> Vec<BackupPlaylist> {
        let lists: Vec<(i64, String, i64)> = self
            .conn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .prepare("SELECT id, name, created_at FROM playlists ORDER BY created_at DESC")
            .and_then(|mut s| s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect())
            .unwrap_or_default();
        lists
            .into_iter()
            .map(|(id, name, created_at)| BackupPlaylist { id, name, created_at, tracks: self.playlist_tracks(id) })
            .collect()
    }

    pub fn backup_lyrics(&self) -> Vec<BackupLyric> {
        self.conn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .prepare("SELECT id, text, updated_at FROM lyrics ORDER BY updated_at DESC")
            .and_then(|mut s| s.query_map([], |r| Ok(BackupLyric { id: r.get(0)?, text: r.get(1)?, updated_at: r.get(2)? }))?.collect())
            .unwrap_or_default()
    }

    pub fn restore(&self, data: &BackupData) {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(tx) = conn.unchecked_transaction() else {
            return;
        };
        for table in ["likes", "history", "playlists", "playlist_tracks", "settings", "lyrics"] {
            let _ = tx.execute(&format!("DELETE FROM {table}"), []);
        }
        let like_len = data.likes.len() as i64;
        for (i, t) in data.likes.iter().enumerate() {
            let _ = tx.execute(
                "INSERT OR REPLACE INTO likes(pos, id, title, artist, album, duration, thumbnail, artist_id, is_album, is_explicit)
                 VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![like_len - i as i64, t.id, t.title, t.artist, t.album, t.duration, t.thumbnail, t.artist_id, t.is_album as i64, t.explicit as i64],
            );
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as i64;
        for (i, t) in data.history.iter().enumerate() {
            let _ = tx.execute(
                "INSERT OR REPLACE INTO history(played_at, id, title, artist, album, duration, thumbnail, artist_id, is_album, is_explicit)
                 VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![now - i as i64, t.id, t.title, t.artist, t.album, t.duration, t.thumbnail, t.artist_id, t.is_album as i64, t.explicit as i64],
            );
        }
        for p in &data.playlists {
            let _ = tx.execute("INSERT OR REPLACE INTO playlists(id, name, created_at) VALUES(?, ?, ?)", params![p.id, p.name, p.created_at]);
            for (i, t) in p.tracks.iter().enumerate() {
                let _ = tx.execute(
                    "INSERT OR REPLACE INTO playlist_tracks(pid, pos, id, title, artist, album, duration, thumbnail, artist_id, is_album, is_explicit)
                     VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    params![p.id, i as i64 + 1, t.id, t.title, t.artist, t.album, t.duration, t.thumbnail, t.artist_id, t.is_album as i64, t.explicit as i64],
                );
            }
        }
        for l in &data.lyrics {
            let _ = tx.execute(
                "INSERT OR REPLACE INTO lyrics(id, text, updated_at) VALUES(?, ?, ?)",
                params![l.id, l.text, l.updated_at],
            );
        }
        for (k, v) in &data.settings {
            if matches!(k.as_str(), "lyr_netease" | "fusion" | "fusion_ui") {
                continue;
            }
            let _ = tx.execute(
                "INSERT OR REPLACE INTO settings(key, value) VALUES(?, ?)",
                params![k, v],
            );
        }
        if tx.commit().is_ok() {
            drop(conn);
            self.touch();
            self.save();
        }
    }

    pub fn cached_lyrics_any(&self, id: &str) -> Option<String> {
        self.conn
            .lock()
            .unwrap()
            .query_row("SELECT json FROM lyrics_cache WHERE id = ?", params![id], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }

    pub fn save_cached_lyrics(&self, id: &str, json: &str) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
        let _ = self.conn.lock().unwrap_or_else(|e| e.into_inner()).execute(
            "INSERT INTO lyrics_cache(id, json, updated_at) VALUES(?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET json = excluded.json, updated_at = excluded.updated_at",
            params![id, json, now],
        );
        self.touch();
    }
}
