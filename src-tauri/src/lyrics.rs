use crate::store::Store;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    sync::{Mutex, OnceLock},
    time::Instant,
};

static LW_BACKOFF: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();

fn lw_backoff() -> &'static Mutex<Option<Instant>> {
    LW_BACKOFF.get_or_init(|| Mutex::new(None))
}

const UA: &str = concat!("Melissm/", env!("CARGO_PKG_VERSION"), " (https://github.com/rynekryz/melissm)");

#[derive(Serialize, Deserialize, Clone)]
pub struct Word {
    pub t: String,
    pub s: f64,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct KLine {
    pub text: String,
    pub start: f64,
    #[serde(default)]
    pub words: Option<Vec<Word>>,
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Lyrics {
    pub synced: Option<String>,
    pub plain: Option<String>,
    pub karaoke: Option<Vec<KLine>>,
    pub provider: String,
    pub custom: bool,
}

impl Lyrics {
    fn from_lrc(text: &str, provider: &str, custom: bool) -> Option<Lyrics> {
        let synced = Some(text.to_string());
        let lines = parse_lrc(text);
        if lines.is_empty() {
            let plain = (!text.trim().is_empty()).then(|| text.to_string());
            return plain.map(|plain| Lyrics { synced: None, plain: Some(plain), karaoke: None, provider: provider.into(), custom });
        }
        let karaoke = if lines.iter().all(|l| l.words.is_none()) { None } else { Some(lines) };
        Some(Lyrics { synced, plain: None, karaoke, provider: provider.into(), custom })
    }
}

fn normalize_karaoke(lines: &mut [KLine]) {
    for line in lines {
        let Some(words) = line.words.as_mut() else { continue };
        if !line.text.chars().any(char::is_whitespace) {
            continue;
        }
        for i in 0..words.len() {
            let ends_space = words[i].t.chars().last().is_some_and(char::is_whitespace);
            let next_space = words
                .get(i + 1)
                .and_then(|w| w.t.chars().next())
                .is_some_and(char::is_whitespace);
            if i + 1 < words.len() && !ends_space && !next_space {
                words[i].t.push(' ');
            }
        }
    }
}

fn parse_lrc(text: &str) -> Vec<KLine> {
    let mut out = vec![];
    for l in text.lines() {
        let Some(caps) = regex_lrc(l) else { continue };
        let (secs, rest) = caps;
        let mut line = KLine { text: rest.trim().to_string(), start: secs, words: None };
        if line.text.is_empty() {
            continue;
        }
        let mut words = vec![];
        for w in l.split_whitespace() {
            if let Some((t, word)) = word_time(w) {
                words.push(Word { t: format!("{word} "), s: t });
            }
        }
        if words.len() >= 2 {
            line.words = Some(words);
        }
        out.push(line);
    }
    out.sort_by(|a, b| a.start.total_cmp(&b.start));
    out
}

fn regex_lrc(line: &str) -> Option<(f64, &str)> {
    let b = line.as_bytes();
    if b.first() != Some(&b'[') {
        return None;
    }
    let end = line.find(']')?;
    let ts = &line[1..end];
    let parts: Vec<&str> = ts.split(':').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return None;
    }
    let min: f64 = parts[0].trim().parse().ok()?;
    let sec: f64 = parts[1].trim().parse().ok()?;
    let mut total = min * 60.0 + sec;
    if parts.len() == 3 {
        let frac = format!("0.{}", parts[2].trim());
        total += frac.parse::<f64>().unwrap_or(0.0);
    }
    Some((total, &line[end + 1..]))
}

fn word_time(w: &str) -> Option<(f64, &str)> {
    let s = w.strip_prefix('[')?;
    let end = s.find(']')?;
    let ts = &s[..end];
    let parts: Vec<&str> = ts.split(':').collect();
    if parts.len() != 2 {
        return None;
    }
    let min: f64 = parts[0].trim().parse().ok()?;
    let sec: f64 = parts[1].trim().parse().ok()?;
    Some((min * 60.0 + sec, &s[end + 1..]))
}

#[derive(Deserialize)]
struct YFile {
    lines: Vec<YLine>,
}

#[derive(Deserialize)]
struct YLine {
    text: String,
    start_ms: f64,
    #[serde(default)]
    words: Option<Vec<YWord>>,
}

#[derive(Deserialize)]
struct YWord {
    text: String,
    start_ms: f64,
}

fn yaml_karaoke(yaml: &str) -> Option<Vec<KLine>> {
    let f: YFile = serde_yaml::from_str(yaml).ok()?;
    let lines: Vec<KLine> = f
        .lines
        .into_iter()
        .filter(|l| !l.text.trim().is_empty())
        .map(|l| {
            let words = l.words.map(|ws| ws.into_iter().map(|w| Word { t: w.text, s: w.start_ms / 1000.0 }).collect());
            KLine { text: l.text, start: l.start_ms / 1000.0, words }
        })
        .collect();
    if lines.iter().all(|l| l.words.is_none()) {
        return None;
    }
    Some(lines)
}

fn lrclib_pick(v: &Value) -> Lyrics {
    let field = |k: &str| v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from);
    let synced = field("syncedLyrics");
    let plain = field("plainLyrics");
    let karaoke = v
        .get("lyricsfile")
        .and_then(Value::as_str)
        .and_then(yaml_karaoke);
    Lyrics {
        synced: if karaoke.is_some() { synced.clone() } else { synced },
        plain,
        karaoke,
        provider: "LRCLIB".into(),
        custom: false,
    }
}

async fn lrclib(http: &Client, title: &str, artist: &str, album: &str, duration: f64) -> Option<Lyrics> {
    let secs = duration.round().to_string();
    let exact = http
        .get("https://lrclib.net/api/get")
        .header("User-Agent", UA)
        .query(&[
            ("track_name", title),
            ("artist_name", artist),
            ("album_name", album),
            ("duration", secs.as_str()),
        ])
        .send()
        .await
        .ok()?;
    if exact.status().is_success() {
        let v: Value = exact.json().await.ok()?;
        let l = lrclib_pick(&v);
        if l.synced.is_some() || l.plain.is_some() {
            return Some(l);
        }
    }
    let found: Value = http
        .get("https://lrclib.net/api/search")
        .header("User-Agent", UA)
        .query(&[("track_name", title), ("artist_name", artist)])
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()?;
    found
        .as_array()
        .and_then(|a| a.iter().map(lrclib_pick).find(|l| l.synced.is_some() || l.plain.is_some()))
}

#[derive(Deserialize)]
struct LwLine {
    text: String,
    start: f64,
    #[serde(default)]
    words: Option<Vec<LwWord>>,
}

#[derive(Deserialize)]
struct LwWord {
    text: String,
    start: f64,
}

#[derive(Deserialize)]
struct LwResponse {
    lines: Vec<LwLine>,
}

fn lastwave_from_value(v: Value) -> Option<Lyrics> {
    let f: LwResponse = serde_json::from_value(v).ok()?;
    let mut lines: Vec<KLine> = f
        .lines
        .into_iter()
        .filter_map(|l| {
            let words: Vec<Word> = l
                .words
                .unwrap_or_default()
                .into_iter()
                .map(|w| Word { t: w.text, s: w.start / 1000.0 })
                .collect();
            let words = (!words.is_empty()).then_some(words);
            let text = l.text.trim().to_string();
            if text.is_empty() && words.is_none() {
                return None;
            }
            Some(KLine { text, start: l.start / 1000.0, words })
        })
        .collect();
    normalize_karaoke(&mut lines);
    if lines.is_empty() {
        return None;
    }
    lines.sort_by(|a, b| a.start.total_cmp(&b.start));
    let synced = lines
        .iter()
        .map(|l| {
            let t = l.start.max(0.0);
            let m = (t / 60.0).floor() as i64;
            let s = t - m as f64 * 60.0;
            format!("[{:02}:{:05.2}]{}", m, s, l.text)
        })
        .collect::<Vec<_>>()
        .join("\n");
    let has_words = lines.iter().any(|l| l.words.is_some());
    Some(Lyrics {
        synced: (!synced.is_empty()).then_some(synced),
        plain: None,
        karaoke: has_words.then_some(lines),
        provider: "Lastwave Lyrics".into(),
        custom: false,
    })
}

async fn lastwave(http: &Client, title: &str, artist: &str, album: &str, duration: f64) -> Option<Lyrics> {
    if lw_backoff().lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|until| Instant::now() < until) {
        return None;
    }
    let secs = duration.round().to_string();
    let mut req = http
        .get("https://clashgram.org/v1/lyrics")
        .timeout(std::time::Duration::from_secs(8))
        .header("User-Agent", UA)
        .query(&[("title", title), ("artist", artist)]);
    if !album.is_empty() {
        req = req.query(&[("album", album)]);
    }
    if duration > 0.0 {
        req = req.query(&[("duration", secs.as_str())]);
    }
    let r = req.send().await.ok()?;
    if r.status().as_u16() == 429 {
        let wait = r
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(60)
            .clamp(1, 3600);
        crate::log::line(&format!("lastwave rate limited, waiting {wait}s"));
        *lw_backoff().lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Instant::now() + std::time::Duration::from_secs(wait));
        return None;
    }
    if !r.status().is_success() {
        return None;
    }
    let v: Value = r.json().await.ok()?;
    lastwave_from_value(v)
}

pub async fn fetch(store: &Store, http: &Client, id: &str, title: &str, artist: &str, album: &str, duration: f64) -> Lyrics {
    if let Some(custom) = store.custom_lyrics(id) {
        if let Some(l) = Lyrics::from_lrc(&custom, "You", true) {
            return l;
        }
    }
    let enabled = |k: &str| store.setting(k).as_deref() != Some("0");
    let remember = |l: &Lyrics| {
        if let Ok(json) = serde_json::to_string(l) {
            store.save_cached_lyrics(id, &json);
        }
    };
    let usable = |raw: &str| -> Option<Lyrics> {
        let mut l = serde_json::from_str::<Lyrics>(raw).ok()?;
        if let Some(lines) = l.karaoke.as_mut() {
            normalize_karaoke(lines);
        }
        let allowed = match l.provider.as_str() {
            "NetEase" => false,
            "Lastwave Lyrics" => enabled("lyr_lastwave"),
            "LRCLIB" | "LrcLib" => enabled("lyr_lrclib"),
            _ => true,
        };
        (allowed && (l.synced.is_some() || l.plain.is_some())).then_some(l)
    };
    if let Some(l) = store.cached_lyrics_any(id).and_then(|raw| usable(&raw)) {
        return l;
    }
    let mut result = Lyrics::default();
    if enabled("lyr_lrclib") {
        if let Some(l) = lrclib(http, title, artist, album, duration).await {
            if l.synced.is_some() || l.plain.is_some() {
                remember(&l);
                return l;
            }
            result = l;
        }
    }
    if enabled("lyr_lastwave") {
        if let Some(l) = lastwave(http, title, artist, album, duration).await {
            remember(&l);
            return l;
        }
    }
    if result.synced.is_some() || result.plain.is_some() {
        remember(&result);
        return result;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lastwave_word_lines() {
        let v = serde_json::json!({
            "lines": [
                { "start": 1500.0, "text": "hello world", "words": [
                    { "start": 1500.0, "text": "hello" },
                    { "start": 1900.0, "text": "world" }
                ]},
                { "start": 3250.5, "text": "second line" }
            ]
        });
        let l = lastwave_from_value(v).expect("lyrics");
        assert_eq!(l.provider, "Lastwave Lyrics");
        assert_eq!(l.synced.as_deref(), Some("[00:01.50]hello world\n[00:03.25]second line"));
        let k = l.karaoke.expect("karaoke");
        assert_eq!(k.len(), 2);
        assert_eq!(k[0].words.as_ref().unwrap().iter().map(|w| w.t.as_str()).collect::<String>(), "hello world");
        assert!((k[1].start - 3.2505).abs() < 0.0001);
    }

    #[test]
    fn repairs_cached_word_spacing() {
        let mut lines = vec![KLine {
            text: "hello world".into(),
            start: 0.0,
            words: Some(vec![
                Word { t: "hello".into(), s: 0.0 },
                Word { t: "world".into(), s: 0.5 },
            ]),
        }];
        normalize_karaoke(&mut lines);
        let words = lines[0].words.as_ref().unwrap();
        assert_eq!(words.iter().map(|w| w.t.as_str()).collect::<String>(), "hello world");
    }

    #[test]
    fn keeps_cjk_words_unspaced() {
        let mut lines = vec![KLine {
            text: "你好世界".into(),
            start: 0.0,
            words: Some(vec![
                Word { t: "你".into(), s: 0.0 },
                Word { t: "好".into(), s: 0.1 },
                Word { t: "世".into(), s: 0.2 },
                Word { t: "界".into(), s: 0.3 },
            ]),
        }];
        normalize_karaoke(&mut lines);
        let words = lines[0].words.as_ref().unwrap();
        assert_eq!(words.iter().map(|w| w.t.as_str()).collect::<String>(), "你好世界");
    }

    #[test]
    fn parses_lastwave_line_only() {
        let v = serde_json::json!({ "lines": [{ "start": 61000.0, "text": "late" }] });
        let l = lastwave_from_value(v).expect("lyrics");
        assert_eq!(l.synced.as_deref(), Some("[01:01.00]late"));
        assert!(l.karaoke.is_none());
    }

    #[test]
    fn ignores_empty_lastwave() {
        assert!(lastwave_from_value(serde_json::json!({ "lines": [] })).is_none());
        assert!(lastwave_from_value(serde_json::json!({ "lines": [{ "start": 0.0, "text": " " }] })).is_none());
    }
}
