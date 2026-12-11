//! netrust — terminal client: catalog, account, library.
//!
//!   netrust trending
//!   netrust search dune
//!   netrust info dune-2021
//!   netrust episodes dune-prophecy-2024 --season 1
//!   netrust whoami
//!   netrust refresh
//!   netrust watchlist | favourite
//!   netrust history

use std::process::ExitCode;

use serde_json::Value;

use netrust::api::{self, WEB_UA};
use netrust::history;
use netrust::playback;
use netrust::server;

fn get(path: &str, auth: Option<bool>, ua: Option<&str>) -> (u16, Vec<u8>) {
    api::call("GET", path, None, auth, ua, 25)
}

fn as_json(raw: &[u8]) -> Value {
    serde_json::from_slice(raw).unwrap_or_else(|_| Value::Null)
}

fn show(status: u16, raw: &[u8]) {
    println!("[{status}] {}b", raw.len());
    match serde_json::from_slice::<Value>(raw) {
        Ok(v) => println!(
            "{}",
            serde_json::to_string_pretty(&v)
                .unwrap_or_default()
                .chars()
                .take(800)
                .collect::<String>()
        ),
        Err(_) => println!("{}", String::from_utf8_lossy(&raw[..raw.len().min(800)])),
    }
}

fn cmd_search(query: &str) -> ExitCode {
    let (status, raw) = get(&format!("/api/search?q={}", api::enc(query)), None, None);
    if status != 200 {
        show(status, &raw);
        return ExitCode::FAILURE;
    }
    let data = as_json(&raw);
    let rows = data.get("results").and_then(|r| r.as_array()).cloned().unwrap_or_default();
    for item in rows.iter().take(20) {
        let kind = item.get("contentType").and_then(|v| v.as_str()).unwrap_or("?");
        let slug = item.get("slug").and_then(|v| v.as_str()).unwrap_or("");
        let year = item
            .get("releaseDate")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .chars()
            .take(4)
            .collect::<String>();
        let quality = item.get("quality").and_then(|v| v.as_str()).unwrap_or("");
        let title = item.get("title").and_then(|v| v.as_str()).unwrap_or("");
        println!("{kind:9} {slug:45} {year:4}  {quality:10} {title}");
    }
    let total = data.get("total").and_then(|v| v.as_i64()).unwrap_or(rows.len() as i64);
    println!("-- {} of {total}", rows.len().min(20));
    ExitCode::SUCCESS
}

fn cmd_info(slug: &str) -> ExitCode {
    for path in [format!("/api/movies/{slug}"), format!("/api/series/{slug}")] {
        let (status, raw) = get(&path, Some(false), None);
        if status != 200 {
            continue;
        }
        let data = as_json(&raw);
        for key in ["title", "slug", "releaseDate", "runtime", "quality", "voteAverage", "hasVideo", "tagline"] {
            if let Some(v) = data.get(key) {
                if !v.is_null() && v.as_str() != Some("") {
                    println!("{key:14} {}", v.as_str().map(|s| s.to_string()).unwrap_or_else(|| v.to_string()));
                }
            }
        }
        if let Some(genres) = data.get("genres").and_then(|g| g.as_array()) {
            let names: Vec<&str> = genres
                .iter()
                .filter_map(|g| g.get("name").and_then(|n| n.as_str()))
                .collect();
            if !names.is_empty() {
                println!("genres         {}", names.join(", "));
            }
        }
        let seasons = data
            .get("seasons")
            .or_else(|| data.get("tvSeries"))
            .and_then(|s| s.as_array())
            .cloned()
            .unwrap_or_default();
        if !seasons.is_empty() {
            println!("seasons        {}", seasons.len());
            for s in seasons.iter().take(5) {
                let n = s
                    .get("seasonNumber")
                    .or_else(|| s.get("number"))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                let eps = s.get("episodes").and_then(|e| e.as_array()).map(|e| e.len()).unwrap_or(0);
                println!("  - {n} ({eps} ep)");
            }
        }
        println!("\n[200] {path} ({}b)", raw.len());
        return ExitCode::SUCCESS;
    }
    println!("no movie or series with slug {slug}");
    ExitCode::FAILURE
}

fn cmd_episodes(slug: &str, season: i64) -> ExitCode {
    let (status, raw) = get(&format!("/api/series/{slug}/season/{season}"), Some(false), None);
    if status != 200 {
        show(status, &raw);
        return ExitCode::FAILURE;
    }
    let data = as_json(&raw);
    let eps = data
        .get("season")
        .and_then(|s| s.get("episodes"))
        .or_else(|| data.get("episodes"))
        .and_then(|e| e.as_array())
        .cloned()
        .unwrap_or_default();
    for ep in &eps {
        let n = ep.get("episodeNumber").and_then(|v| v.as_i64()).unwrap_or(0);
        let air = ep.get("airDate").and_then(|v| v.as_str()).unwrap_or("");
        let has = if ep.get("hasVideo").and_then(|v| v.as_bool()).unwrap_or(false) { "hasVideo" } else { "        " };
        let name = ep
            .get("name")
            .or_else(|| ep.get("title"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        println!("S{season:02}E{n:02}  {:10} {has}  {name}", air.chars().take(10).collect::<String>());
    }
    ExitCode::SUCCESS
}

fn cmd_whoami() -> ExitCode {
    let (status, raw) = get("/api/auth/me", Some(true), Some(WEB_UA));
    show(status, &raw);
    if status == 200 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn cmd_refresh() -> ExitCode {
    if api::load_session().get("cookies").is_none() {
        println!("no session saved — run the app and log in first");
        return ExitCode::FAILURE;
    }
    if api::refresh_session() {
        println!("refreshed: user={}", api::username());
        ExitCode::SUCCESS
    } else {
        println!("refresh failed — log in again");
        ExitCode::FAILURE
    }
}

fn cmd_list(kind: &str) -> ExitCode {
    let user = api::username();
    if user.is_empty() {
        println!("login first — the lists live on your account");
        return ExitCode::FAILURE;
    }
    let (status, raw) = get(&format!("/api/users/{user}/{kind}"), Some(true), Some(WEB_UA));
    if status != 200 {
        show(status, &raw);
        return ExitCode::FAILURE;
    }
    let data = as_json(&raw);
    let rows = data.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default();
    let total = data.get("total").and_then(|t| t.as_i64()).unwrap_or(rows.len() as i64);
    println!("{kind:<10}: {total} item");
    for item in rows {
        println!(
            "  {:<42} {} ({})",
            item.get("slug").and_then(|v| v.as_str()).unwrap_or(""),
            item.get("title").and_then(|v| v.as_str()).unwrap_or(""),
            item.get("year").and_then(|v| v.as_i64()).map(|y| y.to_string()).unwrap_or_else(|| "-".into())
        );
    }
    ExitCode::SUCCESS
}

fn cmd_history() -> ExitCode {
    let items = history::load();
    if items.is_empty() {
        println!("history is empty — play something first");
        return ExitCode::SUCCESS;
    }
    for item in items {
        let pos = item.get("position").and_then(|v| v.as_f64());
        let dur = item.get("duration").and_then(|v| v.as_f64());
        let pct = match (pos, dur) {
            (Some(p), Some(d)) if d > 0.0 => format!("{:>5.1}%", p / d * 100.0),
            _ => "  0.0%".into(),
        };
        println!(
            "  {:<42} {:>6} / {:>6}  {pct}",
            item.get("slug").and_then(|v| v.as_str()).unwrap_or(""),
            history::fmt_time(pos),
            history::fmt_time(dur)
        );
    }
    ExitCode::SUCCESS
}

fn cmd_play(args: &[String]) -> ExitCode {
    let Some(slug) = args.first() else {
        usage();
        return ExitCode::FAILURE;
    };
    let flag = |name: &str| -> Option<String> {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let season = flag("--season").and_then(|v| v.parse().ok()).unwrap_or(1);
    let episode = flag("--episode").and_then(|v| v.parse().ok()).unwrap_or(1);
    let quality = flag("--quality");
    let probe = args.iter().any(|a| a == "--probe");

    let started = std::time::Instant::now();
    let mut session = match playback::Session::open(slug, season, episode, quality.as_deref()) {
        Ok(s) => s,
        Err(e) => {
            println!("failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!("content : {} [{} {}]", session.label, session.kind, session.content_id);
    println!("session : {}", session.title);
    println!(
        "variant : {} | segments={} | token {:.0}s | {:.1}s",
        session.quality,
        session.segments.len(),
        session.expires_at - api::now(),
        started.elapsed().as_secs_f64()
    );
    if probe {
        for index in [0usize, 100] {
            let (status, body, _) = session.fetch_segment(index, None);
            println!("  seg/{index}: [{status}] {}b", body.len());
        }
    }
    ExitCode::SUCCESS
}

fn cmd_serve(args: &[String]) -> ExitCode {
    let port = args
        .iter()
        .position(|a| a == "--port")
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(8088u16);
    let Some(root) = server::find_root() else {
        println!("ui.html not found — point NETRUST_HOME at the repo folder");
        return ExitCode::FAILURE;
    };
    match server::serve(root, port) {
        Ok((bound, _app)) => {
            println!("ui       : http://127.0.0.1:{bound}/");
            println!("account  : {}", if api::username().is_empty() { "(not signed in)".into() } else { format!("@{}", api::username()) });
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        }
        Err(e) => {
            println!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn usage() {
    println!(
        "netrust — Linux client for IDLIX\n\n\
         USAGE:\n  netrust <command>\n\n\
         COMMANDS:\n\
         \x20 trending                 trending titles\n\
         \x20 search <query>           search the catalog\n\
         \x20 info <slug>              movie/series detail\n\
         \x20 episodes <slug> [--season N]\n\
         \x20 whoami                   account + plan\n\
         \x20 refresh                  rotate the 15-minute token\n\
         \x20 watchlist | favourite    your lists\n\
         \x20 history                  local watch history"
    );
}

fn main() -> ExitCode {
    api::jar_load();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().map(|s| s.as_str()) else {
        usage();
        return ExitCode::FAILURE;
    };
    match cmd {
        "trending" => {
            let (status, raw) = get("/api/search/trending", None, None);
            show(status, &raw);
            ExitCode::SUCCESS
        }
        "search" => match args.get(1) {
            Some(q) => cmd_search(q),
            None => {
                usage();
                ExitCode::FAILURE
            }
        },
        "info" => match args.get(1) {
            Some(slug) => cmd_info(slug),
            None => {
                usage();
                ExitCode::FAILURE
            }
        },
        "episodes" => {
            let Some(slug) = args.get(1) else {
                usage();
                return ExitCode::FAILURE;
            };
            let season = args
                .iter()
                .position(|a| a == "--season")
                .and_then(|i| args.get(i + 1))
                .and_then(|v| v.parse().ok())
                .unwrap_or(1);
            cmd_episodes(slug, season)
        }
        "whoami" => cmd_whoami(),
        "refresh" => cmd_refresh(),
        "watchlist" => cmd_list("watchlist"),
        "favourite" | "favorites" => cmd_list("favourites"),
        "history" => cmd_history(),
        "play" => cmd_play(&args[1..]),
        "serve" => cmd_serve(&args[1..]),
        _ => {
            usage();
            ExitCode::FAILURE
        }
    }
}
