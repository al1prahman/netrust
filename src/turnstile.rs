//! Client for the local Turnstile solver (Theyka/Turnstile-Solver).
//!
//! Guest playback — no IDLIX account — is gated by a Cloudflare Turnstile
//! widget. `play-info` hands back `verification: {siteKey, action}`, and every
//! claim after the preroll answers `403 VERIFICATION_REQUIRED` until a token is
//! presented. The solver renders that widget for the target URL (so the token
//! carries the right hostname) and returns the response token.
//!
//! Endpoints: `GET /turnstile?url=&sitekey=&action=` → `{"task_id": …}`,
//! `GET /result?id=…` → `{"value": "<token>"}` or `{"value": "CAPTCHA_FAIL"}`.

use std::thread::sleep;
use std::time::Duration;

use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::Value;

use crate::api::{self, now};

/// Base URL of the solver; override with `NETRUST_SOLVER`.
pub fn base() -> String {
    std::env::var("NETRUST_SOLVER")
        .unwrap_or_else(|_| "http://127.0.0.1:5000".to_string())
        .trim_end_matches('/')
        .to_string()
}

/// Is the solver answering? Cheap enough to call from `/api/status`.
pub fn available() -> bool {
    let (status, _) = api::call("GET", &format!("{}/", base()), None, Some(false), None, 2);
    status == 200
}

fn get_json(path: &str, timeout: u64) -> Result<(u16, Value), String> {
    let (status, raw) = api::call("GET", path, None, Some(false), None, timeout);
    let value = serde_json::from_slice::<Value>(&raw).unwrap_or(Value::Null);
    Ok((status, value))
}

/// Solve the widget for `page_url` and return the response token.
///
/// Blocks for as long as the solver needs (typically 7–20 s, hard cap 150 s).
pub fn solve(page_url: &str, sitekey: &str, action: &str) -> Result<String, String> {
    let enc = |s: &str| utf8_percent_encode(s, NON_ALPHANUMERIC).to_string();
    let ask = format!(
        "{}/turnstile?url={}&sitekey={}&action={}",
        base(),
        enc(page_url),
        enc(sitekey),
        enc(action)
    );
    let (status, body) = get_json(&ask, 15)?;
    if status != 200 && status != 202 {
        return Err(format!(
            "solver menolak permintaan [{status}] {}",
            body.to_string().chars().take(120).collect::<String>()
        ));
    }
    let task = body
        .get("task_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("solver returned no task_id: {body}"))?
        .to_string();

    let deadline = now() + 150.0;
    while now() < deadline {
        sleep(Duration::from_secs(2));
        let (_, body) = get_json(&format!("{}/result?id={task}", base()), 10)?;
        let value = body.get("value").and_then(|v| v.as_str()).unwrap_or("");
        match value {
            "" | "CAPTCHA_NOT_READY" => continue,
            "CAPTCHA_FAIL" => return Err("solver could not finish the Turnstile challenge".into()),
            token => return Ok(token.to_string()),
        }
    }
    Err("solver timeout (150 s)".into())
}
