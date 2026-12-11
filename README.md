# netRust

Native Linux client for **IDLIX** — Rust window, no browser, no Windows app.
Catalog, search, watchlist, favourites, continue-watching, and 1080p playback with
the player inside the app window, all on top of the API mapped in `API.md`.

```
netrust.py          CLI + API client (catalog, account, watchlist, play, resume)
netrustd.py         local HLS proxy: playlist rewritten to 127.0.0.1, token auto-renew
netrust-web.py      local UI server (127.0.0.1:8088) + /api/* endpoints
ui.html           single-page app: grid, search, detail, episodes, watchlist, player
desktop/          Rust app (GTK3 + WebKitGTK): own window, no browser
netrust.desktop     desktop entry
install.sh        build the binary + register it in the menu (per-user, no root)
API.md            endpoint map + playback chain from the reverse engineering
docs/             screenshots
```

## Requirements

| Butuh | Kenapa |
|---|---|
| `python3` (stdlib saja) | server lokal + CLI, nol dependency |
| `cargo` + `gtk3` + `webkit2gtk-4.1` | binary window Rust |
| `gst-plugins-good`, `gst-plugins-bad`, `gst-libav` | decode H.264/AAC di dalam webview |
| `mpv` (opsional) | tombol **mpv** buat playback terpisah |
| akun IDLIX (free tier cukup) | `claim` butuh sesi login — lihat catatan di bawah |

## Pakai

```bash
./install.sh                      # build binary Rust + daftarkan ke menu aplikasi
netrust-desktop                     # window native (server Python di-spawn otomatis)
./netrust-web.py --port 9000 --open # manual, buka di browser
```

Codec webview (sekali saja, butuh sudo) — tanpa ini video di dalam window hitam,
tombol **mpv** tetap jalan:

```bash
sudo pacman -S --needed gst-plugins-good gst-plugins-bad gst-libav
```

CLI:

```bash
./netrust.py login                          # sekali, cookie 0600 di ~/.config/netrust
./netrust.py search dune
./netrust.py info dune-2021
./netrust.py episodes dune-prophecy-2024 --season 1
./netrust.py play dune-2021 --mpv           # 1080p + subtitle id
./netrust.py play dune-2021 --mpv --quality 720p --start 600
./netrust.py resume                         # lanjut dari posisi terakhir
./netrust.py watchlist                      # lihat
./netrust.py watchlist dune-2021            # tambah
./netrust.py watchlist dune-2021 --remove   # hapus
./netrust.py favourite                      # lihat favorit
./netrust.py history                        # riwayat lokal
./netrust.py ui --open                      # UI web lokal
```

## Fitur UI

- Grid trending + pencarian live (debounce 350 ms)
- Filter Semua / Film / Serial
- Detail film & series: poster, backdrop, genre, rating, daftar episode per season
- Tombol **Tonton** / **Lanjut 0:53** (resume dari posisi terakhir)
- **Player di dalam window**: hls.js + proxy `/hls/` same-origin, kontrol kualitas,
  subtitle CC, progress dikirim balik tiap 5 detik
- Tombol **mpv** kalau mau window player terpisah (hardware decode penuh)
- **Watchlist** dan **Favorit** — tersimpan di akun, toggle langsung dari sheet
- **Lanjut Tonton** — kartu dengan progress bar dari history lokal
- Pilih kualitas (auto / 1080p / 720p / 360p)
- Login dari UI (modal otomatis muncul kalau belum ada sesi)
- Deep link: `netrust-desktop` lalu buka `127.0.0.1:8088/?play=dune-2021` langsung main

## Cara kerjanya

1. Browser cuma ngobrol sama `127.0.0.1:8088`; server Python (stdlib, nol dependency)
   yang nembak `api.idlixku.com` pakai UA Chrome — Cloudflare tidak pernah kena browser.
2. Playback: `play-info` → `claim` (gerbang iklan 15 s) → `redeem` → master HLS →
   `idlixd` menyajikan `http://127.0.0.1:<port>/master.m3u8` dan menandatangani ulang
   tiap segmen (token cuma 1 jam, film bisa 2,5 jam).
3. mpv dijalankan dengan `--input-ipc-server`; server polling `time-pos`/`duration`
   tiap 8 detik dan menyimpan ke `~/.cache/netrust/history.json` → itu sumber
   "Lanjut Tonton" dan `resume`.

## Endpoint library (hasil probe, dipakai UI & CLI)

| Aksi | Request |
|---|---|
| profil + semua id | `GET /api/auth/me` → `watchlistIds`, `favouriteIds`, `visitedProgress` |
| watchlist user | `GET /api/users/{username}/watchlist?page=1` |
| favorit user | `GET /api/users/{username}/favourites` |
| tambah watchlist | `POST /api/watchlist` body `{"movieId": uuid}` atau `{"tvSeriesId": uuid}` |
| hapus watchlist | `DELETE /api/watchlist` body sama |
| toggle favorit | `POST` / `DELETE /api/watchlist/favourite` body sama |

Semua butuh cookie + UA browser; UA `IDLIX-Android` kena `403 APP_SUBSCRIBER_REQUIRED`.

## Yang sudah terbukti jalan

- `search` / `info` / `episodes` / `plans` (publik, tanpa cookie)
- chain playback: `play-info` → `claim` → `pentos` → `redeem` → master → segmen
- mpv: `h264 1920x800 23.976 fps` + `aac 2ch` + subtitle `id`, `vaapi`/`nv12`
- proxy: `seg/0` dan `seg/100` 200 OK, `renew()` memutar token, mpv main sampai `End of file`
- UI: 24 kartu trending, search live, detail + episode, watchlist/favorit toggle,
  Lanjut Tonton dengan progress bar, resume (`--start`) dari history
- CLI: `watchlist`/`favourite`/`history`/`resume`/`ui`, tracking posisi mpv ke history
- desktop entry tervalidasi `desktop-file-validate`, launcher reuse server yang sudah jalan

## Batasan yang jujur

- Gerbang preroll 15 detik itu server-side (`unlockAt`) — cuma otomatis, tidak dilewati.
- Tier `free` = maks 1080p, 1 stream. Kalau server menutup jalur UA browser, ini mati.
- "Lanjut Tonton" berbasis history **lokal** (bukan `visitedProgress` akun), karena
  endpoint watch-history tidak diekspos ke client.
- Belum ada: subtitle language picker, download offline, watch party, cast.
