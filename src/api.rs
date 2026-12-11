//! HTTP client for api.idlixku.com.
//!
//! Two rules the service enforces, both learned the hard way:
//!   * catalog routes answer anonymously but 403 (`APP_SUBSCRIBER_REQUIRED`)
//!     when they carry the session cookie of a non-subscriber — so cookies go
//!     only where auth is actually needed;
//!   * `/api/watch/*` and `/api/users/*` only serve the free tier to a browser
//!     User-Agent, never to the Android one.
//!
//! Auth is a cookie session (`access_token` JWT, 15 min), not a bearer token.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

pub const API: &str = "https://api.idlixku.com";
pub const WEB_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) \
Chrome/140.0.0.0 Safari/537.36";
pub const ANDROID_UA: &str = "IDLIX-Android/0.1.58";

const PUBLIC_PREFIXES: [&str; 11] = [
    "/api/movies",
    "/api/series",
    "/api/search",
    "/api/plans",
    "/api/health",
    "/api/genres",
    "/api/people",
    "/api/collections",
    "/api/homepage",
    "/api/shorts",
    "/api/season",
];

static JAR: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static REFRESHING: AtomicBool = AtomicBool::new(false);

static CLIENT: LazyLock<reqwest::blocking::Client> = LazyLock::new(|| {
    reqwest::blocking::Client::builder()
        .user_agent(WEB_UA)
        .gzip(false)
        // HTTP/1.1 only: the API's bot check treats a rustls/reqwest HTTP/2
        // handshake as non-browser and answers `claim` with 403
        // VERIFICATION_REQUIRED, even though the identical headers over
        // HTTP/1.1 are accepted.
        .http1_only()
        .build()
        .expect("http client")
});

pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
}

pub fn session_path() -> PathBuf {
    home().join(".config/netrust/session.json")
}

pub fn cache_dir() -> PathBuf {
    home().join(".cache/netrust")
}

fn is_public(path: &str) -> bool {
    if path.starts_with("/api/plans/me") || path.starts_with("/api/search/track") {
        return false;
    }
    PUBLIC_PREFIXES.iter().any(|p| path.starts_with(p))
}

fn cookie_header() -> String {
    let jar = JAR.lock().unwrap();
    jar.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

fn jar_snapshot() -> HashMap<String, String> {
    JAR.lock().unwrap().clone()
}

/// Merge one `Set-Cookie` value into the jar. `deleted` / `null` clears it.
fn absorb_one(text: &str) {
    let pair = text.split(';').next().unwrap_or("").trim();
    let Some((name, value)) = pair.split_once('=') else {
        return;
    };
    let (name, value) = (name.trim(), value.trim());
    let mut jar = JAR.lock().unwrap();
    if value.is_empty() || value.eq_ignore_ascii_case("deleted") || value.eq_ignore_ascii_case("null") {
        jar.remove(name);
    } else {
        jar.insert(name.to_string(), value.to_string());
    }
}

fn absorb_cookies(headers: &reqwest::header::HeaderMap) {
    for raw in headers.get_all(reqwest::header::SET_COOKIE).iter() {
        if let Ok(text) = raw.to_str() {
            absorb_one(text);
        }
    }
}

fn debug_request(method: &str, url: &str, headers: &[(String, String)]) {
    if std::env::var_os("NETRUST_DEBUG").is_none() {
        return;
    }
    let shown: Vec<String> = headers
        .iter()
        .map(|(k, v)| {
            if k.eq_ignore_ascii_case("cookie") {
                let cookies: Vec<String> = v
                    .split(';')
                    .filter_map(|c| c.split_once('='))
                    .map(|(n, val)| format!("{}={}b", n.trim(), val.trim().len()))
                    .collect();
                format!("cookie[{cookies:?}]")
            } else {
                format!("{k}={}", &v[..v.len().min(40)])
            }
        })
        .collect();
    eprintln!("--> {method} {url} {shown:?}");
}

static TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

/// API calls go through curl. The service fingerprints the TLS handshake and
/// the header casing: the byte-identical request from reqwest — rustls *or*
/// native-tls, HTTP/1.1 *or* /2 — is answered `403 VERIFICATION_REQUIRED` on
/// `claim`, while curl and python-urllib get 200. curl ships on every target
/// and already looks like a client the API accepts, so it does the talking.
/// Media (playlists, segments) still uses reqwest: the CDN does not care.
fn curl_send(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    timeout: u64,
) -> Option<(u16, Vec<u8>)> {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = std::env::temp_dir().join(format!("netrust-{}-{seq}.body", std::process::id()));

    let mut cmd = Command::new("curl");
    cmd.arg("-sS")
        .arg("--http1.1")
        .arg("-X")
        .arg(method)
        .arg("-m")
        .arg(timeout.max(5).to_string())
        .arg("-D")
        .arg("-")
        .arg("-o")
        .arg(&tmp)
        .arg("--compressed");
    for (k, v) in headers {
        cmd.arg("-H").arg(format!("{k}: {v}"));
    }
    if body.is_some() {
        cmd.arg("--data-binary").arg("@-");
    }
    cmd.arg(url);
    if std::env::var_os("NETRUST_DEBUG").is_some() {
        eprintln!("curl {:?}", cmd);
    }
    cmd.stdin(if body.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().ok()?;
    if let Some(bytes) = body {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(bytes);
        }
    }
    let out = child.wait_with_output().ok()?;
    if std::env::var_os("NETRUST_DEBUG").is_some() {
        eprintln!("curl stderr: {}", String::from_utf8_lossy(&out.stderr));
    }

    let head = String::from_utf8_lossy(&out.stdout);
    if std::env::var_os("NETRUST_DEBUG").is_some() {
        for line in head.lines() {
            if line.to_ascii_lowercase().starts_with("set-cookie") {
                eprintln!("  set-cookie: {}", &line[..line.len().min(70)]);
            }
        }
    }
    let mut status = 0u16;
    for line in head.lines() {
        if let Some(rest) = line.strip_prefix("HTTP/") {
            if let Some(code) = rest.split_whitespace().nth(1) {
                status = code.parse().unwrap_or(0);
            }
        } else if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("set-cookie") {
                absorb_one(value.trim());
            }
        }
    }
    if status == 0 {
        let err = String::from_utf8_lossy(&out.stderr);
        let _ = fs::remove_file(&tmp);
        return Some((0, err.into_owned().into_bytes()));
    }
    let bytes = fs::read(&tmp).unwrap_or_default();
    let _ = fs::remove_file(&tmp);
    Some((status, bytes))
}

/// One request. Status 0 means transport failure (mirrors the Python client).
fn send(
    method: &str,
    url: &str,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    timeout: u64,
) -> (u16, Vec<u8>) {
    debug_request(method, url, &headers);
    if let Some(result) = curl_send(method, url, &headers, body.as_deref(), timeout) {
        return result;
    }

    // curl missing — fall back to reqwest (works for everything except claim)
    let verb = reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET);
    let mut req = CLIENT
        .request(verb, url)
        .timeout(Duration::from_secs(timeout.max(5)));
    for (k, v) in headers {
        req = req.header(k, v);
    }
    if let Some(bytes) = body {
        req = req.body(bytes);
    }
    match req.send() {
        Ok(resp) => {
            let status = resp.status().as_u16();
            absorb_cookies(resp.headers());
            let body = resp.bytes().map(|b| b.to_vec()).unwrap_or_default();
            (status, body)
        }
        Err(e) => (0, format!("{e}").into_bytes()),
    }
}

fn base_headers(ua: &str) -> Vec<(String, String)> {
    vec![
        ("User-Agent".into(), ua.to_string()),
        ("Accept".into(), "application/json".into()),
        (
            "Accept-Language".into(),
            "id-ID,id;q=0.9,en;q=0.8".into(),
        ),
        ("Origin".into(), "https://z3.idlixku.com".into()),
        ("Referer".into(), "https://z3.idlixku.com/".into()),
        ("Connection".into(), "close".into()),
    ]
}

/// Rotate the 15-minute access_token through the refresh cookie.
pub fn refresh_session() -> bool {
    if REFRESHING.swap(true, Ordering::SeqCst) {
        return false;
    }
    let result = (|| {
        if jar_snapshot().is_empty() {
            return false;
        }
        let mut headers = base_headers(&ANDROID_UA);
        headers.push(("Content-Type".into(), "application/json".into()));
        headers.push(("Cookie".into(), cookie_header()));
        let (status, raw) = send("POST", &format!("{API}/api/auth/refresh"), headers, Some(b"{}".to_vec()), 20);
        if status != 200 {
            return false;
        }
        let Ok(payload) = serde_json::from_slice::<Value>(&raw) else {
            return false;
        };
        let mut tokens = pick_tokens(&payload);
        let user = payload
            .get("user")
            .cloned()
            .or_else(|| load_session().get("user").cloned())
            .unwrap_or_else(|| json!({}));
        tokens["user"] = user;
        tokens["session_expires_at"] = payload.get("sessionExpiresAt").cloned().unwrap_or(Value::Null);
        tokens["user_id"] = tokens["user"].get("id").cloned().unwrap_or(Value::Null);
        tokens["username"] = tokens["user"].get("username").cloned().unwrap_or(Value::Null);
        if tokens["refresh_token"].is_null() {
            tokens["refresh_token"] = jar_snapshot()
                .get("refresh_token")
                .map(|v| Value::String(v.clone()))
                .unwrap_or(Value::Null);
        }
        save_session(&tokens);
        true
    })();
    REFRESHING.store(false, Ordering::SeqCst);
    result
}

/// One API call. `auth` defaults to "not a public route"; an expired
/// access_token is refreshed once and the call retried.
pub fn call(
    method: &str,
    path: &str,
    body: Option<&Value>,
    auth: Option<bool>,
    ua: Option<&str>,
    timeout: u64,
) -> (u16, Vec<u8>) {
    let url = if path.starts_with("http") {
        path.to_string()
    } else {
        format!("{API}{path}")
    };
    let mut headers = base_headers(ua.unwrap_or(ANDROID_UA));
    let payload = body.map(|b| serde_json::to_vec(b).unwrap_or_default());
    if payload.is_some() {
        headers.push(("Content-Type".into(), "application/json".into()));
    }
    let with_cookies = auth.unwrap_or_else(|| !is_public(path)) && !jar_snapshot().is_empty();
    if with_cookies {
        headers.push(("Cookie".into(), cookie_header()));
    }

    let (status, raw) = send(method, &url, headers.clone(), payload.clone(), timeout);
    // 401 with a cookie session means the 15-minute access_token aged out.
    if status == 401 && with_cookies && refresh_session() {
        let mut retry = headers;
        for h in retry.iter_mut() {
            if h.0 == "Cookie" {
                h.1 = cookie_header();
            }
        }
        return send(method, &url, retry, payload, timeout);
    }
    (status, raw)
}

// ------------------------------------------------------------------- session

pub fn load_session() -> Value {
    fs::read(session_path())
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .unwrap_or_else(|| json!({}))
}

/// Restore the cookies saved by a previous login.
pub fn jar_load() {
    let session = load_session();
    if let Some(cookies) = session.get("cookies").and_then(|c| c.as_object()) {
        let mut jar = JAR.lock().unwrap();
        for (k, v) in cookies {
            if let Some(text) = v.as_str() {
                jar.insert(k.clone(), text.to_string());
            }
        }
    }
}

pub fn save_session(data: &Value) {
    let path = session_path();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let mut out = data.clone();
    let jar = jar_snapshot();
    if !jar.is_empty() {
        if let Some(obj) = out.as_object_mut() {
            let mut cookies = Map::new();
            for (k, v) in jar {
                cookies.insert(k, Value::String(v));
            }
            obj.insert("cookies".into(), Value::Object(cookies));
        }
    }
    let text = serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".into());
    if fs::write(&path, text).is_ok() {
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
}

pub fn username() -> String {
    load_session()
        .get("username")
        .and_then(|u| u.as_str())
        .unwrap_or("")
        .to_string()
}

/// Drop the cookie jar and the on-disk session — the account panel's sign out.
pub fn logout() {
    JAR.lock().unwrap().clear();
    let _ = fs::remove_file(session_path());
}

/// Token field names are not documented; accept the variants the payload may use.
pub fn pick_tokens(payload: &Value) -> Value {
    fn dig<'a>(d: &'a Value, names: &[&str]) -> Option<&'a str> {
        for n in names {
            if let Some(s) = d.get(*n).and_then(|v| v.as_str()) {
                return Some(s);
            }
        }
        let inner = d
            .get("data")
            .filter(|v| v.is_object())
            .or_else(|| d.get("tokens"));
        if let Some(inner) = inner {
            for n in names {
                if let Some(s) = inner.get(*n).and_then(|v| v.as_str()) {
                    return Some(s);
                }
            }
        }
        None
    }

    let access = dig(payload, &["access_token", "accessToken", "token", "access"]);
    let refresh = dig(payload, &["refresh_token", "refreshToken", "refresh"]);
    let user = payload
        .get("user")
        .cloned()
        .or_else(|| payload.get("data").and_then(|d| d.get("user")).cloned())
        .unwrap_or_else(|| json!({}));
    json!({
        "access_token": access,
        "refresh_token": refresh,
        "user": user,
        "saved_at": now() as i64,
    })
}

pub fn access_token() -> Option<String> {
    load_session()
        .get("access_token")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

/// Percent-encode a query value (space → %20, keeps it URL-safe).
pub fn enc(value: &str) -> String {
    percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// Raw GET for media (playlists, segments, subtitles): no JSON headers, no
/// cookie session — the CDN only wants the browser UA and the signed token.
/// Returns (status, body, lowercase response headers).
pub fn get_raw(url: &str, extra: &[(&str, &str)], timeout: u64) -> (u16, Vec<u8>, HashMap<String, String>) {
    let mut req = CLIENT
        .get(url)
        .timeout(Duration::from_secs(timeout.max(5)))
        .header("User-Agent", WEB_UA)
        .header("Referer", "https://z3.idlixku.com/");
    for (k, v) in extra {
        req = req.header(*k, *v);
    }
    match req.send() {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let headers = resp
                .headers()
                .iter()
                .map(|(k, v)| {
                    (
                        k.as_str().to_ascii_lowercase(),
                        v.to_str().unwrap_or("").to_string(),
                    )
                })
                .collect::<HashMap<_, _>>();
            let body = resp.bytes().map(|b| b.to_vec()).unwrap_or_default();
            (status, body, headers)
        }
        Err(e) => (0, format!("{e}").into_bytes(), HashMap::new()),
    }
}

/// The redeem token travels inside `t=`; slashes must stay readable.
pub fn enc_token(value: &str) -> String {
    value
        .chars()
        .map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' | '/' => c.to_string(),
            other => other
                .to_string()
                .bytes()
                .map(|b| format!("%{b:02X}"))
                .collect(),
        })
        .collect()
}
