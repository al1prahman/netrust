#!/usr/bin/env python3
"""netrust.py — probe client for the IDLIX API (api.idlixku.com).

Stdlib only. No dependencies. Token cache in ~/.config/netrust/session.json.

  ./netrust.py trending
  ./netrust.py search dune
  ./netrust.py info dune-2021
  ./netrust.py plans
  ./netrust.py login                  # prompts for email/username + password
  ./netrust.py login --turnstile TOK  # when the server answers CAPTCHA_REQUIRED
  ./netrust.py whoami
  ./netrust.py refresh
  ./netrust.py play dune-2021         # discovers the playback route, prints raw
  ./netrust.py play dune-2021 --mpv   # ...and hands masterUrl to mpv
  ./netrust.py raw GET /api/movies/dune-2021
  ./netrust.py raw POST /api/auth/refresh --json '{"refreshToken":"..."}'
"""

from __future__ import annotations

import argparse
import getpass
import json
import os
import re
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

API = "https://api.idlixku.com"
UA = os.environ.get("NETRUST_UA", "IDLIX-Android/0.1.58")
SESSION = os.path.expanduser("~/.config/netrust/session.json")


# --------------------------------------------------------------------------- http

COOKIE_JAR: dict[str, str] = {}

# Catalog routes answer anonymously but 403 (APP_SUBSCRIBER_REQUIRED) when the
# request carries the session cookie of a non-subscriber. So: send cookies only
# where auth is actually needed, never on pure catalog reads.
PUBLIC_PREFIXES = ("/api/movies", "/api/series", "/api/search", "/api/plans",
                   "/api/health", "/api/genres", "/api/people", "/api/collections",
                   "/api/homepage", "/api/shorts", "/api/season")


def _is_public(path: str) -> bool:
    if path.startswith(("/api/plans/me", "/api/search/track")):
        return False
    return path.startswith(PUBLIC_PREFIXES)


def _absorb_cookies(values) -> None:
    """Merge Set-Cookie headers into the jar. Session auth is cookie-based."""
    for raw in values or []:
        pair = raw.split(";", 1)[0].strip()
        if "=" not in pair:
            continue
        name, value = (p.strip() for p in pair.split("=", 1))
        if not value or value.lower() in ("deleted", "null"):
            COOKIE_JAR.pop(name, None)
        else:
            COOKIE_JAR[name] = value


_REFRESHING = False


def _send(url: str, headers: dict, data: bytes | None, method: str,
          timeout: int) -> tuple[int | None, bytes]:
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            _absorb_cookies(r.headers.get_all("Set-Cookie"))
            return r.status, r.read()
    except urllib.error.HTTPError as e:
        _absorb_cookies(e.headers.get_all("Set-Cookie"))
        return e.code, e.read()
    except Exception as e:  # transport / TLS / timeout
        return None, f"{type(e).__name__}: {e}".encode()


def refresh_session() -> bool:
    """The access_token cookie lives 15 min. Rotate it via the refresh cookie."""
    global _REFRESHING
    if _REFRESHING or not COOKIE_JAR:
        return False
    _REFRESHING = True
    try:
        status, raw = _send(API + "/api/auth/refresh",
                            {"User-Agent": UA, "Accept": "application/json",
                             "Content-Type": "application/json",
                             "Cookie": "; ".join(f"{k}={v}" for k, v in COOKIE_JAR.items())},
                            b"{}", "POST", 20)
        if status != 200:
            return False
        payload = json.loads(raw)
        tokens = pick_tokens(payload)
        tokens["user"] = payload.get("user") or load_session().get("user") or {}
        tokens["session_expires_at"] = payload.get("sessionExpiresAt")
        tokens["user_id"] = tokens["user"].get("id")
        tokens["username"] = tokens["user"].get("username")
        tokens["refresh_token"] = tokens["refresh_token"] or COOKIE_JAR.get("refresh_token")
        save_session(tokens)
        return True
    except (json.JSONDecodeError, OSError):
        return False
    finally:
        _REFRESHING = False


def call(method: str, path: str, body: dict | None = None, token: str | None = None,
         timeout: int = 20, auth: bool | None = None,
         ua: str | None = None) -> tuple[int | None, bytes]:
    """One request. Returns (status, raw bytes). status None means transport failure.
    Auth'd calls retry once after an expired access_token is refreshed."""
    url = path if path.startswith("http") else API + path
    headers = {
        "User-Agent": ua or UA,
        "Accept": "application/json",
        "Accept-Language": "id-ID,id;q=0.9,en;q=0.8",
        "Origin": "https://z3.idlixku.com",
        "Referer": "https://z3.idlixku.com/",
    }
    data = None
    if body is not None:
        data = json.dumps(body).encode()
        headers["Content-Type"] = "application/json"
    if token:
        headers["Authorization"] = f"Bearer {token}"
    if auth is None:
        auth = not _is_public(path)
    with_cookies = bool(auth and COOKIE_JAR)
    if with_cookies:
        headers["Cookie"] = "; ".join(f"{k}={v}" for k, v in COOKIE_JAR.items())

    status, raw = _send(url, headers, data, method, timeout)
    if status == 401 and with_cookies and b"Invalid token" in raw and refresh_session():
        headers["Cookie"] = "; ".join(f"{k}={v}" for k, v in COOKIE_JAR.items())
        status, raw = _send(url, headers, data, method, timeout)
    return status, raw


def show(status: int | None, raw: bytes, limit: int = 600) -> None:
    print(f"[{status}] {len(raw)}b")
    text = raw.decode("utf-8", "replace")
    try:
        print(json.dumps(json.loads(text), indent=2, ensure_ascii=False)[:limit])
    except json.JSONDecodeError:
        print(text[:limit])


# --------------------------------------------------------------------------- session

def load_session() -> dict:
    try:
        with open(SESSION) as f:
            return json.load(f)
    except (OSError, json.JSONDecodeError):
        return {}


def jar_load() -> None:
    """Restore cookies saved by a previous login."""
    cookies = load_session().get("cookies")
    if isinstance(cookies, dict):
        COOKIE_JAR.update({k: v for k, v in cookies.items() if isinstance(v, str)})


def save_session(data: dict) -> None:
    os.makedirs(os.path.dirname(SESSION), exist_ok=True)
    if COOKIE_JAR:
        data["cookies"] = dict(COOKIE_JAR)
    old = os.umask(0o077)
    try:
        with open(SESSION, "w") as f:
            json.dump(data, f, indent=2)
    finally:
        os.umask(old)
    print(f"saved -> {SESSION}")


def pick_tokens(payload: dict) -> dict:
    """Token field names are not documented; accept the variants the payload may use."""
    def dig(d, *names):
        for n in names:
            if isinstance(d.get(n), str):
                return d[n]
        inner = d.get("data") if isinstance(d.get("data"), dict) else d.get("tokens")
        if isinstance(inner, dict):
            for n in names:
                if isinstance(inner.get(n), str):
                    return inner[n]
        return None

    access = dig(payload, "access_token", "accessToken", "token", "access")
    refresh = dig(payload, "refresh_token", "refreshToken", "refresh")
    user = payload.get("user") or (payload.get("data") or {}).get("user")
    return {"access_token": access, "refresh_token": refresh,
            "user": user, "saved_at": int(time.time())}


def access_token() -> str | None:
    return load_session().get("access_token")


# --------------------------------------------------------------------------- commands

def cmd_trending(_args) -> None:
    show(*call("GET", "/api/search/trending"))


def cmd_search(args) -> None:
    status, raw = call("GET", "/api/search?" + urllib.parse.urlencode({"q": args.query}))
    if status != 200:
        return show(status, raw)
    data = json.loads(raw)
    for item in data.get("results", [])[: args.limit]:
        print(f"{item.get('contentType','?'):7} {item.get('slug',''):45} "
              f"{item.get('releaseDate','')[:4]}  {item.get('quality','') or '':10} "
              f"{item.get('title','')}")
    total = data.get("total") or len(data.get("results", []))
    print(f"-- {min(args.limit, len(data.get('results', [])))} of {total}")


def cmd_info(args) -> None:
    # movies and series are separate routes; try both before giving up
    for path in (f"/api/movies/{args.slug}", f"/api/series/{args.slug}"):
        status, raw = call("GET", path)
        if status == 200:
            data = json.loads(raw)
            keys = ("title", "slug", "releaseDate", "runtime", "quality", "voteAverage",
                    "hasVideo", "tagline", "genres")
            for k in keys:
                v = data.get(k)
                if isinstance(v, list) and v and isinstance(v[0], dict):
                    v = ", ".join(str(g.get("name")) for g in v)
                if v not in (None, "", []):
                    print(f"{k:14} {v}")
            seasons = data.get("seasons") or data.get("tvSeries") or []
            if seasons:
                print(f"seasons        {len(seasons)}")
                for s in seasons[:5]:
                    print(f"  - {s.get('seasonNumber', s.get('number'))} "
                          f"({len(s.get('episodes') or [])} ep)")
            print(f"\n[200] {path} ({len(raw)}b)")
            return
        print(f"[{status}] {path} {raw[:80]!r}")
    sys.exit(1)


def cmd_episodes(args) -> None:
    status, raw = call("GET", f"/api/series/{args.slug}/season/{args.season}")
    if status != 200:
        return show(status, raw)
    data = json.loads(raw)
    season = data.get("season") or {}
    episodes = season.get("episodes") or data.get("episodes") or []
    for ep in episodes:
        print(f"S{season.get('seasonNumber', args.season):02}"
              f"E{ep.get('episodeNumber', 0):02}  "
              f"{str(ep.get('airDate') or '')[:10]:10} "
              f"{'hasVideo' if ep.get('hasVideo') else '        '}  "
              f"{ep.get('name') or ep.get('title') or ''}")
    if not episodes:
        print(json.dumps(data, indent=2, ensure_ascii=False)[:2000])


def cmd_plans(_args) -> None:
    status, raw = call("GET", "/api/plans")
    if status != 200:
        return show(status, raw)
    for p in json.loads(raw).get("data", []):
        print(f"{p.get('slug',''):12} {p.get('name',''):14} {p.get('type',''):6} "
              f"{p.get('currency','')} {p.get('price',''):>8}  "
              f"{p.get('quality',''):6} streams={p.get('maxStreams')} "
              f"ads={'yes' if p.get('adsEnabled') else 'no'}")


def cmd_login(args) -> None:
    identifier = args.identifier or input("email/username: ").strip()
    password = args.password or getpass.getpass("password: ")
    body: dict = {"identifier": identifier, "password": password}
    if args.turnstile:
        body["turnstileToken"] = args.turnstile
    status, raw = call("POST", "/api/auth/login", body)
    text = raw.decode("utf-8", "replace")
    if status == 200:
        payload = json.loads(text)
        tokens = pick_tokens(payload)
        who = tokens.get("user") or {}
        # Auth is a session cookie, not a bearer token: the 200 body carries the
        # user object, the credential arrives in Set-Cookie (absorbed by call()).
        if not tokens["access_token"] and not COOKIE_JAR:
            print("200 but neither token nor Set-Cookie — raw payload:")
            return show(status, raw, 3000)
        tokens["session_expires_at"] = payload.get("sessionExpiresAt")
        tokens["user_id"] = who.get("id")
        tokens["username"] = who.get("username")
        save_session(tokens)
        cookies = ", ".join(COOKIE_JAR) or "none"
        print(f"logged in as {who.get('username') or who.get('email') or identifier}")
        print(f"cookies   : {cookies}")
        print(f"expires   : {payload.get('sessionExpiresAt')}")
        plan = (who.get("plan") or {})
        print(f"plan      : {plan.get('name')} / {plan.get('quality')} / maxStreams={plan.get('maxStreams')}")
        return
    if "CAPTCHA" in text:
        print("Server wants a Turnstile token. Get one from:")
        print("  https://api.idlixku.com/api/auth/turnstile/challenge?lang=id")
        print("then: ./netrust.py login --turnstile <TOKEN>")
        return show(status, raw)
    show(status, raw)


def cmd_refresh(_args) -> None:
    """Rotate the 15-minute access_token cookie via the refresh cookie."""
    if not COOKIE_JAR:
        sys.exit("no session cookie saved — run login first")
    before = COOKIE_JAR.get("access_token", "")
    if not refresh_session():
        sys.exit("refresh failed — run login")
    print(f"refreshed : user={load_session().get('username')} "
          f"rotated={COOKIE_JAR.get('access_token', '') != before}")


def cmd_whoami(_args) -> None:
    show(*call("GET", "/api/auth/me", token=access_token()))


def cmd_sessions(_args) -> None:
    show(*call("GET", "/api/auth/sessions", token=access_token()))


WEB_UA = ("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) "
          "Chrome/140.0.0.0 Safari/537.36")
CACHE = os.path.expanduser("~/.cache/netrust")


def cmd_play(args) -> None:
    """Web-player playback chain — works on the free tier.

    play-info -> claim (waits out the preroll gate) -> redeem -> HLS master ->
    local playlist with absolute signed segment URLs -> mpv.
    """
    if not COOKIE_JAR:
        sys.exit("login first — playback needs a session")
    kind, content_id, label = resolve_content(args.slug, args.season, args.episode)
    print(f"content : {label}  [{kind} {content_id}]")

    status, raw = call("GET", f"/api/watch/play-info/{kind}/{content_id}", ua=WEB_UA)
    if status != 200:
        sys.exit(f"play-info [{status}] {raw[:200]!r}")
    info = json.loads(raw)
    ad = (info.get("preroll") or {}).get("ad") or {}
    gate_wait = (info.get("unlockAt", 0) - info.get("serverNow", 0)) / 1000
    print(f"gate    : tier={info.get('viewerTier')} maxHeight={info.get('maxHeight')} "
          f"preroll={ad.get('name', '-')} ({gate_wait:.0f}s)")

    claim, deadline = None, time.time() + 120
    while time.time() < deadline:
        status, raw = call("POST", "/api/watch/session/claim",
                           {"gateToken": info["gateToken"]}, ua=WEB_UA)
        if status != 200:
            sys.exit(f"claim [{status}] {raw[:200]!r}")
        data = json.loads(raw)
        if data.get("kind") != "pending":
            claim = data
            break
        time.sleep(max(0.8, data.get("remainingMs", 1500) / 1000 + 0.3))
    if not claim:
        sys.exit("claim never left 'pending'")
    print(f"session : {claim.get('title')} | videoId={claim.get('videoId')}")

    redeem_path = claim.get("redeemUrl") or "/watch/session/redeem"
    if redeem_path.startswith("/watch/"):
        redeem_path = "/api" + redeem_path      # server sends it without the /api base
    status, raw = call("POST", redeem_path,
                       {"claim": claim["claim"], "mode": "browser"}, ua=WEB_UA)
    if status != 200:
        sys.exit(f"redeem [{status}] {raw[:200]!r}")
    redeem = json.loads(raw)
    if redeem.get("code") != "ok":
        sys.exit(f"redeem refused: {raw[:300]!r}")
    ttl = int(redeem.get("expiresAt") or 0) - int(time.time())
    print(f"redeem  : ok, url valid {ttl}s")

    playlist, quality, segments = build_playlist(redeem["url"], args.quality)
    sub_path = save_subtitles(redeem.get("subtitles") or [], args.sub_lang)
    print(f"variant : {quality} | segments={segments}")
    print(f"playlist: {playlist}")
    if sub_path:
        print(f"subtitle: {sub_path}")

    cmd = mpv_command(playlist, label, sub_path, getattr(args, "start", None))
    print("\n" + " ".join(cmd))
    if args.mpv:
        sock = "/tmp/netrust-mpv-cli.sock"
        cmd.insert(-1, f"--input-ipc-server={sock}")
        content_kind, detail = detail_of(args.slug)
        entry = {
            "slug": args.slug, "type": content_kind or kind, "season": args.season,
            "episode": args.episode,
            "title": detail.get("title") or detail.get("name") or label,
            "posterPath": detail.get("posterPath"), "backdropPath": detail.get("backdropPath"),
            "quality": quality, "position": float(getattr(args, "start", 0) or 0),
            "duration": 0.0, "updated": int(time.time()),
        }
        proc = subprocess.Popen(cmd)
        threading.Thread(target=track_mpv, args=(proc, entry, sock), daemon=True).start()
        proc.wait()


def resolve_content(slug: str, season: int = 1, episode: int = 1) -> tuple[str, str, str]:
    """slug -> (contentType, uuid, human label). Movies and episodes are the two
    content types the watch API accepts."""
    status, raw = call("GET", f"/api/movies/{slug}", auth=False)
    if status == 200:
        data = json.loads(raw)
        return "movie", data["id"], data.get("title") or slug
    status, raw = call("GET", f"/api/series/{slug}", auth=False)
    if status != 200:
        sys.exit(f"no movie or series with slug {slug!r}")
    show = json.loads(raw)
    status, raw = call("GET", f"/api/series/{slug}/season/{season}", auth=False)
    if status != 200:
        sys.exit(f"season {season} [{status}] {raw[:150]!r}")
    episodes = (json.loads(raw).get("season") or {}).get("episodes") or []
    for ep in episodes:
        if int(ep.get("episodeNumber") or 0) == int(episode):
            label = f"{show.get('title')} S{season:02d}E{episode:02d} {ep.get('name') or ''}".strip()
            return "episode", ep["id"], label
    sys.exit(f"season {season} has no episode {episode}")


def build_playlist(master_url: str, want: str | None = None) -> tuple[str, str, int]:
    """Master playlist -> chosen variant -> local .m3u8 whose segment URLs carry
    the redeem token. mpv resolves relative URIs by dropping the query string,
    so the rewrite is mandatory."""
    os.makedirs(CACHE, exist_ok=True)
    parts = urllib.parse.urlsplit(master_url)
    token = (urllib.parse.parse_qs(parts.query).get("t") or [""])[0]
    if not token:
        sys.exit("redeem url carries no t= token")
    status, master = call("GET", master_url, auth=False, ua=WEB_UA)
    if status != 200:
        sys.exit(f"master [{status}] {master[:150]!r}")

    variants, name, bandwidth = [], "", 0
    for line in master.decode("utf-8", "replace").splitlines():
        line = line.strip()
        if line.startswith("#EXT-X-STREAM-INF"):
            m = re.search(r'NAME="([^"]+)"', line)
            name = m.group(1) if m else ""
            m = re.search(r"BANDWIDTH=(\d+)", line)
            bandwidth = int(m.group(1)) if m else 0
        elif line and not line.startswith("#"):
            variants.append((name, bandwidth, line))
    if not variants:
        sys.exit("master playlist has no variants")

    chosen = next((v for v in variants if want and v[0] == want), None)
    if not chosen:
        chosen = max(variants, key=lambda v: v[1])
    base = f"{parts.scheme}://{parts.netloc}{parts.path.rsplit('/', 1)[0]}/"
    query = "?t=" + urllib.parse.quote(token, safe="/")
    status, media = call("GET", base + chosen[2] + query, auth=False, ua=WEB_UA)
    if status != 200:
        sys.exit(f"variant [{status}] {media[:150]!r}")

    out, segments = [], 0
    for line in media.decode("utf-8", "replace").splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            segments += 1
            out.append(line if line.startswith("http") else base + line + query)
        else:
            out.append(line)
    if not segments:
        sys.exit("variant playlist had no segments")

    video_id = parts.path.strip("/").split("/")[1] if "/v/" in parts.path else "stream"
    path = os.path.join(CACHE, f"{video_id}-{chosen[0] or 'best'}.m3u8")
    with open(path, "w") as f:
        f.write("\n".join(out) + "\n")
    return path, chosen[0] or f"{chosen[1] // 1000}kbps", segments


def save_subtitles(subs: list, language: str | None = None) -> str | None:
    """Download the first (or requested-language) subtitle track next to the playlist."""
    if not subs:
        return None
    pick = next((s for s in subs if language and s.get("lang") == language), subs[0])
    url = pick.get("path")
    if not url:
        return None
    status, body = call("GET", url, auth=False, ua=WEB_UA)
    if status != 200:
        print(f"subtitle [{status}] skipped")
        return None
    os.makedirs(CACHE, exist_ok=True)
    path = os.path.join(CACHE, f"sub-{pick.get('lang', 'xx')}.vtt")
    with open(path, "wb") as f:
        f.write(body)
    return path


def mpv_command(playlist: str, title: str, sub_path: str | None = None,
                start: float | None = None) -> list[str]:
    headers = f"User-Agent: {WEB_UA},Referer: https://z3.idlixku.com/"
    cmd = ["mpv", "--force-window=yes", "--hwdec=auto-safe",
           f"--http-header-fields={headers}", f"--force-media-title={title}"]
    if sub_path:
        cmd.append(f"--sub-file={sub_path}")
    if start and start > 5:
        cmd.append(f"--start={int(start)}")
    cmd.append(playlist)
    return cmd


def cmd_raw(args) -> None:
    body = json.loads(args.json) if args.json else None
    show(*call(args.method.upper(), args.path, body, token=access_token()), limit=4000)


# ------------------------------------------------------------------- library

HISTORY = os.path.expanduser("~/.cache/netrust/history.json")


def history_load() -> list:
    try:
        with open(HISTORY) as f:
            return json.load(f)
    except (OSError, json.JSONDecodeError):
        return []


def fmt_time(sec: float | None) -> str:
    if not sec:
        return "0:00"
    return f"{int(sec) // 60}:{int(sec) % 60:02d}"


def history_upsert(entry: dict) -> None:
    items = [x for x in history_load() if x.get("slug") != entry.get("slug")]
    items.insert(0, entry)
    os.makedirs(os.path.dirname(HISTORY), exist_ok=True)
    tmp = HISTORY + ".tmp"
    with open(tmp, "w") as f:
        json.dump(items[:200], f, ensure_ascii=False)
    os.replace(tmp, HISTORY)


def mpv_prop(sock: str, name: str):
    """Read one mpv property over its IPC socket; None when mpv is gone."""
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
            s.settimeout(1.5)
            s.connect(sock)
            s.sendall((json.dumps({"command": ["get_property", name]}) + "\n").encode())
            buf = b""
            while b"\n" not in buf:
                chunk = s.recv(4096)
                if not chunk:
                    break
                buf += chunk
            return json.loads(buf.split(b"\n")[0]).get("data")
    except (OSError, json.JSONDecodeError):
        return None


def track_mpv(proc: subprocess.Popen, entry: dict, sock: str) -> None:
    """Keep history.json in sync with mpv so `resume` knows where you stopped."""
    time.sleep(3)
    while proc.poll() is None:
        pos = mpv_prop(sock, "time-pos")
        dur = mpv_prop(sock, "duration")
        if pos is not None:
            entry["position"] = float(pos)
            if dur:
                entry["duration"] = float(dur)
            entry["updated"] = int(time.time())
            history_upsert(dict(entry))
        time.sleep(6)
    pos = mpv_prop(sock, "time-pos")
    if pos is not None:
        entry["position"] = float(pos)
        entry["updated"] = int(time.time())
        history_upsert(dict(entry))


def detail_of(slug: str) -> tuple[str, dict]:
    """slug -> (kind, payload) using the public detail routes (no cookie)."""
    for kind, route in (("movie", f"/api/movies/{slug}"), ("series", f"/api/series/{slug}")):
        status, raw = call("GET", route, auth=False)
        if status == 200:
            return kind, json.loads(raw)
    return "", {}


def user_list(kind: str) -> dict:
    """kind in {watchlist, favourites} -> the account's list payload."""
    user = (load_session() or {}).get("username")
    if not user:
        sys.exit("login first — the lists live on your account")
    status, raw = call("GET", f"/api/users/{user}/{kind}", auth=True, ua=WEB_UA)
    if status != 200:
        sys.exit(f"{kind} [{status}] {raw[:200]!r}")
    return json.loads(raw)


def toggle_list(kind: str, slug: str, remove: bool) -> None:
    content_kind, detail = detail_of(slug)
    if not content_kind:
        sys.exit(f"content not found: {slug}")
    field = "movieId" if content_kind == "movie" else "tvSeriesId"
    route = "/api/watchlist" if kind == "watchlist" else "/api/watchlist/favourite"
    status, raw = call("DELETE" if remove else "POST", route,
                       {field: detail["id"]}, auth=True, ua=WEB_UA)
    if status != 200:
        sys.exit(f"{kind} [{status}] {raw[:200]!r}")
    verb = "removed from" if remove else "added to"
    print(f"{verb} {kind}: {detail.get('title') or slug}")


def print_list(kind: str) -> None:
    data = user_list(kind)
    rows = data.get("data") or []
    print(f"{kind:<10}: {data.get('total', len(rows))} item")
    for item in rows:
        print(f"  {item.get('slug', ''):<42} {item.get('title')} ({item.get('year') or '-'})")


def cmd_watchlist(args) -> None:
    if args.slug:
        return toggle_list("watchlist", args.slug, args.remove)
    print_list("watchlist")


def cmd_favourite(args) -> None:
    if args.slug:
        return toggle_list("favourites", args.slug, args.remove)
    print_list("favourites")


def cmd_history(args) -> None:
    items = history_load()
    if not items:
        return print("history kosong — putar sesuatu dulu (netrust play ... --mpv)")
    for it in items[: args.limit]:
        pct = (it.get("position", 0) / it["duration"] * 100) if it.get("duration") else 0
        print(f"  {it.get('slug', ''):<40} {fmt_time(it.get('position')):>6} / "
              f"{fmt_time(it.get('duration')):<6} {pct:5.1f}%")


def cmd_resume(args) -> None:
    items = history_load()
    if not items:
        sys.exit("history kosong — putar sesuatu dulu")
    entry = next((x for x in items if x.get("slug") == args.slug), None) if args.slug else items[0]
    if not entry:
        sys.exit(f"{args.slug} tidak ada di history")
    print(f"resume  : {entry.get('slug')} @ {fmt_time(entry.get('position'))}")
    cmd_play(argparse.Namespace(
        slug=entry["slug"], season=entry.get("season", 1), episode=entry.get("episode", 1),
        quality=args.quality, sub_lang=args.sub_lang, mpv=True, start=entry.get("position")))


def cmd_ui(args) -> None:
    script = os.path.join(os.path.dirname(os.path.abspath(__file__)), "netrust-web.py")
    argv = [sys.executable, script, "--port", str(args.port)]
    if args.open:
        argv.append("--open")
    os.execv(sys.executable, argv)


# --------------------------------------------------------------------------- cli

def main() -> None:
    p = argparse.ArgumentParser(
        prog="netrust",
        description="netRust — client IDLIX untuk Linux: katalog, watchlist, playback.",
        epilog="""contoh:
  netrust search dune                 cari judul
  netrust info dune-2021              detail film
  netrust episodes dune-prophecy-2024 --season 1
  netrust play dune-2021 --mpv        putar di mpv (1080p, subtitle id)
  netrust play dune-2021 --mpv --quality 720p --start 600
  netrust resume                      lanjut dari posisi terakhir
  netrust watchlist                   lihat watchlist
  netrust watchlist dune-2021         tambah ke watchlist
  netrust watchlist dune-2021 --remove
  netrust favourite                   lihat favorit
  netrust history                     riwayat tontonan lokal
  netrust ui --open                   buka UI web lokal
""",
        formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True, metavar="<command>")

    # --- katalog
    sub.add_parser("trending", help="kata kunci trending").set_defaults(fn=cmd_trending)
    s = sub.add_parser("search", help="cari film/serial")
    s.add_argument("query")
    s.add_argument("--limit", type=int, default=15)
    s.set_defaults(fn=cmd_search)
    s = sub.add_parser("info", help="detail film/serial")
    s.add_argument("slug")
    s.set_defaults(fn=cmd_info)
    s = sub.add_parser("episodes", help="daftar episode satu season")
    s.add_argument("slug")
    s.add_argument("--season", type=int, default=1)
    s.set_defaults(fn=cmd_episodes)
    sub.add_parser("plans", help="paket langganan").set_defaults(fn=cmd_plans)

    # --- akun
    s = sub.add_parser("login", help="login (cookie disimpan 0600)")
    s.add_argument("--identifier")
    s.add_argument("--password")
    s.add_argument("--turnstile")
    s.set_defaults(fn=cmd_login)
    sub.add_parser("whoami", help="profil + plan akun").set_defaults(fn=cmd_whoami)
    sub.add_parser("refresh", help="putar access_token 15 menit").set_defaults(fn=cmd_refresh)
    sub.add_parser("sessions", help="daftar sesi login").set_defaults(fn=cmd_sessions)

    # --- library
    s = sub.add_parser("watchlist", help="lihat / tambah / hapus watchlist")
    s.add_argument("slug", nargs="?")
    s.add_argument("--remove", action="store_true")
    s.set_defaults(fn=cmd_watchlist)
    s = sub.add_parser("favourite", help="lihat / tambah / hapus favorit")
    s.add_argument("slug", nargs="?")
    s.add_argument("--remove", action="store_true")
    s.set_defaults(fn=cmd_favourite)
    s = sub.add_parser("history", help="riwayat tontonan lokal")
    s.add_argument("--limit", type=int, default=20)
    s.set_defaults(fn=cmd_history)

    # --- playback
    s = sub.add_parser("play", help="buka sesi dan putar di mpv")
    s.add_argument("slug")
    s.add_argument("--season", type=int, default=1)
    s.add_argument("--episode", type=int, default=1)
    s.add_argument("--quality", help="nama varian dari master playlist, mis. 1080p")
    s.add_argument("--sub-lang", help="kode bahasa subtitle, mis. id atau en")
    s.add_argument("--start", type=float, help="mulai dari detik ke-N")
    s.add_argument("--mpv", action="store_true", help="jalankan mpv kalau chain sukses")
    s.set_defaults(fn=cmd_play)
    s = sub.add_parser("resume", help="lanjut dari posisi terakhir di history")
    s.add_argument("slug", nargs="?")
    s.add_argument("--quality")
    s.add_argument("--sub-lang")
    s.set_defaults(fn=cmd_resume)

    # --- lain-lain
    s = sub.add_parser("ui", help="jalankan UI web lokal")
    s.add_argument("--port", type=int, default=8088)
    s.add_argument("--open", action="store_true")
    s.set_defaults(fn=cmd_ui)
    s = sub.add_parser("raw", help="panggil endpoint mentah")
    s.add_argument("method")
    s.add_argument("path")
    s.add_argument("--json")
    s.set_defaults(fn=cmd_raw)

    args = p.parse_args()
    jar_load()
    try:
        args.fn(args)
    except KeyboardInterrupt:
        sys.exit(130)


if __name__ == "__main__":
    main()
