mod audio;
mod crypto;
mod cache;
mod discord;
mod innertube;
mod log;
mod lyrics;
#[cfg(target_os = "linux")]
mod mpris;
mod queue;
mod session;
mod store;
mod theming;

use audio::{Cmd, Event, Initial, Perf, Player};
use cache::Cache;
use innertube::{Track, Yt};
use lyrics::Lyrics;
use queue::{QueueState, Repeat, Snapshot};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    sync::atomic::{AtomicU64, Ordering},
    sync::Mutex,
    time::{Duration, Instant},
};
use store::Store;
use tauri::{
    menu::{CheckMenuItem, IsMenuItem, Menu, MenuItem},
    tray::TrayIcon,
    tray::TrayIconBuilder,
    AppHandle, Emitter, Manager, State, WindowEvent, Wry,
};
use theming::{SharedOpts, ThemeOpts};

const MAX_AUTO_QUEUE: usize = 1000;

#[derive(Clone, Copy, PartialEq)]
enum SleepMode {
    Off,
    Timed,
    Track,
}

struct SleepState {
    mode: SleepMode,
    gen: u64,
    deadline: Option<Instant>,
}

impl Default for SleepState {
    fn default() -> Self {
        Self { mode: SleepMode::Off, gen: 0, deadline: None }
    }
}

struct AppState {
    yt: Yt,
    player: Player,
    store: std::sync::Arc<Store>,
    cache: Cache,
    discord: discord::Discord,
    info: Mutex<PlayerInfo>,
    tray: Mutex<Option<TrayIcon>>,
    queue: Mutex<QueueState>,
    position: Mutex<f64>,
    quality: Mutex<String>,
    discord_lyric: Mutex<(String, String)>,
    tags: AtomicU64,
    preload_gen: AtomicU64,
    queue_gen: AtomicU64,
    restore: Mutex<Option<f64>>,
    sleep: Mutex<SleepState>,
}

#[derive(Clone, Serialize, Default)]
struct PlayerInfo {
    playing: bool,
    shuffle: bool,
    repeat: String,
    title: String,
    artist: String,
}

fn tray_menu(app: &AppHandle, info: &PlayerInfo) -> tauri::Result<Menu<Wry>> {
    let now = if info.title.is_empty() {
        "Nothing playing".to_string()
    } else if info.artist.is_empty() {
        format!("Now playing: {}", info.title)
    } else {
        format!("Now playing: {} - {}", info.title, info.artist)
    };
    let now = MenuItem::with_id(app, "now", now, false, None::<&str>)?;
    let show = MenuItem::with_id(app, "show", "Show", true, None::<&str>)?;
    let previous = MenuItem::with_id(app, "previous", "Previous", true, None::<&str>)?;
    let play = MenuItem::with_id(app, "play-pause", if info.playing { "Pause" } else { "Play" }, true, None::<&str>)?;
    let next = MenuItem::with_id(app, "next", "Next", true, None::<&str>)?;
    let shuffle = CheckMenuItem::with_id(app, "shuffle", "Shuffle", true, info.shuffle, None::<&str>)?;
    let repeat_label = match info.repeat.as_str() {
        "all" => "Repeat: all",
        "one" => "Repeat: one",
        _ => "Repeat: off",
    };
    let repeat = MenuItem::with_id(app, "repeat", repeat_label, true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let items: Vec<&dyn IsMenuItem<Wry>> =
        vec![&now, &show, &previous, &play, &next, &shuffle, &repeat, &quit];
    Menu::with_items(app, &items)
}

fn refresh_tray(app: &AppHandle) {
    let state = app.state::<AppState>();
    let info = state.info.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut tray = state.tray.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(tray) = tray.as_mut() {
        if let Ok(menu) = tray_menu(app, &info) {
            let _ = tray.set_menu(Some(menu));
        }
    }
}

fn save_session_now(app: &AppHandle) {
    let Some(state) = app.try_state::<AppState>() else { return };
    if state.store.setting("restore_queue").as_deref() == Some("0") {
        return;
    }
    let data = {
        let q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
        (
            q.tracks.clone(),
            q.index,
            q.prev.clone(),
            q.shuffle,
            q.repeat,
            q.source.clone(),
            q.cont.clone(),
            q.loading,
        )
    };
    let (tracks, index, prev, shuffle, repeat, source, cont, loading) = data;
    if tracks.is_empty() {
        session::Session::clear();
        return;
    }
    if index < 0 || index as usize >= tracks.len() {
        return;
    }
    let position = if loading {
        0.0
    } else {
        *state.position.lock().unwrap_or_else(|e| e.into_inner())
    };
    session::Session {
        version: 1,
        tracks,
        index,
        prev,
        shuffle,
        repeat,
        source,
        cont,
        position: if position.is_finite() { position.max(0.0) } else { 0.0 },
    }
    .save();
}

fn emit_queue(app: &AppHandle) {
    let state = app.state::<AppState>();
    let mut snap = state.queue.lock().unwrap_or_else(|e| e.into_inner()).snapshot();
    snap.position = *state.position.lock().unwrap_or_else(|e| e.into_inner());
    let _ = app.emit("queue-state", snap);
    save_session_now(app);
}

fn push_flags(app: &AppHandle) {
    let state = app.state::<AppState>();
    let (shuffle, repeat) = {
        let q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
        (q.shuffle, q.repeat.as_str().to_string())
    };
    {
        let mut info = state.info.lock().unwrap_or_else(|e| e.into_inner());
        info.shuffle = shuffle;
        info.repeat = repeat.clone();
    }
    refresh_tray(app);
    #[cfg(target_os = "linux")]
    mpris::update_flags(shuffle, repeat);
}

fn discord_refresh(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        state.discord.refresh();
    }
}

fn update_now_playing(app: &AppHandle, t: &Track) {
    let state = app.state::<AppState>();
    {
        let mut info = state.info.lock().unwrap_or_else(|e| e.into_inner());
        info.title = t.title.clone();
        info.artist = t.artist.clone();
    }
    refresh_tray(app);
    #[cfg(target_os = "linux")]
    mpris::update_track(t.title.clone(), t.artist.clone(), t.album.clone(), t.thumbnail.clone());
    discord_refresh(app);
}

fn update_artwork(app: AppHandle, t: Track) {
    let opts: State<SharedOpts> = app.state();
    let source_artwork = matches!(opts.lock().unwrap_or_else(|e| e.into_inner()).source, theming::Source::Artwork);
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let path = if let Some(p) = state.cache.art_plain(&t.id) {
            Some(p)
        } else if t.thumbnail.is_empty() {
            None
        } else {
            match state.yt.http.get(&t.thumbnail).send().await {
                Ok(r) if r.status().is_success() => match r.bytes().await {
                    Ok(bytes) => {
                        let _ = state.cache.store_art(&t.id, &bytes);
                        state.cache.art_plain(&t.id)
                    }
                    Err(_) => None,
                },
                _ => None,
            }
        };
        if !source_artwork {
            return;
        }
        theming::set_artwork(path);
        let opts: State<SharedOpts> = app.state();
        let snapshot = opts.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(palette) = tauri::async_runtime::spawn_blocking(move || theming::current(&snapshot))
            .await
            .ok()
            .flatten()
        {
            let _ = app.emit("theme-changed", palette);
        }
    });
}

async fn resolve_url(state: &AppState, id: &str, quality: &str) -> Result<(String, f64, String), String> {
    if state.cache.has_audio(id) {
        if let Some(path) = state.cache.audio_plain(id) {
            return Ok((format!("file://{path}"), 0.0, String::new()));
        }
    }
    let (url, dur, ua) = state.yt.resolve_stream(id, quality).await?;
    Ok((url, dur, ua.to_string()))
}

fn cache_enabled(store: &Store) -> bool {
    store.setting("cache_enabled").as_deref() != Some("0")
}

fn cache_limit(store: &Store) -> u64 {
    store
        .setting("cache_limit")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(cache::DEFAULT_AUDIO_CACHE)
}

fn cache_evictions(app: &AppHandle, cache: &Cache, store: &Store, evicted: Vec<String>) {
    for id in evicted {
        cache.remove(&id);
        store.cache_remove(&id);
        let _ = app.emit("cache-changed", (id, false));
    }
}

fn cache_track(
    app: AppHandle,
    http: reqwest::Client,
    cache: Cache,
    store: std::sync::Arc<Store>,
    track: Track,
    url: String,
    ua: String,
) {
    if url.starts_with("file:") || !cache_enabled(&store) {
        return;
    }
    log::line(&format!("cache start for {}", track.id));
    tauri::async_runtime::spawn(async move {
        let mut req = http
            .get(&url)
            .timeout(Duration::from_secs(120))
            .header(reqwest::header::ACCEPT, "*/*")
            .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9");
        if !ua.is_empty() {
            req = req.header(reqwest::header::USER_AGENT, ua);
        }
        match req.send().await {
            Ok(r) if r.status().is_success() => match r.bytes().await {
                Ok(bytes) => {
                    log::line(&format!("cache download for {}: {} bytes", track.id, bytes.len()));
                    match cache.store_audio(&track.id, &bytes, cache_limit(&store)) {
                        Ok(evicted) => {
                            cache_evictions(&app, &cache, &store, evicted);
                            store.cache_add(&track);
                            let _ = lyrics::fetch(&store, &http, &track.id, &track.title, &track.artist, &track.album, track.duration).await;
                            let _ = app.emit("cache-changed", (track.id.clone(), true));
                            log::line(&format!("cache saved for {}", track.id));
                        }
                        Err(e) => log::line(&format!("cache write failed for {}: {e}", track.id)),
                    }
                }
                Err(e) => log::line(&format!("cache body failed for {}: {e}", track.id)),
            },
            Ok(r) => log::line(&format!("cache failed for {}: {}", track.id, r.status())),
            Err(e) => log::line(&format!("cache failed for {}: {e}", track.id)),
        }
    });
}

async fn start_index(app: AppHandle, i: usize, push_history: bool) {
    let state = app.state::<AppState>();
    *state.restore.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *state.position.lock().unwrap_or_else(|e| e.into_inner()) = 0.0;
    let gen = state.queue_gen.fetch_add(1, Ordering::SeqCst) + 1;
    let t = {
        let mut q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
        let t = q.tracks.get(i).cloned();
        if t.is_some() {
            if push_history && q.index >= 0 && q.index != i as isize {
                let prev = q.index as usize;
                q.prev.push(prev);
                if q.prev.len() > 200 {
                    q.prev.remove(0);
                }
            }
            q.index = i as isize;
            q.expected_next = None;
            q.loading = true;
        }
        t
    };
    let Some(t) = t else { return; };
    emit_queue(&app);
    let quality = state.quality.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let resolved = resolve_url(&state, &t.id, &quality).await;
    if state.queue_gen.load(Ordering::SeqCst) != gen {
        return;
    }
    let (url, dur, ua) = match resolved {
        Ok(r) => r,
        Err(e) => {
            if state.queue_gen.load(Ordering::SeqCst) != gen {
                return;
            }
            log::line(&format!("resolve failed for {}: {e}", t.id));
            let mut q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.loading = false;
            drop(q);
            emit_queue(&app);
            let _ = app.emit("playback-failed", e);
            return;
        }
    };
    let duration = if dur > 0.0 { dur } else { t.duration };
    state.player.send(Cmd::Load { url: url.clone(), duration, ua: ua.clone() });
    if url.starts_with("file:") {
        state.store.cache_add(&t);
        state.cache.drop_plain(Some(&t.id));
    } else if !state.cache.has_audio(&t.id) {
        cache_track(app.clone(), state.yt.http.clone(), state.cache.clone(), state.store.clone(), t.clone(), url.clone(), ua.clone());
    }
    {
        let mut q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.loading = false;
    }
    emit_queue(&app);
    update_now_playing(&app, &t);
    state.store.history_push(&t);
    update_artwork(app.clone(), t.clone());
    preload_next(app.clone()).await;
}

async fn start_restored(app: AppHandle, index: usize, position: f64) {
    let state = app.state::<AppState>();
    *state.position.lock().unwrap_or_else(|e| e.into_inner()) = position;
    start_index(app.clone(), index, false).await;
    let state = app.state::<AppState>();
    if state.queue.lock().unwrap_or_else(|e| e.into_inner()).index == index as isize {
        state.player.send(Cmd::Seek(position));
        *state.position.lock().unwrap_or_else(|e| e.into_inner()) = position;
        save_session_now(&app);
    }
}

async fn adopt_index(app: AppHandle, i: usize, push_history: bool) {
    let state = app.state::<AppState>();
    let t = {
        let mut q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
        let t = q.tracks.get(i).cloned();
        if t.is_some() {
            if push_history && q.index >= 0 && q.index != i as isize {
                let prev = q.index as usize;
                q.prev.push(prev);
                if q.prev.len() > 200 {
                    q.prev.remove(0);
                }
            }
            q.index = i as isize;
            q.expected_next = None;
            q.loading = false;
        }
        t
    };
    let Some(t) = t else { return };
    emit_queue(&app);
    update_now_playing(&app, &t);
    state.store.history_push(&t);
    update_artwork(app.clone(), t.clone());
    preload_next(app.clone()).await;
}

async fn extend_radio(app: AppHandle) -> bool {
    let state = app.state::<AppState>();
    let hide = state.store.setting("hide_explicit").as_deref() == Some("1");
    let (cur, id) = {
        let q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
        match q.current() {
            Some(t) => (q.index, t.id.clone()),
            None => return false,
        }
    };
    let Ok(related) = state.yt.radio(&id).await else {
        return false;
    };
    let mut q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
    let room = MAX_AUTO_QUEUE.saturating_sub(q.tracks.len());
    let fresh: Vec<Track> = related
        .into_iter()
        .filter(|r| !(hide && r.explicit) && !q.tracks.iter().any(|t| t.id == r.id))
        .take(25.min(room))
        .collect();
    let added = fresh.len();
    q.tracks.extend(fresh);
    drop(q);
    if added == 0 {
        return false;
    }
    let _ = cur;
    emit_queue(&app);
    true
}

async fn advance(app: AppHandle, force: Option<usize>, manual: bool) {
    let state = app.state::<AppState>();
    let cur = {
        let q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.loading || q.tracks.is_empty() {
            return;
        }
        q.index
    };
    let next = match force {
        Some(i) => Some(i),
        None => {
            let peek = {
                let q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
                if manual {
                    q.peek_manual_next(cur.max(0) as usize)
                } else {
                    q.peek_next(cur.max(0) as usize)
                }
            };
            peek.or_else(|| None::<usize>)
        }
    };
    let autoload = state.store.setting("autoload").as_deref() != Some("0");
    let next = match next {
        Some(i) => Some(i),
        None => {
            let (last, repeat, src) = {
                let q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
                (cur as usize >= q.tracks.len().saturating_sub(1), q.repeat, q.source.clone())
            };
            if last && repeat == Repeat::Off {
                if src.is_some() {
                    if autoload && load_more_playlist(app.clone()).await {
                        Some(cur as usize + 1)
                    } else {
                        None
                    }
                } else if extend_radio(app.clone()).await {
                    Some(cur as usize + 1)
                } else {
                    None
                }
            } else {
                None
            }
        }
    };
    let Some(next) = next else {
        state.player.send(Cmd::Stop);
        {
            let mut info = state.info.lock().unwrap_or_else(|e| e.into_inner());
            info.playing = false;
        }
        refresh_tray(&app);
        discord_refresh(&app);
        return;
    };
    start_index(app.clone(), next, true).await;
}

async fn load_more_playlist(app: AppHandle) -> bool {
    let state = app.state::<AppState>();
    let hide = state.store.setting("hide_explicit").as_deref() == Some("1");
    let cont = state.queue.lock().unwrap_or_else(|e| e.into_inner()).cont.clone();
    let Some(token) = cont else { return false };
    let (fresh, next) = match state.yt.album_more(&token).await {
        Ok(r) => r,
        Err(_) => return false,
    };
    let mut q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
    let room = MAX_AUTO_QUEUE.saturating_sub(q.tracks.len());
    let added: Vec<Track> = fresh
        .into_iter()
        .filter(|r| !(hide && r.explicit) && !q.tracks.iter().any(|t| t.id == r.id))
        .take(50.min(room))
        .collect();
    let added_n = added.len();
    q.tracks.extend(added);
    q.cont = next;
    drop(q);
    emit_queue(&app);
    added_n > 0
}

async fn handle_ended(app: AppHandle, tag: u64, gapless: bool) {
    let state = app.state::<AppState>();
    let sleep_end = {
        let mut sl = state.sleep.lock().unwrap_or_else(|e| e.into_inner());
        if sl.mode == SleepMode::Track {
            sl.mode = SleepMode::Off;
            sl.deadline = None;
            sl.gen = sl.gen.wrapping_add(1);
            true
        } else {
            false
        }
    };
    if sleep_end {
        state.player.send(Cmd::Pause);
        let _ = app.emit("sleep-finished", ());
        return;
    }
    let (cur, repeat, expected) = {
        let q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
        (q.index, q.repeat, q.expected_next)
    };
    if repeat == Repeat::One {
        start_index(app.clone(), cur.max(0) as usize, false).await;
        return;
    }
    if gapless {
        if let Some((t, i)) = expected {
            if t == tag && (i as isize) != cur {
                adopt_index(app.clone(), i, true).await;
                return;
            }
        }
        advance(app, None, false).await;
        return;
    }
    advance(app, None, false).await;
}

async fn preload_next(app: AppHandle) {
    let state = app.state::<AppState>();
    let gen = state.preload_gen.fetch_add(1, Ordering::SeqCst) + 1;
    if state.sleep.lock().unwrap_or_else(|e| e.into_inner()).mode == SleepMode::Track {
        let mut q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.expected_next = None;
        drop(q);
        state.player.send(Cmd::CancelPreload);
        return;
    }
    let next = {
        let q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
        let cur = q.index;
        if cur < 0 {
            state.player.send(Cmd::CancelPreload);
            return;
        }
        q.peek_next(cur as usize).map(|i| {
            let tag = state.tags.fetch_add(1, Ordering::SeqCst) + 1;
            (cur, tag, i)
        })
    };
    let Some((cur, tag, idx)) = next else {
        let mut q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.expected_next = None;
        state.player.send(Cmd::CancelPreload);
        return;
    };
    let id = state.queue.lock().unwrap_or_else(|e| e.into_inner()).tracks.get(idx).map(|t| t.id.clone());
    let Some(id) = id else { return };
    let quality = state.quality.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Ok((url, _dur, ua)) = resolve_url(&state, &id, &quality).await else {
        if state.preload_gen.load(Ordering::SeqCst) == gen {
            let mut q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.expected_next = None;
            state.player.send(Cmd::CancelPreload);
        }
        return;
    };
    if state.preload_gen.load(Ordering::SeqCst) != gen {
        return;
    }
    {
        let mut q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.index != cur {
            return;
        }
        q.expected_next = Some((tag, idx));
    }
    state.player.send(Cmd::Preload { url, ua, tag });
}

fn skip_prev(app: &AppHandle) {
    let state = app.state::<AppState>();
    let pos = *state.position.lock().unwrap_or_else(|e| e.into_inner());
    if pos > 4.0 {
        let state = app.state::<AppState>();
        *state.position.lock().unwrap_or_else(|e| e.into_inner()) = 0.0;
        state.player.send(Cmd::Seek(0.0));
        discord_refresh(app);
        return;
    }
    let target = {
        let mut q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
        let cur = q.index;
        q.expected_next = None;
        let mut found = None;
        while let Some(i) = q.prev.pop() {
            if (i as isize) != cur {
                found = Some(i as isize);
                break;
            }
        }
        found.or_else(|| {
            if q.shuffle {
                None
            } else if cur > 0 {
                Some(cur - 1)
            } else if q.repeat == Repeat::All && !q.tracks.is_empty() {
                Some(q.tracks.len() as isize - 1)
            } else {
                None
            }
        })
    };
    if let Some(i) = target {
        tauri::async_runtime::spawn(start_index(app.clone(), i as usize, false));
    }
}

fn toggle_play(app: &AppHandle) {
    let state = app.state::<AppState>();
    if state.info.lock().unwrap_or_else(|e| e.into_inner()).playing {
        state.player.send(Cmd::Pause);
        save_session_now(app);
        return;
    }
    let pending = state.restore.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(pos) = pending {
        let idx = state.queue.lock().unwrap_or_else(|e| e.into_inner()).index;
        if idx >= 0 {
            let a = app.clone();
            tauri::async_runtime::spawn(async move { start_restored(a, idx as usize, pos).await });
            return;
        }
    }
    state.player.send(Cmd::Resume);
}

fn resume_playback(app: &AppHandle) {
    let state = app.state::<AppState>();
    let pending = state.restore.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(pos) = pending {
        let idx = state.queue.lock().unwrap_or_else(|e| e.into_inner()).index;
        if idx >= 0 {
            let a = app.clone();
            tauri::async_runtime::spawn(async move { start_restored(a, idx as usize, pos).await });
            return;
        }
    }
    state.player.send(Cmd::Resume);
}

fn toggle_shuffle(app: &AppHandle) {
    let state = app.state::<AppState>();
    {
        let mut q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.shuffle = !q.shuffle;
        q.expected_next = None;
        state.store.set_setting("shuffle", if q.shuffle { "1" } else { "0" });
    }
    state.player.send(Cmd::CancelPreload);
    push_flags(app);
    emit_queue(&app);
    tauri::async_runtime::spawn(preload_next(app.clone()));
}

fn cycle_repeat(app: &AppHandle) {
    let state = app.state::<AppState>();
    {
        let mut q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.repeat = match q.repeat {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        };
        q.expected_next = None;
        state.store.set_setting("repeat", q.repeat.as_str());
    }
    state.player.send(Cmd::CancelPreload);
    push_flags(app);
    emit_queue(&app);
    tauri::async_runtime::spawn(preload_next(app.clone()));
}

fn reschedule_preload(app: &AppHandle) {
    tauri::async_runtime::spawn(preload_next(app.clone()));
}

pub fn native_action(app: &AppHandle, action: &str) {
    match action {
        "play" => resume_playback(app),
        "pause" => {
            app.state::<AppState>().player.send(Cmd::Pause);
            save_session_now(app);
        }
        "play-pause" => toggle_play(app),
        "next" => {
            let a = app.clone();
            tauri::async_runtime::spawn(async move { advance(a, None, true).await });
        }
        "previous" => skip_prev(app),
        "shuffle" => toggle_shuffle(app),
        "repeat" => cycle_repeat(app),
        s => {
            if let Some(v) = s.strip_prefix("seek:") {
                if let Ok(t) = v.parse::<f64>() {
                    let t = t.max(0.0);
                    let state = app.state::<AppState>();
                    *state.position.lock().unwrap_or_else(|e| e.into_inner()) = t;
                    state.player.send(Cmd::Seek(t));
                    discord_refresh(app);
                }
            } else if let Some(v) = s.strip_prefix("volume:") {
                if let Ok(x) = v.parse::<f64>() {
                    let x = x.clamp(0.0, 1.0);
                    app.state::<AppState>().player.send(Cmd::Volume(x as f32));
                    app.state::<AppState>().store.set_setting("volume", &x.to_string());
                    #[cfg(target_os = "linux")]
                    mpris::update_volume(x);
                }
            }
        }
    }
}

#[tauri::command]
async fn search(state: State<'_, AppState>, query: String) -> Result<Vec<Track>, String> {
    state.yt.search(&query).await
}

#[tauri::command]
async fn suggestions(state: State<'_, AppState>, input: String) -> Result<Vec<String>, String> {
    state.yt.suggestions(&input).await
}

#[tauri::command]
async fn search_sections(
    state: State<'_, AppState>,
    query: String,
    filter: String,
) -> Result<Vec<innertube::SearchSection>, String> {
    state.yt.search_sections(&query, &filter).await
}

#[tauri::command]
async fn home(state: State<'_, AppState>) -> Result<Vec<innertube::Section>, String> {
    state.yt.home().await
}

#[tauri::command]
async fn playlists_for_you(state: State<'_, AppState>, query: String) -> Result<Vec<innertube::Track>, String> {
    state.yt.playlists(&query).await
}

#[tauri::command]
async fn album(state: State<'_, AppState>, id: String) -> Result<innertube::AlbumPage, String> {
    state.yt.album(&id).await
}

#[tauri::command]
async fn album_more(state: State<'_, AppState>, token: String) -> Result<(Vec<innertube::Track>, Option<String>), String> {
    state.yt.album_more(&token).await
}

#[tauri::command]
async fn artist(state: State<'_, AppState>, id: String) -> Result<innertube::ArtistPage, String> {
    state.yt.artist(&id).await
}

#[tauri::command]
fn set_hide_explicit(state: State<'_, AppState>, enabled: bool) {
    state.store.set_setting("hide_explicit", if enabled { "1" } else { "0" });
}

#[tauri::command]
fn open_external(url: String) -> Result<(), String> {
    if url != "https://github.com/rynekryz/melissm" && url != "https://clashgram.org" && url != "https://clashgram.org/" {
        return Err("blocked".into());
    }
    std::process::Command::new("xdg-open")
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
fn get_queue(state: State<'_, AppState>) -> Snapshot {
    let mut snap = state.queue.lock().unwrap_or_else(|e| e.into_inner()).snapshot();
    snap.position = *state.position.lock().unwrap_or_else(|e| e.into_inner());
    snap
}

#[tauri::command]
async fn load_more_queue(app: AppHandle) -> Result<bool, String> {
    if load_more_playlist(app.clone()).await {
        return Ok(true);
    }
    Ok(extend_radio(app).await)
}

#[tauri::command]
async fn play_tracks(
    app: AppHandle,
    tracks: Vec<Track>,
    index: usize,
    src: Option<String>,
    cont: Option<String>,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    if tracks.is_empty() {
        return Err("empty queue".into());
    }
    {
        let mut q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.tracks = tracks;
        q.index = -1;
        q.prev.clear();
        q.expected_next = None;
        q.source = src;
        q.cont = cont;
    }
    state.player.send(Cmd::CancelPreload);
    emit_queue(&app);
    start_index(app.clone(), index, false).await;
    Ok(())
}

#[tauri::command]
async fn play_radio(app: AppHandle, track: Track) -> Result<(), String> {
    let state = app.state::<AppState>();
    {
        let mut q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.tracks = vec![track];
        q.index = -1;
        q.prev.clear();
        q.expected_next = None;
        q.source = None;
        q.cont = None;
    }
    state.player.send(Cmd::CancelPreload);
    emit_queue(&app);
    start_index(app.clone(), 0, false).await;
    tauri::async_runtime::spawn(extend_radio(app.clone()));
    Ok(())
}

#[tauri::command]
async fn play_at(app: AppHandle, index: usize) -> Result<(), String> {
    let state = app.state::<AppState>();
    let pending = state.restore.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(pos) = pending {
        let same = {
            let q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.index == index as isize && q.tracks.get(index).is_some()
        };
        if same {
            start_restored(app.clone(), index, pos).await;
            return Ok(());
        }
    }
    advance(app.clone(), Some(index), false).await;
    Ok(())
}

#[tauri::command]
async fn skip_next(app: AppHandle) -> Result<(), String> {
    advance(app.clone(), None, true).await;
    Ok(())
}

#[tauri::command]
fn skip_prev_cmd(app: AppHandle) {
    skip_prev(&app);
}

#[tauri::command]
fn toggle_play_cmd(app: AppHandle) {
    toggle_play(&app);
}

#[tauri::command]
fn pause(app: AppHandle, state: State<'_, AppState>) {
    state.player.send(Cmd::Pause);
    save_session_now(&app);
}

#[tauri::command]
fn resume(app: AppHandle) {
    resume_playback(&app);
}

#[tauri::command]
fn seek(app: AppHandle, state: State<'_, AppState>, seconds: f64) {
    let t = seconds.max(0.0);
    *state.position.lock().unwrap_or_else(|e| e.into_inner()) = t;
    state.player.send(Cmd::Seek(t));
    save_session_now(&app);
    discord_refresh(&app);
}

#[tauri::command]
fn volume(state: State<'_, AppState>, value: f32) {
    let v = value.clamp(0.0, 1.0);
    state.player.send(Cmd::Volume(v));
    state.store.set_setting("volume", &v.to_string());
    #[cfg(target_os = "linux")]
    mpris::update_volume(v as f64);
}

#[tauri::command]
fn toggle_shuffle_cmd(app: AppHandle) {
    toggle_shuffle(&app);
}

#[tauri::command]
fn cycle_repeat_cmd(app: AppHandle) {
    cycle_repeat(&app);
}

#[tauri::command]
fn set_window_visible(state: State<'_, AppState>, visible: bool) {
    state.player.send(Cmd::Visible(visible));
}

#[tauri::command]
fn set_quality(app: AppHandle, state: State<'_, AppState>, quality: String) {
    *state.quality.lock().unwrap_or_else(|e| e.into_inner()) = quality.clone();
    state.store.set_setting("quality", &quality);
    discord_refresh(&app);
}

#[tauri::command]
fn set_discord_rp(state: State<'_, AppState>, enabled: bool) {
    state.store.set_setting("discord_rp", if enabled { "1" } else { "0" });
    state.discord.refresh();
}

#[tauri::command]
fn discord_set_lyric(app: AppHandle, state: State<'_, AppState>, id: String, text: String) {
    let mut stored = state.discord_lyric.lock().unwrap_or_else(|e| e.into_inner());
    if stored.0 == id && stored.1 == text {
        return;
    }
    *stored = (id, text);
    drop(stored);
    discord_refresh(&app);
}

#[tauri::command]
fn discord_get_lyric(state: State<'_, AppState>, id: String) -> String {
    let stored = state.discord_lyric.lock().unwrap_or_else(|e| e.into_inner());
    if stored.0 == id {
        stored.1.clone()
    } else {
        String::new()
    }
}

#[tauri::command]
fn set_profile_name(state: State<'_, AppState>, name: String) {
    let name = name.trim().trim_start_matches('@').trim();
    state.store.set_setting("profile_name", name);
    state.discord.refresh();
}

#[tauri::command]
fn get_settings(state: State<'_, AppState>) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for key in [
        "volume", "speed", "pitch", "eq", "quality", "crossfade", "shuffle", "repeat", "autoload",
        "visualizer", "perf", "cache_enabled", "cache_limit", "auto_clean", "auto_clean_days",
        "lyr_lrclib", "lyr_lastwave", "lyrics_offset", "panel_close", "restore_queue", "reverb",
        "discord_rp",
    ] {
        m.insert(key.to_string(), state.store.setting(key).unwrap_or_default());
    }
    m
}

#[tauri::command]
fn set_speed(state: State<'_, AppState>, value: f64) {
    state.player.set_speed(value);
    state.store.set_setting("speed", &value.to_string());
}

#[tauri::command]
fn set_pitch(state: State<'_, AppState>, value: f64) {
    state.player.set_pitch(value);
    state.store.set_setting("pitch", &value.to_string());
}

#[tauri::command]
fn set_reverb(state: State<'_, AppState>, value: f64) {
    let v = value.clamp(0.0, 1.0);
    state.player.set_reverb(v);
    state.store.set_setting("reverb", &v.to_string());
}

#[tauri::command]
fn set_eq(state: State<'_, AppState>, band: u32, gain: f64) {
    if band >= 10 {
        return;
    }
    state.player.set_eq(band, gain);
    let mut eq: Vec<f64> = state
        .store
        .setting("eq")
        .and_then(|v| serde_json::from_str::<Vec<f64>>(&v).ok())
        .unwrap_or_else(|| vec![0.0; 10]);
    if eq.len() != 10 {
        eq = vec![0.0; 10];
    }
    eq[band as usize % 10] = gain;
    state.store.set_setting("eq", &serde_json::to_string(&eq).unwrap_or_default());
}

#[tauri::command]
fn set_crossfade(state: State<'_, AppState>, seconds: u32) {
    state.player.send(Cmd::Fade(seconds.clamp(0, 15)));
    state.store.set_setting("crossfade", &seconds.to_string());
}

#[tauri::command]
fn set_autoload(state: State<'_, AppState>, enabled: bool) {
    state.store.set_setting("autoload", if enabled { "1" } else { "0" });
}

#[tauri::command]
fn set_restore_queue(state: State<'_, AppState>, enabled: bool) {
    state.store.set_setting("restore_queue", if enabled { "1" } else { "0" });
    if !enabled {
        *state.restore.lock().unwrap_or_else(|e| e.into_inner()) = None;
        session::Session::clear();
    }
}

#[tauri::command]
fn set_sleep_timer(app: AppHandle, state: State<'_, AppState>, minutes: Option<u32>, end_of_track: bool) {
    let mode = if end_of_track {
        SleepMode::Track
    } else if let Some(m) = minutes {
        if m == 0 {
            SleepMode::Off
        } else {
            SleepMode::Timed
        }
    } else {
        SleepMode::Off
    };
    let (gen, deadline, was_track) = {
        let mut sl = state.sleep.lock().unwrap_or_else(|e| e.into_inner());
        let was_track = sl.mode == SleepMode::Track;
        sl.gen = sl.gen.wrapping_add(1);
        sl.mode = mode;
        let deadline = minutes
            .filter(|_| mode == SleepMode::Timed)
            .map(|m| Instant::now() + Duration::from_secs(u64::from(m.clamp(1, 24 * 60)) * 60));
        sl.deadline = deadline;
        (sl.gen, deadline, was_track)
    };
    state.player.send(Cmd::SleepFade(0.0));
    if mode == SleepMode::Track {
        state.preload_gen.fetch_add(1, Ordering::SeqCst);
        state.player.send(Cmd::CancelPreload);
        let mut q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.expected_next = None;
    } else if was_track {
        reschedule_preload(&app);
    }
    if mode == SleepMode::Timed {
        if deadline.is_some() {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let fade = Duration::from_secs(5);
                loop {
                    let remaining = {
                        let Some(state) = app.try_state::<AppState>() else { return };
                        let sl = state.sleep.lock().unwrap_or_else(|e| e.into_inner());
                        if sl.gen != gen || sl.mode != SleepMode::Timed {
                            return;
                        }
                        sl.deadline.map(|d| d.saturating_duration_since(Instant::now()))
                    };
                    let Some(remaining) = remaining else { return };
                    if remaining <= fade {
                        break;
                    }
                    tokio::time::sleep((remaining - fade).min(Duration::from_secs(1))).await;
                }
                let Some(state) = app.try_state::<AppState>() else { return };
                let fire = {
                    let mut sl = state.sleep.lock().unwrap_or_else(|e| e.into_inner());
                    if sl.gen == gen && sl.mode == SleepMode::Timed {
                        sl.mode = SleepMode::Off;
                        sl.deadline = None;
                        true
                    } else {
                        false
                    }
                };
                if fire {
                    state.player.send(Cmd::SleepFade(5.0));
                }
            });
        }
    }
}

#[tauri::command]
fn cache_info(state: State<'_, AppState>) -> u64 {
    state.cache.size()
}

#[tauri::command]
fn cached_tracks(state: State<'_, AppState>) -> Vec<Track> {
    let mut out = Vec::new();
    for track in state.store.cached_tracks() {
        if state.cache.has_audio(&track.id) {
            out.push(track);
        } else {
            state.store.cache_remove(&track.id);
        }
    }
    out
}

#[tauri::command]
fn uncache_song(app: AppHandle, state: State<'_, AppState>, id: String) -> u64 {
    state.cache.remove(&id);
    state.store.cache_remove(&id);
    let _ = app.emit("cache-changed", (id, false));
    state.cache.size()
}

#[tauri::command]
async fn network_ok(state: State<'_, AppState>) -> Result<bool, String> {
    let req = state.yt.http.get("https://www.youtube.com/generate_204").send();
    Ok(matches!(
        tokio::time::timeout(std::time::Duration::from_secs(3), req).await,
        Ok(Ok(r)) if r.status().is_success()
    ))
}

#[tauri::command]
fn backup_export(state: State<'_, AppState>, local: serde_json::Value) -> Result<String, String> {
    let data = store::BackupData {
        settings: state.store.backup_settings(),
        likes: state.store.likes(),
        history: state.store.history(),
        playlists: state.store.backup_playlists(),
        lyrics: state.store.backup_lyrics(),
        local,
    };
    let backup = store::Backup {
        app: "melissm".into(),
        version: 1,
        created_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64,
        data,
    };
    serde_json::to_string(&backup).map_err(|e| e.to_string())
}

#[tauri::command]
fn backup_write(path: String, data: String) -> Result<(), String> {
    fs::write(path, data).map_err(|e| e.to_string())
}

#[tauri::command]
fn backup_restore(state: State<'_, AppState>, path: String) -> Result<serde_json::Value, String> {
    let meta = fs::metadata(&path).map_err(|e| e.to_string())?;
    if meta.len() > 50 * 1024 * 1024 {
        return Err("Backup file is too large".into());
    }
    let txt = fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let backup: store::Backup = serde_json::from_str(&txt).map_err(|_| "Invalid backup file".to_string())?;
    if backup.app != "melissm" || backup.version != 1 {
        return Err("Unsupported backup file".into());
    }
    state.store.restore(&backup.data);
    Ok(backup.data.local)
}

#[derive(Serialize)]
struct StorageStats {
    audio: u64,
    art: u64,
    audio_count: usize,
    art_count: usize,
    limit: u64,
}

#[derive(Serialize)]
struct OptimizeResult {
    removed: usize,
    freed: u64,
    stats: StorageStats,
}

fn stats_of(store: &Store, cache: &Cache) -> StorageStats {
    StorageStats {
        audio: cache.audio_size(),
        art: cache.art_size(),
        audio_count: cache.audio_count(),
        art_count: cache.art_count(),
        limit: cache_limit(store),
    }
}

fn current_track_id(state: &AppState) -> Option<String> {
    let q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
    q.tracks.get(q.index.max(0) as usize).map(|t| t.id.clone())
}

fn prune_cache(
    app: &AppHandle,
    store: &Store,
    cache: &Cache,
    days: Option<u64>,
    latest: usize,
    current: Option<String>,
) -> (usize, u64) {
    let items = store.cached_entries();
    let plays = store.play_counts();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let cutoff = days.map(|d| now - d as i64 * 86_400_000);
    let mut keep = HashSet::new();
    for (i, (track, cached_at)) in items.iter().enumerate() {
        let recent = i < latest;
        let fresh = cutoff.is_some_and(|c| *cached_at >= c);
        let loved = plays.get(&track.id).copied().unwrap_or(0) >= 2;
        let playing = current.as_deref() == Some(track.id.as_str());
        if recent || fresh || loved || playing {
            keep.insert(track.id.clone());
        }
    }
    let mut removed = 0;
    let mut freed = 0;
    for (track, _) in items {
        if keep.contains(&track.id) {
            continue;
        }
        freed += cache.remove(&track.id);
        store.cache_remove(&track.id);
        let _ = app.emit("cache-changed", (track.id, false));
        removed += 1;
    }
    (removed, freed)
}

fn maybe_auto_clean(app: &AppHandle) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    if state.store.setting("auto_clean").as_deref() != Some("1") {
        return;
    }
    let days = state
        .store
        .setting("auto_clean_days")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(30)
        .clamp(1, 365);
    let last = state
        .store
        .setting("auto_clean_last")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    if last > 0 && now - last < days as i64 * 86_400 {
        return;
    }
    let current = current_track_id(&state);
    let (removed, _) = prune_cache(app, &state.store, &state.cache, Some(days), 25, current);
    state.store.set_setting("auto_clean_last", &now.to_string());
    if removed > 0 {
        let _ = app.emit("storage-changed", ());
    }
}

#[tauri::command]
fn storage_stats(state: State<'_, AppState>) -> StorageStats {
    stats_of(&state.store, &state.cache)
}

#[tauri::command]
fn storage_clear_audio(app: AppHandle, state: State<'_, AppState>) -> StorageStats {
    state.cache.clear_audio();
    state.store.cache_clear();
    let _ = app.emit("cache-cleared", ());
    let _ = app.emit("storage-changed", ());
    stats_of(&state.store, &state.cache)
}

#[tauri::command]
fn storage_clear_art(app: AppHandle, state: State<'_, AppState>) -> StorageStats {
    state.cache.clear_art();
    let _ = app.emit("storage-changed", ());
    stats_of(&state.store, &state.cache)
}

#[tauri::command]
fn storage_optimize(app: AppHandle, state: State<'_, AppState>) -> OptimizeResult {
    let current = current_track_id(&state);
    let (removed, freed) = prune_cache(&app, &state.store, &state.cache, None, 50, current);
    let _ = app.emit("storage-changed", ());
    OptimizeResult { removed, freed, stats: stats_of(&state.store, &state.cache) }
}

#[tauri::command]
fn set_auto_clean(state: State<'_, AppState>, enabled: bool, days: u64) {
    let days = days.clamp(1, 365);
    state.store.set_setting("auto_clean", if enabled { "1" } else { "0" });
    state.store.set_setting("auto_clean_days", &days.to_string());
    if enabled && state.store.setting("auto_clean_last").is_none() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        state.store.set_setting("auto_clean_last", &now.to_string());
    }
}

#[tauri::command]
fn set_visualizer(state: State<'_, AppState>, enabled: bool) {
    state.store.set_setting("visualizer", if enabled { "1" } else { "0" });
}

#[tauri::command]
fn set_perf(state: State<'_, AppState>, mode: String) {
    let perf = Perf::parse(&mode);
    state.store.set_setting("perf", &mode);
    state.player.send(Cmd::Perf(perf));
}

#[tauri::command]
fn set_cache_enabled(state: State<'_, AppState>, enabled: bool) {
    state.store.set_setting("cache_enabled", if enabled { "1" } else { "0" });
}

#[tauri::command]
fn set_cache_limit(app: AppHandle, state: State<'_, AppState>, limit: u64) -> StorageStats {
    state.store.set_setting("cache_limit", &limit.to_string());
    for id in state.cache.trim_audio(limit) {
        state.store.cache_remove(&id);
        let _ = app.emit("cache-changed", (id, false));
    }
    let _ = app.emit("storage-changed", ());
    stats_of(&state.store, &state.cache)
}

#[tauri::command]
fn set_visualizer_active(state: State<'_, AppState>, active: bool) {
    state.player.set_spectrum_active(active);
}

#[tauri::command]
fn cached_arts(state: State<'_, AppState>, ids: Vec<String>) -> Vec<(String, String)> {
    ids.into_iter()
        .filter_map(|id| state.cache.art_data(&id).map(|data| (id, data)))
        .collect()
}

#[tauri::command]
fn cache_clear(app: AppHandle, state: State<'_, AppState>) -> u64 {
    let size = state.cache.clear();
    state.store.cache_clear();
    let _ = app.emit("cache-cleared", ());
    size
}

#[tauri::command]
async fn add_to_queue(app: AppHandle, track: Track, next: bool) -> Result<(), String> {
    let state = app.state::<AppState>();
    let empty = {
        let mut q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.index < 0 || q.tracks.is_empty() {
            q.tracks = vec![track];
            q.index = 0;
            true
        } else {
            let at = if next { (q.index as usize) + 1 } else { q.tracks.len() };
            let at = at.min(q.tracks.len());
            q.tracks.insert(at, track);
            q.expected_next = None;
            false
        }
    };
    state.player.send(Cmd::CancelPreload);
    emit_queue(&app);
    if empty {
        start_index(app.clone(), 0, false).await;
    } else {
        reschedule_preload(&app);
    }
    Ok(())
}

#[tauri::command]
fn remove_from_queue(app: AppHandle, index: usize) {
    let state = app.state::<AppState>();
    let mut q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
    if index >= q.tracks.len() || index as isize == q.index {
        return;
    }
    q.tracks.remove(index);
    if (index as isize) < q.index {
        q.index -= 1;
    }
    q.prev = q
        .prev
        .iter()
        .filter(|p| **p != index)
        .map(|p| if *p > index { *p - 1 } else { *p })
        .collect();
    q.expected_next = None;
    drop(q);
    state.player.send(Cmd::CancelPreload);
    emit_queue(&app);
    reschedule_preload(&app);
}

#[tauri::command]
fn move_in_queue(app: AppHandle, from: usize, to: usize) {
    let state = app.state::<AppState>();
    let mut q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
    if from >= q.tracks.len() || to >= q.tracks.len() || from == to {
        return;
    }
    let cur = q.index;
    let t = q.tracks.remove(from);
    q.tracks.insert(to, t);
    let shift = |i: usize| {
        if i == from {
            to
        } else if from < to && i > from && i <= to {
            i - 1
        } else if from > to && i >= to && i < from {
            i + 1
        } else {
            i
        }
    };
    if cur >= 0 && (cur as usize) < q.tracks.len() {
        q.index = shift(cur as usize) as isize;
    }
    q.prev = q.prev.iter().map(|p| shift(*p)).collect();
    q.expected_next = None;
    drop(q);
    state.player.send(Cmd::CancelPreload);
    emit_queue(&app);
    reschedule_preload(&app);
}

#[tauri::command]
fn clear_upcoming(app: AppHandle) {
    let state = app.state::<AppState>();
    let mut q = state.queue.lock().unwrap_or_else(|e| e.into_inner());
    if q.index >= 0 {
        let keep = q.index as usize + 1;
        q.tracks.truncate(keep);
    }
    q.expected_next = None;
    drop(q);
    state.player.send(Cmd::CancelPreload);
    emit_queue(&app);
}

#[tauri::command]
fn likes_list(state: State<'_, AppState>) -> Vec<Track> {
    state.store.likes()
}

#[tauri::command]
fn like_toggle(state: State<'_, AppState>, track: Track) -> bool {
    state.store.like_toggle(&track)
}

#[tauri::command]
fn likes_clear(state: State<'_, AppState>) {
    state.store.likes_clear();
}

#[tauri::command]
fn history_list(state: State<'_, AppState>) -> Vec<Track> {
    state.store.history()
}

#[tauri::command]
fn history_remove(state: State<'_, AppState>, id: String) {
    state.store.history_remove(&id);
}

#[tauri::command]
fn history_clear(state: State<'_, AppState>) {
    state.store.history_clear();
}

#[tauri::command]
fn store_import(state: State<'_, AppState>, likes: Vec<Track>, history: Vec<Track>) {
    state.store.import(&likes, &history);
}

#[tauri::command]
fn playlists_list(state: State<'_, AppState>) -> Vec<store::PlaylistMeta> {
    state.store.playlists()
}

#[tauri::command]
fn playlist_create(state: State<'_, AppState>, name: String) -> i64 {
    state.store.playlist_create(&name)
}

#[tauri::command]
fn playlist_rename(state: State<'_, AppState>, id: i64, name: String) {
    state.store.playlist_rename(id, &name);
}

#[tauri::command]
fn playlist_delete(state: State<'_, AppState>, id: i64) {
    state.store.playlist_delete(id);
}

#[tauri::command]
fn playlist_tracks(state: State<'_, AppState>, id: i64) -> Vec<Track> {
    state.store.playlist_tracks(id)
}

#[tauri::command]
fn playlist_add(state: State<'_, AppState>, id: i64, track: Track, after_id: Option<String>) {
    state.store.playlist_add(id, &track, after_id.as_deref());
}

#[tauri::command]
fn playlist_remove(state: State<'_, AppState>, id: i64, track_id: String) {
    state.store.playlist_remove(id, &track_id);
}

#[tauri::command]
fn playlist_move(state: State<'_, AppState>, id: i64, from: usize, to: usize) -> Result<(), String> {
    if state.store.playlist_move(id, from, to) {
        Ok(())
    } else {
        Err("Could not reorder playlist".into())
    }
}

#[tauri::command]
async fn lyrics(
    state: State<'_, AppState>,
    id: String,
    title: String,
    artist: String,
    album: String,
    duration: f64,
) -> Result<Lyrics, String> {
    Ok(lyrics::fetch(&state.store, &state.yt.http, &id, &title, &artist, &album, duration).await)
}

#[tauri::command]
fn lyrics_get_custom(state: State<'_, AppState>, id: String) -> Option<String> {
    state.store.custom_lyrics(&id)
}

#[tauri::command]
fn lyrics_save_custom(state: State<'_, AppState>, id: String, text: String) {
    state.store.save_custom_lyrics(&id, &text);
}

#[tauri::command]
fn lyrics_delete_custom(state: State<'_, AppState>, id: String) {
    state.store.delete_custom_lyrics(&id);
}

#[tauri::command]
fn lyrics_set_provider(state: State<'_, AppState>, provider: String, enabled: bool) {
    state.store.set_setting(&format!("lyr_{provider}"), if enabled { "1" } else { "0" });
}

#[tauri::command]
fn lyrics_set_offset(state: State<'_, AppState>, offset: f64) {
    state.store.set_setting("lyrics_offset", &offset.clamp(-10.0, 10.0).to_string());
}

#[tauri::command]
fn set_panel_close(state: State<'_, AppState>, enabled: bool) {
    state.store.set_setting("panel_close", if enabled { "1" } else { "0" });
}

#[tauri::command]
async fn set_theme(opts: State<'_, SharedOpts>, theme: ThemeOpts) -> Result<BTreeMap<String, String>, String> {
    *opts.lock().unwrap_or_else(|e| e.into_inner()) = theme;
    let snapshot = opts.lock().unwrap_or_else(|e| e.into_inner()).clone();
    tauri::async_runtime::spawn_blocking(move || theming::current(&snapshot))
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "no palette available".to_string())
}

#[tauri::command]
fn system_scale() -> f64 {
    let txt = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "text-scaling-factor"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    if let Some(v) = txt.and_then(|t| t.parse::<f64>().ok()) {
        return v.clamp(0.5, 3.0);
    }
    if let Ok(s) = std::env::var("GDK_SCALE") {
        if let Ok(v) = s.parse::<f64>() {
            if v >= 1.0 {
                return v;
            }
        }
    }
    1.0
}

#[tauri::command]
fn toggle_fullscreen(window: tauri::WebviewWindow) {
    let fs = window.is_fullscreen().unwrap_or(false);
    let _ = window.set_fullscreen(!fs);
}

fn read_settings(store: &Store) -> Initial {
    let f = |k: &str, d: f64| -> f64 {
        store
            .setting(k)
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(d)
    };
    let eq: Vec<f64> = store
        .setting("eq")
        .and_then(|v| serde_json::from_str::<Vec<f64>>(&v).ok())
        .filter(|v| v.len() == 10)
        .unwrap_or_else(|| vec![0.0; 10]);
    let mut arr = [0.0f64; 10];
    arr.copy_from_slice(&eq);
    let perf = match store.setting("perf") {
        Some(v) => Perf::parse(&v),
        None => {
            let perf = if store.setting("battery_saver").as_deref() == Some("1") {
                Perf::Battery
            } else {
                Perf::Balanced
            };
            store.set_setting("perf", if perf == Perf::Battery { "battery" } else { "balanced" });
            perf
        }
    };
    Initial {
        volume: f("volume", 1.0).clamp(0.0, 1.0),
        speed: f("speed", 1.0),
        pitch: f("pitch", 1.0),
        eq: arr,
        reverb: f("reverb", 0.0).clamp(0.0, 1.0),
        perf,
    }
}

fn main() {
    log::init();
    let store = std::sync::Arc::new(Store::new());
    store.clone().spawn_saver();
    let opts: SharedOpts = std::sync::Arc::new(std::sync::Mutex::new(ThemeOpts::default()));
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.show();
                let _ = w.unminimize();
                let _ = w.set_focus();
            }
        }))
        .manage(opts.clone())
        .setup(move |app| {
            let handle = app.handle().clone();
            let icon = app.default_window_icon().unwrap().clone();
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.set_icon(icon.clone());
            }
            let initial = read_settings(&store);
            let cache = Cache::new();
            cache.trim_audio(cache_limit(&store));
            store.cache_reconcile(&cache.audio_ids());
            let player = Player::new(handle.clone(), initial);
            let cb_app = handle.clone();
            {
                let mut cb = player.cb.lock().unwrap_or_else(|e| e.into_inner());
                *cb = Some(Box::new(move |e: Event| match e {
                    Event::Ended { tag, gapless } => {
                        let a = cb_app.clone();
                        tauri::async_runtime::spawn(async move { handle_ended(a, tag, gapless).await });
                    }
                    Event::Failed(msg) => {
                        log::line(&format!("playback failed: {msg}"));
                        let _ = cb_app.emit("playback-failed", msg);
                        if let Some(state) = cb_app.try_state::<AppState>() {
                            let mut info = state.info.lock().unwrap_or_else(|e| e.into_inner());
                            if info.playing {
                                info.playing = false;
                                drop(info);
                                drop(state);
                                refresh_tray(&cb_app);
                            }
                        }
                        discord_refresh(&cb_app);
                    }
                    Event::Status { playing, position } => {
                        let mut paused = false;
                        let mut changed = false;
                        if let Some(state) = cb_app.try_state::<AppState>() {
                            *state.position.lock().unwrap_or_else(|e| e.into_inner()) = position;
                            let mut info = state.info.lock().unwrap_or_else(|e| e.into_inner());
                            if info.playing != playing {
                                changed = true;
                                paused = info.playing && !playing;
                                info.playing = playing;
                                drop(info);
                                drop(state);
                                refresh_tray(&cb_app);
                            }
                        }
                        if changed {
                            discord_refresh(&cb_app);
                        }
                        if paused {
                            save_session_now(&cb_app);
                        }
                    }
                }));
            }
            let mut shuffle = store.setting("shuffle").as_deref() == Some("1");
            let mut repeat = store
                .setting("repeat")
                .and_then(|r| match r.as_str() {
                    "all" => Some(Repeat::All),
                    "one" => Some(Repeat::One),
                    _ => Some(Repeat::Off),
                })
                .unwrap_or(Repeat::Off);
            let crossfade: u32 = store
                .setting("crossfade")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            player.send(Cmd::Fade(crossfade));
            let mut queue_state = QueueState { shuffle, repeat, ..QueueState::default() };
            let mut restore_pos = None;
            let mut position = 0.0;
            if store.setting("restore_queue").as_deref() != Some("0") {
                if let Some(s) = session::Session::load() {
                    queue_state.tracks = s.tracks;
                    queue_state.index = s.index;
                    queue_state.prev = s.prev;
                    queue_state.shuffle = s.shuffle;
                    queue_state.repeat = s.repeat;
                    queue_state.source = s.source;
                    queue_state.cont = s.cont;
                    shuffle = s.shuffle;
                    repeat = s.repeat;
                    position = s.position;
                    restore_pos = Some(s.position);
                    store.set_setting("shuffle", if shuffle { "1" } else { "0" });
                    store.set_setting("repeat", repeat.as_str());
                }
            }
            let (initial_title, initial_artist) = queue_state
                .tracks
                .get(queue_state.index.max(0) as usize)
                .map(|t| (t.title.clone(), t.artist.clone()))
                .unwrap_or_default();
            let discord = discord::Discord::start(handle.clone());
            app.manage(AppState {
                yt: Yt::new(),
                player,
                store: store.clone(),
                cache,
                discord,
                info: Mutex::new(PlayerInfo {
                    playing: false,
                    shuffle,
                    repeat: repeat.as_str().to_string(),
                    title: initial_title,
                    artist: initial_artist,
                }),
                tray: Mutex::new(None),
                queue: Mutex::new(queue_state),
                position: Mutex::new(position),
                quality: Mutex::new(store.setting("quality").unwrap_or_else(|| "max".into())),
                discord_lyric: Mutex::new((String::new(), String::new())),
                tags: AtomicU64::new(1),
                preload_gen: AtomicU64::new(0),
                queue_gen: AtomicU64::new(0),
                restore: Mutex::new(restore_pos),
                sleep: Mutex::new(SleepState::default()),
            });
            discord_refresh(&handle);
            let save_app = handle.clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(30));
                save_session_now(&save_app);
            });
            theming::watch(handle.clone(), opts.clone());
            #[cfg(target_os = "linux")]
            mpris::start(handle.clone());
            let clean_app = handle.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(20));
                loop {
                    maybe_auto_clean(&clean_app);
                    std::thread::sleep(std::time::Duration::from_secs(1800));
                }
            });

            let info = app.state::<AppState>().info.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let menu = tray_menu(&handle, &info)?;
            let tray = TrayIconBuilder::new()
                .icon(icon)
                .menu(&menu)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "quit" => {
                        save_session_now(app);
                        if let Some(state) = app.try_state::<AppState>() {
                            state.discord.shutdown();
                            state.store.save();
                        }
                        app.exit(0);
                    }
                    "show" => {
                        if let Some(w) = app.get_webview_window("main") {
                            let _ = w.show();
                            let _ = w.set_focus();
                        }
                    }
                    id => native_action(app, id.as_ref()),
                })
                .build(app)?;
            if let Some(state) = app.try_state::<AppState>() {
                *state.tray.lock().unwrap_or_else(|e| e.into_inner()) = Some(tray);
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                save_session_now(window.app_handle());
                if let Some(state) = window.app_handle().try_state::<AppState>() {
                    state.store.save();
                }
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            search, suggestions, search_sections, home, playlists_for_you, album, album_more, artist, set_hide_explicit, open_external, get_queue, load_more_queue, play_tracks, play_radio, play_at,
            skip_next, skip_prev_cmd,
            toggle_play_cmd, pause, resume, seek, volume, toggle_shuffle_cmd, cycle_repeat_cmd,
            set_window_visible, set_quality, set_discord_rp, discord_set_lyric, discord_get_lyric, set_profile_name, get_settings, set_speed, set_pitch, set_eq, set_reverb, set_crossfade, set_autoload, set_restore_queue, set_sleep_timer,
            cache_info, cached_tracks, uncache_song, cached_arts, cache_clear, network_ok,
            storage_stats, storage_clear_audio, storage_clear_art, storage_optimize, set_auto_clean,
            set_visualizer, set_perf, set_cache_enabled, set_cache_limit, set_visualizer_active,
            backup_export, backup_write, backup_restore, add_to_queue, remove_from_queue, move_in_queue, clear_upcoming,
            likes_list, like_toggle, likes_clear, history_list, history_remove, history_clear,
            store_import, playlists_list, playlist_create, playlist_rename, playlist_delete,
            playlist_tracks, playlist_add, playlist_remove, playlist_move, lyrics, lyrics_get_custom, lyrics_save_custom,
            lyrics_delete_custom, lyrics_set_provider, lyrics_set_offset, set_panel_close, set_theme,
            system_scale, toggle_fullscreen
        ])
        .build(tauri::generate_context!())
        .expect("failed to build melissm")
        .run(|app, event| {
            use tauri::RunEvent;
            match event {
                RunEvent::Exit => {
                    save_session_now(app);
                    if let Some(state) = app.try_state::<AppState>() {
                        state.discord.shutdown();
                        state.store.save();
                    }
                }
                RunEvent::ExitRequested { .. } => {
                    save_session_now(app);
                    if let Some(state) = app.try_state::<AppState>() {
                        state.store.save();
                    }
                }
                _ => {}
            }
        });
}
