# netRust

A native Linux client for **IDLIX**, written in Rust. One binary, its own GTK
window, no browser tab and no Windows app. The catalog, search, watchlist,
favourites, continue-watching and 1080p playback all live inside the window.

![netRust home](docs/ui-home.png)

## Features

- **Home** — featured hero plus rails for Trending, Recommended, New movies and
  Series to binge.
- **Movies / Series** — the whole catalog (7,800+ titles) with genre, year and
  sort filters, 24 per page and windowed pagination.
- **Search** — instant search across movies and series.
- **Detail sheet** — backdrop, poster, rating, genres, seasons and episodes.
- **Player inside the window** — HLS via hls.js with subtitles, quality reported
  from the source, and progress saved every 5 seconds.
- **Continue watching** — local history with resume positions.
- **Account panel** — plan, coins, watchlist and favourite counters, email state,
  sign in and sign out.
- **mpv button** — hand the stream to mpv if you prefer a separate window.

| Browse with filters | Account panel |
|---|---|
| ![browse](docs/ui-browse.png) | ![account](docs/ui-account.png) |

## Requirements

| What | Why |
|---|---|
| `cargo` (rustup) | build the binary |
| `gtk3`, `webkit2gtk-4.1` | the window and the embedded webview |
| `gst-plugins-good`, `gst-plugins-bad`, `gst-libav` | decode H.264/AAC in the webview |
| `mpv` (optional) | only for the **mpv** button |
| an IDLIX account (the free one is enough) | playback needs a signed-in session |

Install the system packages once:

```bash
# Arch / Omarchy / Manjaro
sudo pacman -S --needed gtk3 webkit2gtk-4.1 gst-plugins-good gst-plugins-bad gst-libav mpv

# Debian / Ubuntu
sudo apt install build-essential pkg-config libgtk-3-dev libwebkit2gtk-4.1-dev \
  gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-libav mpv

# Fedora
sudo dnf install gcc pkgconf-pkg-config gtk3-devel webkit2gtk4.1-devel \
  gstreamer1-plugins-good gstreamer1-plugins-bad-free gstreamer1-libav mpv
```

No Rust yet? One line:

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

## Install

```bash
git clone https://github.com/al1prahman/netrust.git
cd netrust
./install.sh
```

`install.sh` builds the release binary, copies it to `~/.local/bin`, drops
`ui.html` and the assets into `~/.local/share/netrust`, and adds the menu entry.
Nothing needs root.

Then launch it:

```bash
netrust-desktop
```

or pick **netRust** from your application menu.

## Sign in

Open the app and click the account chip in the top-right corner. Use your normal
IDLIX email (or username) and password. The session is stored in
`~/.config/netrust/session.json` with `0600` permissions — the same file the CLI
uses, so signing in once covers both.

No account yet? The sign-in form has a **Create an account** button that opens
`idlix.com/auth/register` in your browser, next to a **Forgot password** link.
IDLIX answers "Invalid credentials" for both an unknown email and a wrong
password, so the app cannot tell you which one it was — the warning covers both.

You can browse, search and read details without an account. Playback cannot:
the site's gate asks for a Cloudflare Turnstile token, and a token solved outside
the site's own page is rejected. Signing in skips the captcha entirely and gives
you 1080p.

## CLI

The same binary ships a command line for scripting and debugging:

```bash
netrust whoami                     # account, plan, coins
netrust search dune                # search the catalog
netrust info dune-2021             # detail payload
netrust episodes dune-prophecy-2024 --season 1
netrust play dune-2021             # resolve the stream and print the playlist
netrust play dune-2021 --probe     # stop after the gate, print what it returned
netrust play dune-2021 --quality 720p
netrust watchlist | favourite | history
netrust serve --port 8088          # run the local server without the window
```

`netrust serve` is handy on a headless box: it prints a URL you can open in any
browser on the same machine. Deep link: `127.0.0.1:8088/?play=dune-2021` opens
straight into the player.

## Troubleshooting

**The window opens but the video area stays black.**
The webview is missing H.264 decoders. Install `gst-plugins-good`,
`gst-plugins-bad` and `gst-libav` (see Requirements), then restart the app.

**The window is blank on Wayland.**
Try `WEBKIT_DISABLE_COMPOSITING_MODE=1 netrust-desktop`. On Hyprland and sway
that is usually enough.

**`ui.html not found`.**
The binary looks for the UI next to itself, in the current directory, then in
`~/.local/share/netrust`. Set `NETRUST_HOME=/path/to/repo` to point it somewhere
else.

**"Playback verification required" on play.**
You are not signed in. Use the account chip.

**A specific title fails with `variant [404]`.**
The CDN served a playlist with an unusual path. Open an issue with the title
slug — the resolver handles absolute, root-relative and plain relative entries,
and a new shape is a small fix.

## How it works

```
src/api.rs          HTTP client: cookie session, browser UA, refresh on 401
src/playback.rs     gate -> claim -> redeem, signed playlist, token renewal
src/server.rs       local server: /api/*, /hls/*, /img, /assets, ui.html
src/history.rs      local watch history
src/turnstile.rs    optional client for a local Turnstile solver
src/main.rs         GTK3 + WebKitGTK window, server on a background thread
src/bin/netrust.rs  CLI
ui.html             single-page UI
```

The window starts a small HTTP server on `127.0.0.1` and points the webview at
it. That server owns the session, resolves the stream, proxies the HLS playlist
and segments, and rewrites the playlist so the player only ever talks to
localhost. If the port is already taken, the window attaches to the running
instance instead of starting a second one.

Playback chain: `play-info` → `claim` (waits the server-side preroll) → `redeem`
→ signed HLS master. The token lives an hour and a film runs longer, so each
segment is re-signed on the way through `/hls/seg/<n>`. Progress is posted to
`/api/progress` every 5 seconds and lands in `~/.cache/netrust/history.json`,
which is what **Continue watching** reads.

`API.md` documents the upstream endpoints and the full chain.

## Notes

- Unofficial, unaffiliated with IDLIX. You need your own account.
- Free tier is 1080p, one stream. If the service closes the browser-UA path this
  stops working until it is re-reversed.
- Continue watching is local history, not the account's `visitedProgress`,
  because no watch-history route is exposed to clients.
- Not built yet: subtitle language picker, offline download, watch party, cast.
- MIT licensed — see `LICENSE`.
