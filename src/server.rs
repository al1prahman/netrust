//! The local server: catalog, library, playback control, and the HLS stream —
//! all on one origin so the bundled UI needs no CORS, and the browser never
//! talks to Cloudflare or to the CDN directly.

use std::fs;
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};
use tiny_http::{Header, Method, Response, Server};

use crate::api::{self, now, WEB_UA};
use crate::history;
use crate::playback::{self, Session};

const TMDB: &str = "https://image.tmdb.org/t/p/w500";
const IPC: &str = "/tmp/netrust-mpv.sock";

struct State {
    session: Option<Arc<Mutex<Session>>>,
    player: Option<Child>,
    title: String,
    quality: String,
    error: String,
    slug: String,
    kind: String,
    season: i64,
    episode: i64,
}

impl State {
    fn new() -> State {
        State {
            session: None,
            player: None,
            title: String::new(),
            quality: String::new(),
            error: String::new(),
            slug: String::new(),
            kind: String::new(),
            season: 1,
            episode: 1,
        }
    }
}

pub struct App {
    pub port: u16,
    root: PathBuf,
    state: Mutex<State>,
}

impl App {
    /// Kill the mpv child (if any) when the window goes away.
    pub fn shutdown(&self) {
        stop_playback(self);
    }

    fn ui_file(&self) -> PathBuf {
        self.root.join("ui.html")
    }

    fn asset(&self, name: &str) -> Option<(Vec<u8>, &'static str)> {
        let safe = Path::new(name).file_name()?.to_str()?;
        let path = self.root.join("assets").join(safe);
        let body = fs::read(path).ok()?;
        let ctype = if safe.ends_with(".js") {
            "application/javascript"
        } else if safe.ends_with(".css") {
            "text/css"
        } else if safe.ends_with(".svg") {
            "image/svg+xml"
        } else {
            "application/octet-stream"
        };
        Some((body, ctype))
    }
}

/// Start the server on `port` (0 = pick a free one) and return the bound port.
pub fn serve(root: PathBuf, port: u16) -> Result<(u16, Arc<App>), String> {
    let server = Server::http(("127.0.0.1", port)).map_err(|e| format!("bind {port}: {e}"))?;
    let bound = server
        .server_addr()
        .to_ip()
        .map(|a| a.port())
        .unwrap_or(port);
    let app = Arc::new(App {
        port: bound,
        root,
        state: Mutex::new(State::new()),
    });
    let shared = Arc::clone(&app);
    thread::spawn(move || {
        for request in server.incoming_requests() {
            let app = Arc::clone(&shared);
            thread::spawn(move || handle(app, request));
        }
    });
    Ok((bound, app))
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("header")
}

fn reply(request: tiny_http::Request, code: u16, body: Vec<u8>, ctype: &str) {
    let response = Response::from_data(body)
        .with_status_code(code)
        .with_header(header("Content-Type", ctype))
        .with_header(header("Cache-Control", "no-store"));
    let _ = request.respond(response);
}

fn reply_json(request: tiny_http::Request, code: u16, value: &Value) {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    reply(request, code, body, "application/json; charset=utf-8");
}

fn query_param(url: &str, key: &str) -> String {
    let Some((_, q)) = url.split_once('?') else {
        return String::new();
    };
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return percent_decode(v);
            }
        }
    }
    String::new()
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn web(path: &str, auth: bool) -> (u16, Vec<u8>) {
    api::call("GET", path, None, Some(auth), Some(WEB_UA), 25)
}

fn web_json(path: &str, auth: bool) -> (u16, Value) {
    let (status, raw) = web(path, auth);
    let value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    (status, value)
}

/// slug → (uuid, kind) through the public detail routes.
fn content_id(slug: &str, kind: Option<&str>) -> (String, String) {
    let order: Vec<&str> = match kind {
        Some(k) if k == "movie" || k == "series" => vec![k],
        _ => vec!["movie", "series"],
    };
    for k in order {
        let route = if k == "movie" {
            format!("/api/movies/{slug}")
        } else {
            format!("/api/series/{slug}")
        };
        let (status, payload) = web_json(&route, false);
        if status == 200 {
            if let Some(id) = payload.get("id").and_then(|v| v.as_str()) {
                return (id.to_string(), k.to_string());
            }
        }
    }
    (String::new(), kind.unwrap_or("movie").to_string())
}

fn membership() -> (Vec<String>, Vec<String>) {
    let (status, payload) = web_json("/api/auth/me", true);
    if status != 200 {
        return (Vec::new(), Vec::new());
    }
    let grab = |key: &str| -> Vec<String> {
        payload
            .get(key)
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default()
    };
    (grab("watchlistIds"), grab("favouriteIds"))
}

fn stop_playback(app: &App) {
    let mut state = app.state.lock().unwrap();
    if let Some(player) = state.player.as_mut() {
        let _ = player.kill();
        let _ = player.wait();
    }
    state.player = None;
    state.session = None;
    state.title.clear();
    state.quality.clear();
}

fn start_playback(
    app: &App,
    slug: &str,
    kind: &str,
    season: i64,
    episode: i64,
    quality: Option<&str>,
    start: Option<f64>,
    mode: &str,
) -> Value {
    stop_playback(app);
    let session = match Session::open(slug, season, episode, quality) {
        Ok(s) => s,
        Err(e) => {
            app.state.lock().unwrap().error = e.clone();
            return json!({ "ok": false, "error": e });
        }
    };
    let title = session.title.clone();
    let variant = session.quality.clone();
    let segments = session.segments.len();
    let subtitle = session.subtitle.is_some();
    let label = session.label.clone();

    let (_, detail) = playback::detail(slug);
    let entry = history::entry(
        slug,
        kind,
        season,
        episode,
        detail
            .get("title")
            .or_else(|| detail.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or(slug),
        detail.get("posterPath").and_then(|v| v.as_str()),
        detail.get("backdropPath").and_then(|v| v.as_str()),
        &variant,
        start.unwrap_or(0.0),
    );

    {
        let mut state = app.state.lock().unwrap();
        state.session = Some(Arc::new(Mutex::new(session)));
        state.title = title.clone();
        state.quality = variant.clone();
        state.error.clear();
        state.slug = slug.to_string();
        state.kind = kind.to_string();
        state.season = season;
        state.episode = episode;
    }

    if mode == "web" {
        history::upsert(entry);
        return json!({
            "ok": true, "mode": "web",
            "url": "/hls/master.m3u8",
            "sub": if subtitle { "/hls/sub.vtt" } else { "" },
            "title": title, "quality": variant, "segments": segments,
            "start": start.unwrap_or(0.0),
        });
    }

    // mpv: its own window, hardware decode, position tracked over IPC
    let url = format!("http://127.0.0.1:{}/hls/master.m3u8", app.port);
    let mut cmd = Command::new("mpv");
    cmd.arg("--force-window=yes")
        .arg("--hwdec=auto-safe")
        .arg(format!("--input-ipc-server={IPC}"))
        .arg(format!("--force-media-title={label}"));
    if let Some(path) = subtitle_path(app) {
        cmd.arg(format!("--sub-file={}", path.display()));
    }
    if let Some(s) = start.filter(|s| *s > 5.0) {
        cmd.arg(format!("--start={}", s as i64));
    }
    cmd.arg(&url).stdout(Stdio::null()).stderr(Stdio::null());

    match cmd.spawn() {
        Ok(player) => {
            {
                let mut state = app.state.lock().unwrap();
                state.player = Some(player);
            }
            track_mpv(app, entry);
            json!({ "ok": true, "mode": "mpv", "title": title, "quality": variant,
                    "segments": segments, "url": url })
        }
        Err(e) => {
            app.state.lock().unwrap().error = format!("mpv: {e}");
            json!({ "ok": false, "error": format!("mpv: {e}") })
        }
    }
}

/// Write the subtitle next to the cache so mpv can load it as a file.
fn subtitle_path(app: &App) -> Option<PathBuf> {
    let state = app.state.lock().unwrap();
    let session = state.session.as_ref()?.lock().unwrap();
    let body = session.subtitle.clone()?;
    let dir = api::cache_dir();
    fs::create_dir_all(&dir).ok()?;
    let path = dir.join("sub.vtt");
    fs::write(&path, body).ok()?;
    Some(path)
}

fn mpv_prop(name: &str) -> Option<f64> {
    let mut stream = UnixStream::connect(IPC).ok()?;
    stream.set_read_timeout(Some(Duration::from_millis(1500))).ok()?;
    let cmd = json!({ "command": ["get_property", name] }).to_string() + "\n";
    use std::io::Write;
    stream.write_all(cmd.as_bytes()).ok()?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.contains(&b'\n') {
            break;
        }
    }
    let line = String::from_utf8_lossy(&buf);
    let value: Value = serde_json::from_str(line.lines().next()?).ok()?;
    value.get("data").and_then(|d| d.as_f64())
}

fn track_mpv(app: &App, mut entry: Value) {
    thread::sleep(Duration::from_secs(3));
    loop {
        let alive = {
            let mut state = app.state.lock().unwrap();
            match state.player.as_mut() {
                Some(p) => matches!(p.try_wait(), Ok(None)),
                None => false,
            }
        };
        if !alive {
            break;
        }
        if let Some(pos) = mpv_prop("time-pos") {
            entry["position"] = json!(pos);
            if let Some(dur) = mpv_prop("duration") {
                entry["duration"] = json!(dur);
            }
            entry["updated"] = json!(now() as i64);
            history::upsert(entry.clone());
        }
        thread::sleep(Duration::from_secs(8));
    }
    if let Some(pos) = mpv_prop("time-pos") {
        entry["position"] = json!(pos);
        entry["updated"] = json!(now() as i64);
        history::upsert(entry);
    }
}

/// Only IDLIX pages may be handed to the system browser.
fn allowed_external(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    ["idlix.com", "idliku.com", "idlixku.com"]
        .iter()
        .any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

fn do_login(identifier: &str, password: &str) -> Value {
    if identifier.is_empty() || password.is_empty() {
        return json!({ "ok": false, "error": "identifier and password are required" });
    }
    let body = json!({ "identifier": identifier, "password": password });
    let (status, raw) = api::call("POST", "/api/auth/login", Some(&body), None, None, 25);
    let text = String::from_utf8_lossy(&raw).to_string();
    if status != 200 {
        let err = serde_json::from_slice::<Value>(&raw)
            .ok()
            .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(|s| s.to_string()))
            .unwrap_or_else(|| text.chars().take(120).collect());
        return json!({ "ok": false, "error": err, "captcha": text.contains("CAPTCHA") });
    }
    let payload: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let mut tokens = api::pick_tokens(&payload);
    let who = tokens.get("user").cloned().unwrap_or(json!({}));
    tokens["session_expires_at"] = payload.get("sessionExpiresAt").cloned().unwrap_or(Value::Null);
    tokens["user_id"] = who.get("id").cloned().unwrap_or(Value::Null);
    tokens["username"] = who.get("username").cloned().unwrap_or(Value::Null);
    api::save_session(&tokens);
    json!({
        "ok": true,
        "username": who.get("username"),
        "plan": who.get("plan").and_then(|p| p.get("name")).cloned().unwrap_or(Value::Null),
    })
}

fn handle(app: Arc<App>, mut request: tiny_http::Request) {
    let url = request.url().to_string();
    let path = url.split('?').next().unwrap_or("/").to_string();
    let method = request.method().clone();

    if method == Method::Get || method == Method::Head {
        if path == "/" || path == "/index.html" {
            return match fs::read(app.ui_file()) {
                Ok(body) => reply(request, 200, body, "text/html; charset=utf-8"),
                Err(e) => reply(request, 500, format!("ui.html: {e}").into_bytes(), "text/plain"),
            };
        }
        if path == "/api/trending" {
            let (status, raw) = web("/api/search/trending", false);
            return reply(request, status, raw, "application/json");
        }
        if path == "/api/genres" {
            let (status, raw) = web("/api/genres", false);
            return reply(request, status, raw, "application/json");
        }
        // /api/browse?type=movie|series&page=&genre=&year=&sort=&q=
        if path == "/api/browse" {
            let q = query_param(&url, "q");
            if !q.trim().is_empty() {
                let (status, raw) = web(&format!("/api/search?q={}", api::enc(&q)), false);
                return reply(request, status, raw, "application/json");
            }
            let kind = query_param(&url, "type");
            let base = if kind == "series" { "/api/series" } else { "/api/movies" };
            let page = query_param(&url, "page");
            let mut qs = format!(
                "?page={}&limit=24",
                if page.is_empty() { "1".to_string() } else { page }
            );
            for (key, val) in [
                ("genre", query_param(&url, "genre")),
                ("year", query_param(&url, "year")),
                ("sort", query_param(&url, "sort")),
            ] {
                if !val.is_empty() {
                    qs.push_str(&format!("&{key}={}", api::enc(&val)));
                }
            }
            let (status, raw) = web(&format!("{base}{qs}"), false);
            return reply(request, status, raw, "application/json");
        }
        // /api/home — one payload for the landing page: hero + rows
        if path == "/api/home" {
            let picks = [
                ("Trending now", "/api/movies?page=1&limit=18&sort=views"),
                ("Recommended for you", "/api/movies?page=1&limit=18&sort=rating"),
                ("New movies", "/api/movies?page=1&limit=18&sort=latest"),
                ("Series to binge", "/api/series?page=1&limit=18&sort=views"),
            ];
            let mut rows: Vec<Value> = Vec::new();
            for (title, route) in picks {
                let (status, payload) = web_json(route, false);
                if status != 200 {
                    continue;
                }
                if let Some(items) = payload.get("data").and_then(|d| d.as_array()) {
                    if !items.is_empty() {
                        rows.push(json!({ "title": title, "items": items }));
                    }
                }
            }
            let hero = rows
                .first()
                .and_then(|r| r.get("items"))
                .and_then(|i| i.as_array())
                .and_then(|a| {
                    a.iter()
                        .find(|x| {
                            x.get("backdropPath")
                                .and_then(|b| b.as_str())
                                .map(|s| !s.is_empty())
                                .unwrap_or(false)
                        })
                        .cloned()
                })
                .unwrap_or(Value::Null);
            return reply_json(request, 200, &json!({ "hero": hero, "rows": rows }));
        }
        // /api/account — profile + counters for the account panel
        if path == "/api/account" {
            let (status, payload) = web_json("/api/auth/me", true);
            if status != 200 {
                return reply_json(request, 200, &json!({ "loggedIn": false }));
            }
            let count = |key: &str| {
                payload
                    .get(key)
                    .and_then(|v| v.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0)
            };
            return reply_json(
                request,
                200,
                &json!({
                    "loggedIn": true,
                    "user": payload.get("user").cloned().unwrap_or(Value::Null),
                    "watchlist": count("watchlistIds"),
                    "favourites": count("favouriteIds"),
                }),
            );
        }
        if path == "/api/search" {
            let q = query_param(&url, "q");
            let (status, raw) = web(&format!("/api/search?q={}", api::enc(&q)), false);
            return reply(request, status, raw, "application/json");
        }
        if path == "/api/detail" {
            let slug = query_param(&url, "slug");
            for route in [format!("/api/movies/{slug}"), format!("/api/series/{slug}")] {
                let (status, raw) = web(&route, false);
                if status == 200 {
                    return reply(request, 200, raw, "application/json");
                }
            }
            return reply_json(request, 404, &json!({ "error": "not found" }));
        }
        if path == "/api/season" {
            let slug = query_param(&url, "slug");
            let n = query_param(&url, "n");
            let n = if n.is_empty() { "1".to_string() } else { n };
            let (status, raw) = web(&format!("/api/series/{slug}/season/{n}"), false);
            return reply(request, status, raw, "application/json");
        }
        if path == "/api/membership" {
            let slug = query_param(&url, "slug");
            let (uid, _) = content_id(&slug, None);
            let (watchlist, favourites) = membership();
            return reply_json(
                request,
                200,
                &json!({
                    "id": uid,
                    "inWatchlist": watchlist.contains(&uid),
                    "isFavourite": favourites.contains(&uid),
                }),
            );
        }
        if path == "/api/watchlist" || path == "/api/favourites" {
            let user = api::username();
            if user.is_empty() {
                return reply_json(request, 401, &json!({ "error": "login first" }));
            }
            let tail = if path == "/api/watchlist" {
                let page = query_param(&url, "page");
                let page = if page.is_empty() { "1".to_string() } else { page };
                format!("watchlist?page={page}")
            } else {
                "favourites".to_string()
            };
            let (status, payload) = web_json(&format!("/api/users/{user}/{tail}"), true);
            return reply_json(request, status, &payload);
        }
        if path == "/api/history" {
            return reply_json(request, 200, &json!({ "data": history::load() }));
        }
        if path == "/api/status" {
            let state = app.state.lock().unwrap();
            let playing = state
                .player
                .as_ref()
                .map(|_| true)
                .unwrap_or(false);
            return reply_json(
                request,
                200,
                &json!({
                    "playing": playing,
                    "title": state.title,
                    "quality": state.quality,
                    "error": state.error,
                    "user": api::username(),
                }),
            );
        }
        if path == "/hls/master.m3u8" {
            let state = app.state.lock().unwrap();
            let Some(session) = state.session.as_ref() else {
                return reply(request, 404, b"no active session".to_vec(), "text/plain");
            };
            let session = session.lock().unwrap();
            let body = session.playlist.join("\n") + "\n";
            return reply(request, 200, body.into_bytes(), "application/vnd.apple.mpegurl");
        }
        if path == "/hls/sub.vtt" {
            let state = app.state.lock().unwrap();
            let Some(session) = state.session.as_ref() else {
                return reply(request, 404, b"no subtitle".to_vec(), "text/plain");
            };
            let session = session.lock().unwrap();
            let Some(raw) = session.subtitle.clone() else {
                return reply(request, 404, b"no subtitle".to_vec(), "text/plain");
            };
            // the source cues carry ASS overrides ({\an8} …) that WebVTT prints
            let body = strip_ass_tags(&raw);
            return reply(request, 200, body, "text/vtt; charset=utf-8");
        }
        if let Some(index) = path.strip_prefix("/hls/seg/") {
            let Ok(index) = index.parse::<usize>() else {
                return reply(request, 404, b"no such segment".to_vec(), "text/plain");
            };
            let range = request
                .headers()
                .iter()
                .find(|h| h.field.equiv("Range"))
                .map(|h| h.value.as_str().to_string());
            let session = {
                let state = app.state.lock().unwrap();
                state.session.as_ref().map(Arc::clone)
            };
            let Some(session) = session else {
                return reply(request, 404, b"no active session".to_vec(), "text/plain");
            };
            let (status, body, content_range) = fetch_segment(&session, index, range.as_deref());
            if status == 200 || status == 206 {
                let mut response = Response::from_data(body)
                    .with_status_code(status)
                    .with_header(header("Content-Type", "video/mp2t"))
                    .with_header(header("Accept-Ranges", "bytes"))
                    .with_header(header("Cache-Control", "no-store"));
                if let Some(cr) = content_range {
                    response = response.with_header(header("Content-Range", &cr));
                }
                let _ = request.respond(response);
                return;
            }
            return reply(request, 502, format!("upstream {status}").into_bytes(), "text/plain");
        }
        if let Some(name) = path.strip_prefix("/assets/") {
            return match app.asset(name) {
                Some((body, ctype)) => reply(request, 200, body, ctype),
                None => reply(request, 404, b"no asset".to_vec(), "text/plain"),
            };
        }
        if path == "/img" {
            let target = query_param(&url, "u");
            if !target.starts_with('/') {
                return reply(request, 400, b"bad path".to_vec(), "text/plain");
            }
            let (status, body, headers) = api::get_raw(&format!("{TMDB}{target}"), &[], 20);
            if status == 200 {
                let ctype = headers
                    .get("content-type")
                    .cloned()
                    .unwrap_or_else(|| "image/jpeg".into());
                return reply(request, 200, body, &ctype);
            }
            return reply(request, 404, b"no image".to_vec(), "text/plain");
        }
        return reply(request, 404, b"not found".to_vec(), "text/plain");
    }

    if method == Method::Post {
        let mut body = String::new();
        let _ = request.as_reader().read_to_string(&mut body);
        let payload: Value = serde_json::from_str(&body).unwrap_or(json!({}));
        let text = |key: &str| -> String {
            payload
                .get(key)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };

        if path == "/api/login" {
            return reply_json(request, 200, &do_login(&text("identifier"), &text("password")));
        }
        if path == "/api/watchlist" || path == "/api/favourite" {
            let slug = text("slug");
            let kind = payload.get("type").and_then(|v| v.as_str()).map(|s| s.to_string());
            let (uid, kind) = content_id(&slug, kind.as_deref());
            if uid.is_empty() {
                return reply_json(request, 404, &json!({ "ok": false, "error": "content not found" }));
            }
            let field = if kind == "movie" { "movieId" } else { "tvSeriesId" };
            let action = text("action");
            let (route, method) = if path == "/api/watchlist" {
                ("/api/watchlist", if action == "add" || action.is_empty() { "POST" } else { "DELETE" })
            } else {
                ("/api/watchlist/favourite", if action == "remove" { "DELETE" } else { "POST" })
            };
            let (status, raw) = api::call(
                method,
                route,
                Some(&json!({ field: uid })),
                Some(true),
                Some(WEB_UA),
                25,
            );
            return reply_json(
                request,
                200,
                &json!({
                    "ok": status == 200,
                    "status": status,
                    "raw": String::from_utf8_lossy(&raw[..raw.len().min(300)]),
                }),
            );
        }
        if path == "/api/play" {
            let slug = text("slug");
            let kind = {
                let k = text("type");
                if k.is_empty() { "movie".to_string() } else { k }
            };
            let season = payload.get("season").and_then(|v| v.as_i64()).unwrap_or(1);
            let episode = payload.get("episode").and_then(|v| v.as_i64()).unwrap_or(1);
            let quality = payload
                .get("quality")
                .and_then(|v| v.as_str())
                .filter(|q| !q.is_empty())
                .map(|q| q.to_string());
            let start = payload.get("start").and_then(|v| v.as_f64());
            let mode = {
                let m = text("mode");
                if m.is_empty() { "web".to_string() } else { m }
            };
            let result = start_playback(
                &app,
                &slug,
                &kind,
                season,
                episode,
                quality.as_deref(),
                start,
                &mode,
            );
            return reply_json(request, 200, &result);
        }
        if path == "/api/progress" {
            let slug = text("slug");
            if slug.is_empty() {
                return reply_json(request, 400, &json!({ "ok": false, "error": "slug required" }));
            }
            let mut entry = history::find(&slug).unwrap_or_else(|| {
                json!({
                    "slug": slug,
                    "type": if text("type").is_empty() { "movie".to_string() } else { text("type") },
                    "title": if text("title").is_empty() { slug.clone() } else { text("title") },
                    "posterPath": payload.get("posterPath").cloned().unwrap_or(Value::Null),
                    "backdropPath": payload.get("backdropPath").cloned().unwrap_or(Value::Null),
                    "season": payload.get("season").and_then(|v| v.as_i64()).unwrap_or(1),
                    "episode": payload.get("episode").and_then(|v| v.as_i64()).unwrap_or(1),
                })
            });
            entry["position"] = json!(payload.get("position").and_then(|v| v.as_f64()).unwrap_or(0.0));
            entry["duration"] = json!(payload.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0));
            if let Some(q) = payload.get("quality").and_then(|v| v.as_str()) {
                entry["quality"] = json!(q);
            }
            entry["updated"] = json!(now() as i64);
            history::upsert(entry);
            return reply_json(request, 200, &json!({ "ok": true }));
        }
        if path == "/api/logout" {
            api::logout();
            return reply_json(request, 200, &json!({ "ok": true }));
        }
        // Open a site page in the user's real browser — the webview must stay on the app.
        if path == "/api/open-url" {
            let url = text("url");
            if !allowed_external(&url) {
                return reply_json(request, 400, &json!({ "ok": false, "error": "url not allowed" }));
            }
            let opened = Command::new("xdg-open").arg(&url).spawn().is_ok();
            return reply_json(request, 200, &json!({ "ok": opened, "url": url }));
        }
        if path == "/api/stop" {
            stop_playback(&app);
            return reply_json(request, 200, &json!({ "ok": true }));
        }
        return reply_json(request, 404, &json!({ "error": "not found" }));
    }

    reply(request, 405, b"method not allowed".to_vec(), "text/plain")
}

/// Fetch a segment without holding the session lock for the whole download, so
/// hls.js can pull several in parallel.
fn fetch_segment(
    session: &Arc<Mutex<Session>>,
    index: usize,
    range: Option<&str>,
) -> (u16, Vec<u8>, Option<String>) {
    let url = {
        let mut s = session.lock().unwrap();
        if s.needs_renewal() {
            s.renew();
        }
        match s.segment_url(index) {
            Some(u) => u,
            None => return (404, b"no such segment".to_vec(), None),
        }
    };
    let mut extra: Vec<(&str, &str)> = Vec::new();
    if let Some(r) = range {
        extra.push(("Range", r));
    }
    let (status, body, headers) = api::get_raw(&url, &extra, 45);
    if status == 200 || status == 206 {
        return (status, body, headers.get("content-range").cloned());
    }
    if matches!(status, 401 | 403 | 410) {
        // signature aged out mid-playback: renew once and retry
        let retry_url = {
            let mut s = session.lock().unwrap();
            s.expires_at = 0.0;
            s.renew();
            s.segment_url(index)
        };
        if let Some(retry_url) = retry_url {
            let (status, body, headers) = api::get_raw(&retry_url, &extra, 45);
            if status == 200 || status == 206 {
                return (status, body, headers.get("content-range").cloned());
            }
            return (status, body, None);
        }
    }
    (status, body, None)
}

fn strip_ass_tags(raw: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(raw);
    let mut out = String::with_capacity(text.len());
    let mut in_tag = false;
    for ch in text.chars() {
        match ch {
            '{' => in_tag = true,
            '}' if in_tag => in_tag = false,
            _ if in_tag => {}
            _ => out.push(ch),
        }
    }
    out.into_bytes()
}

/// Locate the repo root (ui.html + assets) from the binary, cwd, or $NETRUST_HOME.
pub fn find_root() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(home) = std::env::var("NETRUST_HOME") {
        candidates.push(PathBuf::from(home));
    }
    if let Ok(exe) = std::env::current_exe() {
        let dir = exe.parent().unwrap_or(Path::new(".")).to_path_buf();
        candidates.push(dir.clone());
        if let Some(up) = dir.parent() {
            candidates.push(up.to_path_buf());
            if let Some(up2) = up.parent() {
                candidates.push(up2.to_path_buf());
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd);
    }
    // installed layout: ui.html + assets live in the XDG data dir, so the
    // binary works from the menu no matter where the repo was cloned
    let data = std::env::var("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|_| std::env::var("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    if let Ok(data) = data {
        candidates.push(data.join("netrust"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join("Projects/netrust"));
    }
    candidates
        .into_iter()
        .find(|p| p.join("ui.html").is_file() && p.join("assets").is_dir())
}
