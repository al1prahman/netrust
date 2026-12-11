//! Local watch history — the service exposes no watch-history route, so
//! "Lanjut Tonton" is built from what this client saw itself.

use std::fs;
use std::path::PathBuf;

use serde_json::{json, Value};

use crate::api::{cache_dir, now};

pub fn path() -> PathBuf {
    cache_dir().join("history.json")
}

pub fn load() -> Vec<Value> {
    fs::read(path())
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<Value>>(&b).ok())
        .unwrap_or_default()
}

pub fn save(items: &[Value]) {
    let p = path();
    if let Some(dir) = p.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let capped: Vec<&Value> = items.iter().take(200).collect();
    let text = serde_json::to_string(&capped).unwrap_or_else(|_| "[]".into());
    let tmp = p.with_extension("json.tmp");
    if fs::write(&tmp, text).is_ok() {
        let _ = fs::rename(&tmp, &p);
    }
}

/// Replace the entry for this slug and put it on top.
pub fn upsert(entry: Value) {
    let slug = entry.get("slug").and_then(|s| s.as_str()).unwrap_or("").to_string();
    let mut items: Vec<Value> = load()
        .into_iter()
        .filter(|x| x.get("slug").and_then(|s| s.as_str()) != Some(slug.as_str()))
        .collect();
    items.insert(0, entry);
    save(&items);
}

pub fn find(slug: &str) -> Option<Value> {
    load()
        .into_iter()
        .find(|x| x.get("slug").and_then(|s| s.as_str()) == Some(slug))
}

/// A history row for a title we are about to play.
pub fn entry(
    slug: &str,
    kind: &str,
    season: i64,
    episode: i64,
    title: &str,
    poster: Option<&str>,
    backdrop: Option<&str>,
    quality: &str,
    position: f64,
) -> Value {
    json!({
        "slug": slug,
        "type": kind,
        "season": season,
        "episode": episode,
        "title": title,
        "posterPath": poster,
        "backdropPath": backdrop,
        "quality": quality,
        "position": position,
        "duration": 0.0,
        "updated": now() as i64,
    })
}

pub fn fmt_time(sec: Option<f64>) -> String {
    let s = sec.unwrap_or(0.0).max(0.0) as i64;
    format!("{}:{:02}", s / 60, s % 60)
}
