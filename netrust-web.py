#!/usr/bin/env python3
"""netrust-web.py — local web UI for IDLIX (catalog, watchlist, favourites, resume).

Serves a single-page app on 127.0.0.1 and talks to api.idlixku.com server-side,
so the browser never touches Cloudflare. Playback goes through netrustd's local HLS
proxy (token auto-renew), and mpv position is tracked over its IPC socket so
"Lanjut Tonton" resumes where you stopped.

  ./netrust-web.py                 # http://127.0.0.1:8088
  ./netrust-web.py --port 9000 --open
"""

from __future__ import annotations

import argparse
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
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import netrust      # noqa: E402
import netrustd     # noqa: E402

TMDB = "https://image.tmdb.org/t/p/"
HISTORY = os.path.expanduser("~/.cache/netrust/history.json")
IPC = "/tmp/netrust-mpv.sock"
STATE = {"session": None, "proxy": None, "player": None, "title": "",
         "quality": "", "error": "", "slug": "", "type": "", "season": 1, "episode": 1}
LOCK = threading.Lock()


# --------------------------------------------------------------------- helpers

def web(path: str, auth: bool = False) -> tuple[int, bytes]:
    """API call with the browser UA (the only UA the free tier answers)."""
    return netrust.call("GET", path, auth=auth, ua=netrust.WEB_UA)


def web_json(path: str, auth: bool = False) -> tuple[int, dict]:
    status, raw = web(path, auth)
    try:
        return status, json.loads(raw)
    except json.JSONDecodeError:
        return status, {}


def username() -> str:
    return (netrust.load_session() or {}).get("username", "")


def content_id(slug: str, kind: str | None = None) -> tuple[str, str]:
    """slug -> (uuid, kind) using the public detail routes."""
    order = [kind] if kind else ["movie", "series"]
    for k in order:
        route = f"/api/movies/{slug}" if k == "movie" else f"/api/series/{slug}"
        status, payload = web_json(route)
        if status == 200 and payload.get("id"):
            return payload["id"], k
    return "", kind or "movie"


def membership() -> dict:
    """Which content uuids sit in the watchlist / favourites right now."""
    status, payload = web_json("/api/auth/me", auth=True)
    if status != 200:
        return {"watchlist": [], "favourites": []}
    return {"watchlist": payload.get("watchlistIds") or [],
            "favourites": payload.get("favouriteIds") or []}


# --------------------------------------------------------------------- history

def hist_load() -> list:
    try:
        with open(HISTORY) as f:
            return json.load(f)
    except (OSError, json.JSONDecodeError):
        return []


def hist_save(items: list) -> None:
    os.makedirs(os.path.dirname(HISTORY), exist_ok=True)
    tmp = HISTORY + ".tmp"
    with open(tmp, "w") as f:
        json.dump(items[:200], f, ensure_ascii=False)
    os.replace(tmp, HISTORY)


def hist_upsert(entry: dict) -> None:
    items = [x for x in hist_load() if x.get("slug") != entry.get("slug")]
    items.insert(0, entry)
    hist_save(items)


def mpv_query(command: list) -> dict | None:
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
            s.settimeout(1.5)
            s.connect(IPC)
            s.sendall((json.dumps({"command": command}) + "\n").encode())
            buf = b""
            while b"\n" not in buf:
                chunk = s.recv(4096)
                if not chunk:
                    break
                buf += chunk
            return json.loads(buf.split(b"\n")[0])
    except (OSError, json.JSONDecodeError):
        return None


def track_player(player: subprocess.Popen, entry: dict) -> None:
    """Poll mpv for time-pos/duration and persist progress for Lanjut Tonton."""
    time.sleep(3)
    while player.poll() is None:
        pos = mpv_query(["get_property", "time-pos"])
        dur = mpv_query(["get_property", "duration"])
        if pos and pos.get("data") is not None:
            entry["position"] = float(pos["data"])
            if dur and dur.get("data"):
                entry["duration"] = float(dur["data"])
            entry["updated"] = int(time.time())
            hist_upsert(dict(entry))
        time.sleep(8)
    pos = mpv_query(["get_property", "time-pos"])
    if pos and pos.get("data") is not None:
        entry["position"] = float(pos["data"])
        entry["updated"] = int(time.time())
        hist_upsert(dict(entry))


# -------------------------------------------------------------------- playback

def start_playback(slug: str, kind: str, season: int, episode: int,
                   quality: str | None, start: float | None,
                   mode: str = "web") -> dict:
    with LOCK:
        stop_playback()
        try:
            session = netrustd.Session(slug, season, episode, quality)
        except SystemExit as e:          # netrustd exits on API errors
            STATE["error"] = str(e)
            return {"ok": False, "error": str(e)}
        except Exception as e:
            STATE["error"] = f"{type(e).__name__}: {e}"
            return {"ok": False, "error": STATE["error"]}

        proxy = netrustd.serve(session, 0)
        port = proxy.server_address[1]
        url = f"http://127.0.0.1:{port}/master.m3u8"
        title = session.claim.get("title", "")
        STATE.update(session=session, proxy=proxy, player=None, title=title,
                     quality=session.quality, error="", slug=slug, type=kind,
                     season=season, episode=episode)

        status, detail = web_json(f"/api/{'movies' if kind == 'movie' else 'series'}/{slug}")
        detail = detail if status == 200 else {}
        entry = {
            "slug": slug, "type": kind, "season": season, "episode": episode,
            "title": detail.get("title") or detail.get("name") or slug,
            "posterPath": detail.get("posterPath"), "backdropPath": detail.get("backdropPath"),
            "quality": session.quality, "position": start or 0.0,
            "duration": 0.0, "updated": int(time.time()),
        }

        if mode == "web":
            # the page plays the proxy playlist itself (hls.js); position comes back
            # through POST /api/progress, so no mpv and no IPC tracker here.
            hist_upsert(dict(entry))
            return {"ok": True, "mode": "web", "url": "/hls/master.m3u8",
                    "sub": "/hls/sub.vtt" if session.subtitle_path else "",
                    "title": title, "quality": session.quality,
                    "segments": len(session.segments), "start": start or 0}

        cmd = ["mpv", "--force-window=yes", "--hwdec=auto-safe",
               f"--input-ipc-server={IPC}",
               f"--force-media-title={session.label}", url]
        if session.subtitle_path:
            cmd.insert(-1, f"--sub-file={session.subtitle_path}")
        if start and start > 5:
            cmd.insert(-1, f"--start={int(start)}")
        try:
            player = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        except FileNotFoundError:
            STATE["error"] = "mpv not installed"
            return {"ok": False, "error": STATE["error"]}

        STATE["player"] = player
        threading.Thread(target=track_player, args=(player, entry), daemon=True).start()
        return {"ok": True, "mode": "mpv", "title": title, "quality": session.quality,
                "segments": len(session.segments), "url": url}


def stop_playback() -> None:
    player = STATE.get("player")
    if player and player.poll() is None:
        player.terminate()
    proxy = STATE.get("proxy")
    if proxy:
        proxy.shutdown()
        proxy.server_close()
    STATE.update(session=None, proxy=None, player=None, title="", quality="")


# ---------------------------------------------------------------------- server

class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def _send(self, code: int, body: bytes, ctype: str) -> None:
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        try:
            self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError):
            pass

    def _json(self, obj, code: int = 200) -> None:
        self._send(code, json.dumps(obj, ensure_ascii=False).encode(),
                   "application/json; charset=utf-8")

    def _proxy_hls(self, sub: str) -> None:
        """Serve the playback proxy on the same origin so hls.js needs no CORS."""
        proxy = STATE.get("proxy")
        if not proxy:
            return self._send(404, b"no active session", "text/plain")
        port = proxy.server_address[1]
        headers = {}
        if self.headers.get("Range"):
            headers["Range"] = self.headers["Range"]
        req = urllib.request.Request(f"http://127.0.0.1:{port}{sub}", headers=headers)
        try:
            with urllib.request.urlopen(req, timeout=45) as r:
                body = r.read()
                if sub.startswith("/master.m3u8"):
                    # keep every child URL on this origin, otherwise hls.js would
                    # hit the proxy port directly and trip over CORS.
                    body = body.replace(f"http://127.0.0.1:{port}/".encode(), b"/hls/")
                elif sub.endswith(".vtt"):
                    # the source cues carry ASS override tags ({\an8} …) that a
                    # WebVTT renderer prints literally — strip them.
                    body = re.sub(rb"\{\\[^}]*\}", b"", body)
                self.send_response(r.status)
                self.send_header("Content-Type",
                                 r.headers.get("Content-Type", "application/octet-stream"))
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Accept-Ranges", "bytes")
                if r.headers.get("Content-Range"):
                    self.send_header("Content-Range", r.headers["Content-Range"])
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                self.wfile.write(body)
        except urllib.error.HTTPError as e:
            self._send(e.code, e.read()[:200], "text/plain")
        except Exception as e:
            self._send(502, f"{type(e).__name__}: {e}".encode(), "text/plain")

    def do_GET(self):
        parts = urllib.parse.urlsplit(self.path)
        path, query = parts.path, urllib.parse.parse_qs(parts.query)
        try:
            if path in ("/", "/index.html"):
                with open(os.path.join(HERE, "ui.html"), "rb") as f:
                    return self._send(200, f.read(), "text/html; charset=utf-8")

            if path == "/api/trending":
                status, raw = web("/api/search/trending")
                return self._send(status, raw, "application/json")

            if path == "/api/search":
                q = (query.get("q") or [""])[0]
                status, raw = web("/api/search?" + urllib.parse.urlencode({"q": q}))
                return self._send(status, raw, "application/json")

            if path == "/api/detail":
                slug = (query.get("slug") or [""])[0]
                for route in (f"/api/movies/{slug}", f"/api/series/{slug}"):
                    status, raw = web(route)
                    if status == 200:
                        return self._send(200, raw, "application/json")
                return self._json({"error": "not found"}, 404)

            if path == "/api/season":
                slug = (query.get("slug") or [""])[0]
                n = (query.get("n") or ["1"])[0]
                status, raw = web(f"/api/series/{slug}/season/{n}")
                return self._send(status, raw, "application/json")

            if path == "/api/membership":
                slug = (query.get("slug") or [""])[0]
                uid, _ = content_id(slug)
                m = membership()
                return self._json({"id": uid, "inWatchlist": uid in m["watchlist"],
                                   "isFavourite": uid in m["favourites"]})

            if path == "/api/watchlist":
                user = username()
                if not user:
                    return self._json({"error": "login first"}, 401)
                page = (query.get("page") or ["1"])[0]
                status, payload = web_json(f"/api/users/{user}/watchlist?page={page}", auth=True)
                return self._json(payload, status)

            if path == "/api/favourites":
                user = username()
                if not user:
                    return self._json({"error": "login first"}, 401)
                status, payload = web_json(f"/api/users/{user}/favourites", auth=True)
                return self._json(payload, status)

            if path == "/api/history":
                return self._json({"data": hist_load()})

            if path == "/api/status":
                player = STATE.get("player")
                return self._json({
                    "playing": bool(player and player.poll() is None),
                    "title": STATE.get("title", ""), "quality": STATE.get("quality", ""),
                    "error": STATE.get("error", ""), "user": username(),
                })

            if path.startswith("/hls/"):
                return self._proxy_hls(path[4:])

            if path.startswith("/assets/"):
                name = os.path.basename(path)
                fp = os.path.join(HERE, "assets", name)
                if not os.path.isfile(fp):
                    return self._send(404, b"no asset", "text/plain")
                ctype = ("application/javascript" if name.endswith(".js")
                         else "text/css" if name.endswith(".css")
                         else "image/svg+xml" if name.endswith(".svg")
                         else "application/octet-stream")
                with open(fp, "rb") as f:
                    return self._send(200, f.read(), ctype)

            if path == "/img":
                target = (query.get("u") or [""])[0]
                if not target.startswith("/"):
                    return self._send(400, b"bad path", "text/plain")
                req = urllib.request.Request(TMDB + "w500" + target,
                                             headers={"User-Agent": netrust.WEB_UA})
                try:
                    with urllib.request.urlopen(req, timeout=20) as r:
                        return self._send(200, r.read(), r.headers.get("Content-Type", "image/jpeg"))
                except Exception:
                    return self._send(404, b"no image", "text/plain")

            return self._send(404, b"not found", "text/plain")
        except Exception as e:
            return self._json({"error": f"{type(e).__name__}: {e}"}, 500)

    def do_POST(self):
        path = urllib.parse.urlsplit(self.path).path
        length = int(self.headers.get("Content-Length") or 0)
        try:
            body = json.loads(self.rfile.read(length) or b"{}")
        except json.JSONDecodeError:
            body = {}

        if path == "/api/login":
            return self._json(do_login(body.get("identifier", ""), body.get("password", "")))

        if path == "/api/watchlist":
            slug, kind = body.get("slug", ""), body.get("type")
            uid, kind = content_id(slug, kind)
            if not uid:
                return self._json({"ok": False, "error": "content not found"}, 404)
            field = "movieId" if kind == "movie" else "tvSeriesId"
            method = "POST" if body.get("action", "add") == "add" else "DELETE"
            status, raw = netrust.call(method, "/api/watchlist", body={field: uid},
                                     auth=True, ua=netrust.WEB_UA)
            return self._json({"ok": status == 200, "status": status,
                               "raw": raw.decode("utf-8", "replace")[:300]})

        if path == "/api/favourite":
            slug, kind = body.get("slug", ""), body.get("type")
            uid, kind = content_id(slug, kind)
            if not uid:
                return self._json({"ok": False, "error": "content not found"}, 404)
            field = "movieId" if kind == "movie" else "tvSeriesId"
            method = "DELETE" if body.get("action") == "remove" else "POST"
            status, raw = netrust.call(method, "/api/watchlist/favourite", body={field: uid},
                                     auth=True, ua=netrust.WEB_UA)
            return self._json({"ok": status == 200, "status": status,
                               "raw": raw.decode("utf-8", "replace")[:300]})

        if path == "/api/play":
            slug = body.get("slug", "")
            kind = body.get("type") or "movie"
            start = body.get("start")
            result = start_playback(slug, kind, int(body.get("season") or 1),
                                    int(body.get("episode") or 1), body.get("quality"),
                                    float(start) if start else None,
                                    mode=body.get("mode") or "web")
            return self._json(result)

        if path == "/api/progress":
            slug = body.get("slug", "")
            if not slug:
                return self._json({"ok": False, "error": "slug required"}, 400)
            items = [x for x in hist_load() if x.get("slug") == slug]
            entry = items[0] if items else {"slug": slug, "type": body.get("type") or "movie",
                                            "title": body.get("title") or slug,
                                            "posterPath": body.get("posterPath"),
                                            "backdropPath": body.get("backdropPath"),
                                            "season": body.get("season") or 1,
                                            "episode": body.get("episode") or 1}
            entry.update(position=float(body.get("position") or 0),
                         duration=float(body.get("duration") or 0),
                         quality=body.get("quality") or entry.get("quality"),
                         updated=int(time.time()))
            hist_upsert(entry)
            return self._json({"ok": True})

        if path == "/api/stop":
            stop_playback()
            return self._json({"ok": True})

        return self._json({"error": "not found"}, 404)


def do_login(identifier: str, password: str) -> dict:
    if not identifier or not password:
        return {"ok": False, "error": "identifier dan password wajib"}
    status, raw = netrust.call("POST", "/api/auth/login",
                             body={"identifier": identifier, "password": password})
    text = raw.decode("utf-8", "replace")
    if status != 200:
        try:
            err = json.loads(text).get("error") or text[:120]
        except json.JSONDecodeError:
            err = text[:120]
        return {"ok": False, "error": err, "captcha": "CAPTCHA" in text}
    payload = json.loads(text)
    tokens = netrust.pick_tokens(payload)
    who = tokens.get("user") or {}
    tokens["session_expires_at"] = payload.get("sessionExpiresAt")
    tokens["user_id"] = who.get("id")
    tokens["username"] = who.get("username")
    netrust.save_session(tokens)
    return {"ok": True, "username": who.get("username"),
            "plan": (who.get("plan") or {}).get("name")}


def main() -> None:
    ap = argparse.ArgumentParser(description="IDLIX web UI")
    ap.add_argument("--port", type=int, default=8088)
    ap.add_argument("--open", action="store_true", help="open the UI in the default browser")
    args = ap.parse_args()

    netrust.jar_load()
    url = f"http://127.0.0.1:{args.port}/"
    try:
        httpd = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    except OSError:                       # port already taken: reuse the running one
        print(f"ui       : {url} (sudah jalan)")
        if args.open:
            subprocess.Popen(["xdg-open", url])
        return
    print(f"ui       : {url}")
    print(f"account  : {username() or '(belum login)'}")
    if args.open:
        threading.Timer(0.5, lambda: subprocess.Popen(["xdg-open", url])).start()
    try:
        httpd.serve_forever()
    except KeyboardInterrupt:
        stop_playback()
        httpd.shutdown()


if __name__ == "__main__":
    main()
