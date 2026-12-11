//! The playback chain, and the session that keeps it alive.
//!
//! `play-info` hands back a gate (15 s preroll, free tier capped at 1080p),
//! `claim` waits that gate out and returns a pentos claim, `redeem` turns the
//! claim into a signed HLS master URL valid for an hour. A movie runs longer
//! than that, so every segment request re-signs through `refresh-claim` →
//! `redeem` before the old signature dies.

use std::thread::sleep;
use std::time::Duration;

use serde_json::{json, Value};

use crate::api::{self, now, WEB_UA};

/// slug → (contentType, uuid, human label). Movies and episodes are the only
/// two content types the watch API accepts.
pub fn resolve_content(slug: &str, season: i64, episode: i64) -> Result<(String, String, String), String> {
    let (status, raw) = api::call("GET", &format!("/api/movies/{slug}"), None, Some(false), None, 25);
    if status == 200 {
        let data: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        if let Some(id) = data.get("id").and_then(|v| v.as_str()) {
            let title = data.get("title").and_then(|v| v.as_str()).unwrap_or(slug);
            return Ok(("movie".into(), id.to_string(), title.to_string()));
        }
    }
    let (status, raw) = api::call("GET", &format!("/api/series/{slug}"), None, Some(false), None, 25);
    if status != 200 {
        return Err(format!("no movie or series with slug {slug}"));
    }
    let show: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let (status, raw) = api::call(
        "GET",
        &format!("/api/series/{slug}/season/{season}"),
        None,
        Some(false),
        None,
        25,
    );
    if status != 200 {
        return Err(format!("season {season} [{status}]"));
    }
    let data: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let episodes = data
        .get("season")
        .and_then(|s| s.get("episodes"))
        .and_then(|e| e.as_array())
        .cloned()
        .unwrap_or_default();
    for ep in episodes {
        if ep.get("episodeNumber").and_then(|v| v.as_i64()) == Some(episode) {
            let name = ep.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let title = show.get("title").and_then(|v| v.as_str()).unwrap_or(slug);
            let label = format!("{title} S{season:02}E{episode:02} {name}").trim().to_string();
            if let Some(id) = ep.get("id").and_then(|v| v.as_str()) {
                return Ok(("episode".into(), id.to_string(), label));
            }
        }
    }
    Err(format!("season {season} has no episode {episode}"))
}

/// Public detail payload for a slug, plus which route answered.
pub fn detail(slug: &str) -> (String, Value) {
    for (kind, route) in [
        ("movie", format!("/api/movies/{slug}")),
        ("series", format!("/api/series/{slug}")),
    ] {
        let (status, raw) = api::call("GET", &route, None, Some(false), None, 25);
        if status == 200 {
            if let Ok(v) = serde_json::from_slice::<Value>(&raw) {
                return (kind.to_string(), v);
            }
        }
    }
    (String::new(), Value::Null)
}

pub struct Session {
    pub kind: String,
    pub content_id: String,
    pub label: String,
    pub title: String,
    pub quality: String,
    /// (origin, path) without the token query
    pub segments: Vec<(String, String)>,
    /// playlist lines; segment lines already point at `/hls/seg/<n>`
    pub playlist: Vec<String>,
    pub subtitle: Option<Vec<u8>>,
    pub token: String,
    pub expires_at: f64,
    pub renewal: String,
    pub progress: String,
    pub video_id: String,
    /// no account: the server caps the stream and asks for a Turnstile token
    pub guest: bool,
    pub max_height: i64,
    /// (siteKey, action) from `play-info`, needed to solve the widget
    pub verification: Option<(String, String)>,
    /// slug the session was opened for; the solver needs the page URL
    slug: String,
    season: i64,
    episode: i64,
    /// signed master URL, kept so a quality change can re-parse
    master_url: Option<String>,
    claim: Value,
}

impl Session {
    /// Full open: gate → claim → redeem → playlist.
    pub fn open(slug: &str, season: i64, episode: i64, quality: Option<&str>) -> Result<Session, String> {
        let (kind, content_id, label) = resolve_content(slug, season, episode)?;
        let mut session = Session {
            kind,
            content_id,
            label,
            title: String::new(),
            quality: String::new(),
            segments: Vec::new(),
            playlist: Vec::new(),
            subtitle: None,
            token: String::new(),
            expires_at: 0.0,
            renewal: String::new(),
            progress: String::new(),
            video_id: String::new(),
            guest: false,
            max_height: 0,
            verification: None,
            slug: slug.to_string(),
            season,
            episode,
            master_url: None,
            claim: Value::Null,
        };
        session.open_gate()?;
        session.redeem()?;
        if let Some(want) = quality {
            if !want.is_empty() && want != session.quality {
                // the master was already parsed at max bandwidth; re-pick if asked
                if let Some(url) = session.master_url.clone() {
                    session.segments.clear();
                    session.playlist.clear();
                    session.load_playlist(&url, Some(want))?;
                }
            }
        }
        Ok(session)
    }

    /// Page the widget must be solved on — Turnstile binds the token to the
    /// hostname, so the solver has to render it for this exact origin.
    fn page_url(&self) -> String {
        if self.kind == "episode" {
            format!(
                "https://z3.idlixku.com/series/{}/season/{}/episode/{}",
                self.slug, self.season, self.episode
            )
        } else {
            format!("https://z3.idlixku.com/movie/{}", self.slug)
        }
    }

    fn open_gate(&mut self) -> Result<(), String> {
        let (status, raw) = api::call(
            "GET",
            &format!("/api/watch/play-info/{}/{}", self.kind, self.content_id),
            None,
            None,
            Some(WEB_UA),
            25,
        );
        if status != 200 {
            return Err(format!("play-info [{status}] {}", String::from_utf8_lossy(&raw[..raw.len().min(200)])));
        }
        let info: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
        self.guest = info.get("viewerTier").and_then(|v| v.as_str()) == Some("guest");
        self.max_height = info.get("maxHeight").and_then(|v| v.as_i64()).unwrap_or(0);
        self.verification = info
            .get("verification")
            .and_then(|v| {
                let key = v.get("siteKey").and_then(|s| s.as_str())?;
                let action = v.get("action").and_then(|s| s.as_str()).unwrap_or("play");
                Some((key.to_string(), action.to_string()))
            });
        if std::env::var_os("NETRUST_DEBUG").is_some() {
            eprintln!(
                "play-info: tier={:?} max={:?} preroll={:?} verification={:?}",
                info.get("viewerTier"),
                info.get("maxHeight"),
                info.pointer("/preroll/countdownSec"),
                self.verification
            );
        }
        let gate = info
            .get("gateToken")
            .and_then(|v| v.as_str())
            .ok_or("play-info carried no gateToken")?
            .to_string();

        let deadline = now() + 240.0;
        let mut claim: Option<Value> = None;
        let mut token: Option<String> = None;
        let mut tried_solver = false;
        while now() < deadline {
            let body = match &token {
                Some(t) => json!({ "gateToken": gate, "verificationToken": t }),
                None => json!({ "gateToken": gate }),
            };
            let (status, raw) = api::call(
                "POST",
                "/api/watch/session/claim",
                Some(&body),
                None,
                Some(WEB_UA),
                25,
            );
            let text = String::from_utf8_lossy(&raw).to_string();
            if status == 403 && text.contains("VERIFICATION_REQUIRED") {
                // Guest tier: the preroll is served, then the server wants a
                // Cloudflare Turnstile token. A token solved off-page (local
                // solver) is rejected — Cloudflare validates the challenge
                // against the page that rendered it — so this only succeeds if
                // the widget was solved on the site itself. Try the solver once,
                // then explain instead of looping.
                if !tried_solver && crate::turnstile::available() {
                    tried_solver = true;
                    if let Some((sitekey, action)) = self.verification.clone() {
                        if std::env::var_os("NETRUST_DEBUG").is_some() {
                            eprintln!("verification: trying the solver {sitekey} ({action})");
                        }
                        // a flaky solver must not hide the real explanation
                        match crate::turnstile::solve(&self.page_url(), &sitekey, &action) {
                            Ok(t) => {
                                token = Some(t);
                                continue;
                            }
                            Err(e) => {
                                if std::env::var_os("NETRUST_DEBUG").is_some() {
                                    eprintln!("solver: {e}");
                                }
                            }
                        }
                    }
                }
                return Err(
                    "guest mode: the server wants a Turnstile token that only passes when \
                     it is solved on the site's own page. Sign in with a free account \
                     (1080p) or watch in a browser (720p)."
                        .to_string(),
                );
            }
            if status != 200 {
                return Err(format!("claim [{status}] {}", &text[..text.len().min(200)]));
            }
            let data: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
            if data.get("kind").and_then(|v| v.as_str()) != Some("pending") {
                claim = Some(data);
                break;
            }
            let left = data.get("remainingMs").and_then(|v| v.as_f64()).unwrap_or(1500.0) / 1000.0;
            sleep(Duration::from_secs_f64((left + 0.3).max(0.8)));
        }
        let claim = claim.ok_or("claim never left 'pending'")?;
        self.title = claim.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
        self.renewal = claim.get("renewalToken").and_then(|v| v.as_str()).unwrap_or("").to_string();
        self.progress = claim.get("progressToken").and_then(|v| v.as_str()).unwrap_or("").to_string();
        self.video_id = claim.get("videoId").and_then(|v| v.as_str()).unwrap_or("").to_string();
        self.claim = claim;
        Ok(())
    }

    /// claim → signed master URL. Sets `token` / `expires_at`; parses the
    /// playlist the first time.
    pub fn redeem(&mut self) -> Result<(), String> {
        let mut path = self
            .claim
            .get("redeemUrl")
            .and_then(|v| v.as_str())
            .unwrap_or("/watch/session/redeem")
            .to_string();
        if path.starts_with("/watch/") {
            path = format!("/api{path}");
        }
        let claim = self.claim.get("claim").cloned().unwrap_or(Value::Null);
        let (status, raw) = api::call(
            "POST",
            &path,
            Some(&json!({ "claim": claim, "mode": "browser" })),
            None,
            Some(WEB_UA),
            25,
        );
        if status != 200 {
            return Err(format!("redeem [{status}] {}", String::from_utf8_lossy(&raw[..raw.len().min(200)])));
        }
        let data: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
        if data.get("code").and_then(|v| v.as_str()) != Some("ok") {
            return Err("redeem refused".into());
        }
        let url = data
            .get("url")
            .and_then(|v| v.as_str())
            .ok_or("redeem carried no url")?
            .to_string();
        let token = url
            .split_once('?')
            .map(|(_, q)| {
                q.split('&')
                    .find_map(|p| p.strip_prefix("t="))
                    .unwrap_or("")
                    .to_string()
            })
            .unwrap_or_default();
        if token.is_empty() {
            return Err("redeem url has no t= token".into());
        }
        self.token = token;
        self.expires_at = data
            .get("expiresAt")
            .and_then(|v| v.as_f64())
            .unwrap_or_else(|| now() + 3600.0);

        if self.segments.is_empty() {
            self.master_url = Some(url.clone());
            self.load_playlist(&url, None)?;
            if let Some(subs) = data.get("subtitles").and_then(|s| s.as_array()) {
                self.subtitle = fetch_subtitle(subs);
            }
        }
        Ok(())
    }

    fn load_playlist(&mut self, master_url: &str, want: Option<&str>) -> Result<(), String> {
        let (status, master, _) = api::get_raw(master_url, &[], 25);
        if status != 200 {
            return Err(format!("master [{status}]"));
        }
        let text = String::from_utf8_lossy(&master).to_string();

        let mut variants: Vec<(String, u64, String)> = Vec::new();
        let (mut name, mut bandwidth) = (String::new(), 0u64);
        for line in text.lines().map(str::trim) {
            if line.starts_with("#EXT-X-STREAM-INF") {
                name = attr(line, "NAME").unwrap_or_default();
                bandwidth = attr(line, "BANDWIDTH")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
            } else if !line.is_empty() && !line.starts_with('#') {
                variants.push((name.clone(), bandwidth, line.to_string()));
            }
        }
        if variants.is_empty() {
            return Err("master playlist has no variants".into());
        }
        let chosen = want
            .filter(|w| !w.is_empty())
            .and_then(|w| variants.iter().find(|v| v.0 == w).cloned())
            .unwrap_or_else(|| variants.iter().max_by_key(|v| v.1).cloned().unwrap());

        let (scheme, netloc, dir) = split_url(master_url);
        let base = format!("{scheme}://{netloc}{dir}");
        // Playlist entries are either absolute URLs, root-relative paths (`/v/…`) or
        // plain file names. Root-relative ones must join with the origin, not the dir,
        // otherwise the path prefix is duplicated and the CDN answers 404.
        let resolve = |line: &str| -> String {
            if line.starts_with("http") {
                line.to_string()
            } else if line.starts_with('/') {
                format!("{scheme}://{netloc}{line}")
            } else {
                format!("{base}{line}")
            }
        };
        let query = format!("?t={}", api::enc_token(&self.token));
        let variant_url = resolve(&chosen.2);
        let variant_url = if variant_url.contains('?') {
            format!("{variant_url}&t={}", api::enc_token(&self.token))
        } else {
            format!("{variant_url}{query}")
        };
        let (status, media, _) = api::get_raw(&variant_url, &[], 25);
        if status != 200 {
            return Err(format!(
                "variant [{status}] url={variant_url} body={}",
                String::from_utf8_lossy(&media[..media.len().min(200)])
            ));
        }
        self.quality = if !chosen.0.is_empty() {
            chosen.0.clone()
        } else if chosen.1 > 0 {
            format!("{}kbps", chosen.1 / 1000)
        } else {
            "auto".to_string()
        };

        let text = String::from_utf8_lossy(&media).to_string();
        let mut lines: Vec<String> = Vec::new();
        for line in text.lines().map(str::trim) {
            if line.is_empty() {
                continue;
            }
            if line.starts_with('#') {
                lines.push(line.to_string());
            } else {
                let absolute = resolve(line);
                let (origin, path) = split_origin(&absolute);
                self.segments.push((origin, path));
                lines.push(format!("/hls/seg/{}", self.segments.len() - 1));
            }
        }
        if self.segments.is_empty() {
            return Err("variant playlist had no segments".into());
        }
        if !lines.iter().any(|l| l.starts_with("#EXT-X-ENDLIST")) {
            lines.push("#EXT-X-ENDLIST".into());
        }
        self.playlist = lines;
        Ok(())
    }

    pub fn needs_renewal(&self) -> bool {
        now() > self.expires_at - 180.0
    }

    /// Rotate the signature without touching the position: refresh-claim → redeem.
    pub fn renew(&mut self) -> bool {
        if !self.needs_renewal() {
            return true;
        }
        let mut body = json!({ "renewalToken": self.renewal });
        if !self.progress.is_empty() {
            body["progressToken"] = Value::String(self.progress.clone());
        }
        let (status, raw) = api::call(
            "POST",
            "/api/watch/session/refresh-claim",
            Some(&body),
            None,
            Some(WEB_UA),
            25,
        );
        if status != 200 {
            return false;
        }
        let Ok(data) = serde_json::from_slice::<Value>(&raw) else {
            return false;
        };
        if data.get("kind").and_then(|v| v.as_str()) != Some("pentos") {
            return false;
        }
        if let Some(vid) = data.get("videoId").and_then(|v| v.as_str()) {
            if !self.video_id.is_empty() && vid != self.video_id {
                return false; // a different stream: cannot continue this playlist
            }
        }
        self.renewal = data
            .get("renewalToken")
            .and_then(|v| v.as_str())
            .unwrap_or(&self.renewal)
            .to_string();
        self.progress = data
            .get("progressToken")
            .and_then(|v| v.as_str())
            .unwrap_or(&self.progress)
            .to_string();
        self.claim = data;
        self.redeem().is_ok()
    }

    pub fn segment_url(&self, index: usize) -> Option<String> {
        let (origin, path) = self.segments.get(index)?;
        Some(format!("{origin}{path}?t={}", api::enc_token(&self.token)))
    }

    /// Fetch one segment, renewing once if the CDN says the token is stale.
    pub fn fetch_segment(&mut self, index: usize, range: Option<&str>) -> (u16, Vec<u8>, Option<String>) {
        for attempt in 0..2 {
            if self.needs_renewal() {
                self.renew();
            }
            let Some(url) = self.segment_url(index) else {
                return (404, b"no such segment".to_vec(), None);
            };
            let mut extra: Vec<(&str, &str)> = Vec::new();
            if let Some(r) = range {
                extra.push(("Range", r));
            }
            let (status, body, headers) = api::get_raw(&url, &extra, 45);
            if matches!(status, 200 | 206) {
                return (status, body, headers.get("content-range").cloned());
            }
            if matches!(status, 401 | 403 | 410) && attempt == 0 {
                self.expires_at = 0.0; // force renewal, retry once
                continue;
            }
            return (status, body, None);
        }
        (502, b"exhausted".to_vec(), None)
    }
}

/// `master_url` is kept so a quality change can re-parse without a new redeem.
impl Session {
    pub fn master(&self) -> Option<String> {
        self.master_url.clone()
    }
}

fn fetch_subtitle(subs: &[Value]) -> Option<Vec<u8>> {
    let url = subs
        .iter()
        .find_map(|s| s.get("path").and_then(|p| p.as_str()))
        .or_else(|| subs.first().and_then(|s| s.get("path").and_then(|p| p.as_str())))?;
    let (status, body, _) = api::get_raw(url, &[], 25);
    if status == 200 { Some(body) } else { None }
}

/// `NAME="1080p"` → `1080p`
fn attr(line: &str, key: &str) -> Option<String> {
    let needle = format!("{key}=\"");
    let start = line.find(&needle)? + needle.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// `https://host/a/b/c.json?t=…` → ("https", "host", "/a/b/")
fn split_url(url: &str) -> (String, String, String) {
    let (scheme, rest) = url.split_once("://").unwrap_or(("https", url));
    let rest = rest.split('?').next().unwrap_or(rest);
    let (netloc, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let dir = match path.rfind('/') {
        Some(i) => &path[..=i],
        None => "/",
    };
    (scheme.to_string(), netloc.to_string(), dir.to_string())
}

/// Absolute URL → (origin, path-with-leading-slash), used for segment replay.
fn split_origin(url: &str) -> (String, String) {
    let (scheme, rest) = url.split_once("://").unwrap_or(("https", url));
    let rest = rest.split('?').next().unwrap_or(rest);
    match rest.find('/') {
        Some(i) => (
            format!("{scheme}://{}", &rest[..i]),
            rest[i..].to_string(),
        ),
        None => (format!("{scheme}://{rest}"), "/".to_string()),
    }
}
