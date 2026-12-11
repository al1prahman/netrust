# netRust

Native Linux client for **IDLIX** — one Rust binary, its own GTK window, no
browser and no Windows app. Catalog, search, watchlist, favourites,
continue-watching, and 1080p playback with the player inside the window, built
on the API mapped in `API.md`.

```
src/api.rs        HTTP client: cookie session, browser UA, refresh-on-401
src/playback.rs   gate -> claim -> redeem, signed playlist, token renewal
src/server.rs     local server: /api/*, /hls/*, /img, /assets, ui.html
src/history.rs    local watch history (Lanjut Tonton)
src/main.rs       GTK3 + WebKitGTK window, server on a background thread
src/bin/netrust.rs  CLI: catalog, account, library, play, serve
ui.html           single-page UI (grid, detail, episodes, player)
assets/           hls.js, icon
netrust.desktop   desktop entry
install.sh        build + install to ~/.local/bin and the menu (no root)
API.md            endpoint map + playback chain from the reverse engineering
```

## Requirements

| Butuh | Kenapa |
|---|---|
| `cargo` (rustup) | build the binary |
| `gtk3`, `webkit2gtk-4.1` | the window and the webview |
| `gst-plugins-good`, `gst-plugins-bad`, `gst-libav` | decode H.264/AAC inside the webview |
| `mpv` (opsional) | the **mpv** button, for a separate player window |
| akun IDLIX (free tier cukup) | `claim` needs a logged-in session |

```bash
sudo pacman -S --needed gtk3 webkit2gtk-4.1 gst-plugins-good gst-plugins-bad gst-libav mpv
```

## Build & install

```bash
./install.sh            # cargo build --release + ~/.local/bin + menu entry
netrust-desktop         # the window
netrust serve --port 8088   # server only, if you want it in a browser
```

## CLI

```bash
netrust search dune
netrust info dune-2021
netrust episodes dune-prophecy-2024 --season 1
netrust play dune-2021 --probe          # walks the whole chain, prints segment sizes
netrust play dune-2021 --quality 720p
netrust whoami
netrust refresh                         # rotate the 15-minute token
netrust watchlist | favourite | history
netrust serve --port 8088
```

## Features

![katalog](docs/ui-hyprland.png)
![player](docs/ui-hyprland-player.png)

- Trending grid + live search (350 ms debounce), Semua / Film / Serial filters
- Movie & series detail: poster, backdrop, genres, rating, episodes per season
- **Tonton** / **Lanjut 0:53** — resume from the last position
- **Player inside the window**: hls.js against the local `/hls/` proxy,
  quality picker, CC toggle, progress posted back every 5 s
- **mpv** button for a separate window with full hardware decode
- **Watchlist** and **Favourites** live on the account, toggled from the sheet
- **Lanjut Tonton** row built from local history
- Login modal when there is no session
- Deep link: `127.0.0.1:8088/?play=dune-2021` opens straight into the player

## How it works

1. The webview only ever talks to `127.0.0.1:8088`. The Rust server calls
   `api.idlixku.com` with a Chrome UA, so Cloudflare never sees a browser.
2. Playback: `play-info` → `claim` (waits the 15 s preroll gate) → `redeem` →
   signed HLS master. The server re-serves the playlist as `/hls/seg/<n>` and
   re-signs each segment, because the token lives an hour and a film runs 2.5.
3. Progress: the web player posts `time-pos` to `/api/progress`; mpv mode polls
   its IPC socket instead. Both land in `~/.cache/netrust/history.json`, which
   is what "Lanjut Tonton" and `resume` read.

## Library endpoints (probed, used by UI and CLI)

| Aksi | Request |
|---|---|
| profil + semua id | `GET /api/auth/me` → `watchlistIds`, `favouriteIds`, `visitedProgress` |
| watchlist user | `GET /api/users/{username}/watchlist?page=1` |
| favorit user | `GET /api/users/{username}/favourites` |
| tambah watchlist | `POST /api/watchlist` body `{"movieId": uuid}` atau `{"tvSeriesId": uuid}` |
| hapus watchlist | `DELETE /api/watchlist` body sama |
| toggle favorit | `POST` / `DELETE /api/watchlist/favourite` body sama |

Semua butuh cookie + UA browser; UA `IDLIX-Android` kena `403 APP_SUBSCRIBER_REQUIRED`.

## Tanpa akun?

Katalog, pencarian, dan detail jalan tanpa login. Playback tidak.

Server memang punya tier `guest` (`play-info` → `viewerTier: "guest"`, `maxHeight: 720`,
preroll 7 detik), tapi setelah hitungan mundur selesai `claim` menjawab
`403 VERIFICATION_REQUIRED` dan minta token Cloudflare Turnstile
(`verification: {siteKey: "0x4AAAAAAB4OxS-c9fV6wteq", action: "play"}`).

Token dari solver lokal (`src/turnstile.rs`, Theyka/Turnstile-Solver di `:5000`)
**ditolak** — Cloudflare memvalidasi challenge terhadap halaman yang merender
widgetnya, dan widget yang dirender di halaman buatan solver tidak lolos.
Di situs sendiri verifikasi itu berupa checkbox "Verifikasi bahwa Anda adalah
manusia" di dalam player; setelah dicentang, tamu dapat 720p + iklan.

Jadi pilihannya: login akun gratis (1080p, tanpa captcha) atau tonton di browser
sebagai tamu (720p, centang captcha). `netRust` tidak bisa mencentang captcha
untukmu, dan tidak berpura-pura bisa — `/api/play` tanpa sesi mengembalikan
pesan itu apa adanya.

## Verified

- `search` / `info` / `episodes` / `whoami` / `watchlist` against the live API
- chain: `play-info` → `claim` → `pentos` → `redeem` → master → segments
  (`1080p`, 4663 segments, token 3598 s, `seg/0` 49444 b, `seg/100` 1134204 b)
- server: `/api/play` 17.9 s, `/hls/master.m3u8`, `/hls/seg/<n>` with Range,
  `/hls/sub.vtt` (ASS tags stripped), `/img`, `/assets`
- window: `netrust-desktop` owns port 8088 itself, catalog renders, and the
  in-window player decodes a real frame at `0:02:04 / 2:35:27`

## Batasan yang jujur

- The 15 s preroll is server-side (`unlockAt`) — waited out, not bypassed.
- Free tier = 1080p max, one stream. If the service closes the browser-UA path,
  this stops working until it is re-reversed.
- "Lanjut Tonton" is local history, not the account's `visitedProgress`, because
  no watch-history route is exposed to clients.
- Not built yet: subtitle language picker, offline download, watch party, cast.
- Unofficial client. Your account, your responsibility — nothing is hosted, and
  no credentials ship with the repo.
