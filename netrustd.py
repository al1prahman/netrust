#!/usr/bin/env python3
"""netrustd.py — local HLS proxy in front of the IDLIX web delivery path.

The redeem URL is signed for ~1 h; a movie is 2.5 h. mpv reads the playlist once
and keeps it, so the signature has to be renewed underneath it. This serves the
playlist from 127.0.0.1 and re-signs every segment request (refresh-claim ->
redeem), so a long movie never dies mid-playback.

  ./netrustd.py play dune-2021 [--quality 1080p]
  ./netrustd.py play dune-prophecy-2024 --season 1 --episode 2
  ./netrustd.py play dune-2021 --no-mpv --port 8931     # just serve, print the URL
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import netrust  # noqa: E402


class Session:
    """One playback session: claim -> redeem -> signed playlist, renewable."""

    def __init__(self, slug: str, season: int = 1, episode: int = 1,
                 quality: str | None = None):
        self.kind, self.content_id, self.label = netrust.resolve_content(slug, season, episode)
        self.quality_wanted = quality
        self.token = ""
        self.expires_at = 0.0
        self.segments: list[tuple[str, str]] = []   # (origin, path) without query
        self.playlist: list[str] = []               # m3u8 lines, segment URLs local
        self.subtitle_path: str | None = None
        self.renewal = ""
        self.progress = ""
        self._lock = threading.Lock()
        self._open()

    # -- session setup -----------------------------------------------------
    def _open(self) -> None:
        status, raw = netrust.call("GET", f"/api/watch/play-info/{self.kind}/{self.content_id}",
                                 ua=netrust.WEB_UA)
        if status != 200:
            sys.exit(f"play-info [{status}] {raw[:200]!r}")
        info = json.loads(raw)
        deadline = time.time() + 120
        claim = None
        while time.time() < deadline:
            status, raw = netrust.call("POST", "/api/watch/session/claim",
                                     {"gateToken": info["gateToken"]}, ua=netrust.WEB_UA)
            if status != 200:
                sys.exit(f"claim [{status}] {raw[:200]!r}")
            data = json.loads(raw)
            if data.get("kind") != "pending":
                claim = data
                break
            left = data.get("remainingMs", 1500) / 1000
            print(f"  preroll gate: {left:4.1f}s", end="\r", flush=True)
            time.sleep(max(0.8, left + 0.3))
        if not claim:
            sys.exit("claim never left 'pending'")
        print(" " * 30, end="\r")
        self.claim = claim
        self.renewal = claim.get("renewalToken", "")
        self.progress = claim.get("progressToken", "")
        self.video_id = claim.get("videoId", "")
        self._redeem()

    def _redeem(self) -> None:
        claim = getattr(self, "claim", None) or {}
        path = claim.get("redeemUrl") or "/watch/session/redeem"
        if path.startswith("/watch/"):
            path = "/api" + path
        status, raw = netrust.call("POST", path, {"claim": claim["claim"], "mode": "browser"},
                                 ua=netrust.WEB_UA)
        if status != 200:
            sys.exit(f"redeem [{status}] {raw[:200]!r}")
        data = json.loads(raw)
        if data.get("code") != "ok":
            sys.exit(f"redeem refused: {raw[:200]!r}")
        url = data["url"]
        query = urllib.parse.parse_qs(urllib.parse.urlsplit(url).query)
        token = (query.get("t") or [""])[0]
        if not token:
            sys.exit("redeem url has no token")
        self.token = token
        self.expires_at = float(data.get("expiresAt") or time.time() + 3600)
        if not self.segments:
            self._load_playlist(url, [s.get("path") for s in (data.get("subtitles") or [])])
            self.subtitle_path = netrust.save_subtitles(data.get("subtitles") or [])

    def _load_playlist(self, master_url: str, subtitle_urls: list) -> None:
        parts = urllib.parse.urlsplit(master_url)
        status, master = netrust.call("GET", master_url, auth=False, ua=netrust.WEB_UA)
        if status != 200:
            sys.exit(f"master [{status}] {master[:150]!r}")
        variants, name, bw = [], "", 0
        for line in master.decode("utf-8", "replace").splitlines():
            line = line.strip()
            if line.startswith("#EXT-X-STREAM-INF"):
                m = re.search(r'NAME="([^"]+)"', line)
                name = m.group(1) if m else ""
                m = re.search(r"BANDWIDTH=(\d+)", line)
                bw = int(m.group(1)) if m else 0
            elif line and not line.startswith("#"):
                variants.append((name, bw, line))
        chosen = next((v for v in variants if self.quality_wanted and v[0] == self.quality_wanted),
                      None) or max(variants, key=lambda v: v[1])
        base = f"{parts.scheme}://{parts.netloc}{parts.path.rsplit('/', 1)[0]}/"
        query = "?t=" + urllib.parse.quote(self.token, safe="/")
        status, media = netrust.call("GET", base + chosen[2] + query, auth=False, ua=netrust.WEB_UA)
        if status != 200:
            sys.exit(f"variant [{status}] {media[:150]!r}")
        self.quality = chosen[0] or f"{chosen[1] // 1000}kbps"
        lines: list[str] = []
        for line in media.decode("utf-8", "replace").splitlines():
            line = line.strip()
            if line and not line.startswith("#"):
                absolute = line if line.startswith("http") else base + line
                split = urllib.parse.urlsplit(absolute)
                self.segments.append((f"{split.scheme}://{split.netloc}", split.path))
                lines.append(f"http://127.0.0.1:{{port}}/seg/{len(self.segments) - 1}")
            else:
                lines.append(line)
        if not self.segments:
            sys.exit("variant playlist had no segments")
        if lines and lines[-1].startswith("#EXT-X-ENDLIST") is False:
            lines.append("#EXT-X-ENDLIST")
        self.playlist = lines

    # -- renewal -----------------------------------------------------------
    def needs_renewal(self) -> bool:
        return time.time() > self.expires_at - 180

    def renew(self) -> bool:
        with self._lock:
            if not self.needs_renewal():
                return True
            body = {"renewalToken": self.renewal}
            if self.progress:
                body["progressToken"] = self.progress
            status, raw = netrust.call("POST", "/api/watch/session/refresh-claim", body,
                                     ua=netrust.WEB_UA)
            if status != 200:
                print(f"  renew failed [{status}] {raw[:120]!r}")
                return False
            data = json.loads(raw)
            if data.get("kind") != "pentos":
                print(f"  renew kind={data.get('kind')}")
                return False
            if data.get("videoId") and data["videoId"] != self.video_id:
                print("  renew changed videoId — cannot continue safely")
                return False
            self.claim = data
            self.renewal = data.get("renewalToken", self.renewal)
            self.progress = data.get("progressToken", self.progress)
            self._redeem()
            print(f"  token renewed, valid {int(self.expires_at - time.time())}s")
            return True

    def segment_url(self, index: int) -> str:
        origin, path = self.segments[index]
        return f"{origin}{path}?t={urllib.parse.quote(self.token, safe='/')}"

    def fetch_segment(self, index: int, range_header: str | None = None):
        for attempt in (0, 1):
            if self.needs_renewal():
                self.renew()
            headers = {"User-Agent": netrust.WEB_UA, "Referer": "https://z3.idlixku.com/"}
            if range_header:
                headers["Range"] = range_header
            req = urllib.request.Request(self.segment_url(index), headers=headers)
            try:
                with urllib.request.urlopen(req, timeout=45) as r:
                    return r.status, dict(r.headers), r.read()
            except urllib.error.HTTPError as e:
                if e.code in (401, 403, 410) and attempt == 0:
                    self.expires_at = 0      # force renewal, retry once
                    continue
                return e.code, dict(e.headers), e.read()
            except Exception as e:
                return None, {}, str(e).encode()
        return None, {}, b"exhausted"


class Handler(BaseHTTPRequestHandler):
    session: Session
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def _send(self, code: int, body: bytes, ctype: str, extra: dict | None = None):
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        for k, v in (extra or {}).items():
            self.send_header(k, v)
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def do_HEAD(self):
        self.do_GET()

    def do_GET(self):
        path = urllib.parse.urlsplit(self.path).path
        if path == "/master.m3u8":
            port = self.server.server_address[1]
            body = "\n".join(line.replace("{port}", str(port))
                             for line in self.session.playlist) + "\n"
            return self._send(200, body.encode(), "application/vnd.apple.mpegurl")
        if path == "/sub.vtt" and self.session.subtitle_path:
            with open(self.session.subtitle_path, "rb") as f:
                return self._send(200, f.read(), "text/vtt; charset=utf-8")
        if path.startswith("/seg/"):
            try:
                index = int(path.rsplit("/", 1)[1])
                self.session.segments[index]
            except (ValueError, IndexError):
                return self._send(404, b"no such segment", "text/plain")
            status, headers, body = self.session.fetch_segment(
                index, self.headers.get("Range"))
            if status in (200, 206) and body:
                extra = {}
                if headers.get("Content-Range"):
                    extra["Content-Range"] = headers["Content-Range"]
                extra["Accept-Ranges"] = "bytes"
                return self._send(status, body, "video/mp2t", extra)
            return self._send(502, f"upstream {status}".encode(), "text/plain")
        return self._send(404, b"not found", "text/plain")


def serve(session: Session, port: int) -> ThreadingHTTPServer:
    handler = type("BoundHandler", (Handler,), {"session": session})
    httpd = ThreadingHTTPServer(("127.0.0.1", port), handler)
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    return httpd


def main() -> None:
    ap = argparse.ArgumentParser(description="local HLS proxy for IDLIX playback")
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("play")
    p.add_argument("slug")
    p.add_argument("--season", type=int, default=1)
    p.add_argument("--episode", type=int, default=1)
    p.add_argument("--quality")
    p.add_argument("--port", type=int, default=8931)
    p.add_argument("--no-mpv", action="store_true")
    args = ap.parse_args()

    netrust.jar_load()
    session = Session(args.slug, args.season, args.episode, args.quality)
    print(f"content : {session.label} [{session.kind} {session.content_id}]")
    print(f"session : {session.claim.get('title')}")
    print(f"variant : {session.quality} | segments={len(session.segments)} "
          f"| token {int(session.expires_at - time.time())}s")
    httpd = serve(session, args.port)
    url = f"http://127.0.0.1:{args.port}/master.m3u8"
    print(f"serving : {url}")
    if session.subtitle_path:
        print(f"subtitle: http://127.0.0.1:{args.port}/sub.vtt")
    if args.no_mpv:
        try:
            while True:
                time.sleep(1)
        except KeyboardInterrupt:
            httpd.shutdown()
        return
    cmd = ["mpv", "--force-window=yes", "--hwdec=auto-safe",
           f"--force-media-title={session.label}"]
    if session.subtitle_path:
        cmd.append("--sub-file=" + session.subtitle_path)
    cmd.append(url)
    try:
        subprocess.run(cmd)
    finally:
        httpd.shutdown()


if __name__ == "__main__":
    main()
