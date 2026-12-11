# IDLIX API map — free-tier playback

Everything below was verified live against `api.idlixku.com` on 2026-12-09 with a
**free** account (`regular`, 1080p, 1 stream, ads). No subscription needed.

## Auth

Server-side session, delivered as cookies (there is no bearer token in the body).

| Cookie | Meaning |
|---|---|
| `access_token` | JWT, `aud: nobrand-web`, `iss: nobrand-api`, **TTL 15 min** |
| `refresh_token` | opaque 43 chars, rotates on refresh |
| `has_access` / `has_session` / `refresh_recovery` | frontend flags |
| `did` | device id, 1 year, HttpOnly |

```
POST /api/auth/login      {identifier, password}          -> 200 {user, sessionExpiresAt} + Set-Cookie
POST /api/auth/refresh    {}  (with cookies)              -> 200 {user, ...} + rotated cookies
GET  /api/auth/me                                         -> {user}
GET  /api/plans/me/subscription                           -> {startedAt, lastGrantAt}
```

`GET /api/auth/turnstile/challenge?lang=id` exists but is only used when the
server flags `captchaRequired`; normal logins never hit it.

## Critical: the UA decides the entitlement

| Request | Result |
|---|---|
| `/api/watch/...` with `IDLIX-Android/…` UA | `403 APP_SUBSCRIBER_REQUIRED` |
| `/api/watch/...` with a browser UA | normal playback data, `viewerTier: "free"` |

The native app is subscriber-only; the web delivery path is not. Everything below
uses a browser UA plus the session cookies.

Also: catalog endpoints (`/api/movies`, `/api/series`, `/api/search`, `/api/plans`)
answer **anonymously** and 403 with `APP_SUBSCRIBER_REQUIRED` if you send cookies
as an app client. Send cookies only to `/api/auth`, `/api/me`, `/api/watch`.

## Catalog (no auth)

```
GET /api/search?q=<text>                              -> {results[], total}
GET /api/search/trending                              -> {trending[], trendingDetails[]}
GET /api/movies/<slug>                                -> movie detail (12 KB)
GET /api/series/<slug>                                -> series detail + seasons[]
GET /api/series/<slug>/season/<n>                     -> {season:{episodes[]}}
GET /api/plans                                        -> plan list
GET /api/health                                       -> {status, releaseId}
```

Slugs come from search (`dune-2021`), UUIDs from detail (`id`, `episodes[].id`).

## Playback chain (the part that matters)

```
1. GET  /api/watch/play-info/<contentType>/<contentId>
        contentType: movie | episode      contentId: UUID
     -> {kind:"gate", gateToken, serverNow, unlockAt, viewerTier:"free",
         maxHeight:1080, preroll:{ad:{name,imageUrl,targetUrl},countdownSec:15}}

2. POST /api/watch/session/claim    {"gateToken": "<from step 1>"}
     -> {kind:"pending", remainingMs}     until unlockAt (+15 s preroll gate)
     -> {kind:"pentos", claim, renewalToken, progressToken, redeemUrl:"/watch/session/redeem",
         videoId, playbackSessionId, claimExpiresAt, viewerTier, maxHeight}
        (videoId names the actual file, e.g. Dune.2021.1080p.BluRay.H264.AAC-RARBG)

3. POST /api/watch/session/redeem   {"claim": "<claim>", "mode": "browser"}
        note: redeemUrl arrives WITHOUT the /api prefix
     -> {code:"ok", mode:"browser", videoId,
         url:"https://e2e.majorplay.net/v/<videoId>/config-<n>.json?t=<sig>&pm=browser",
         expiresAt: <unix, ~1 h>, subtitles:[{lang,label,path}]}

4. GET <that url>                       -> HLS master, application/vnd.apple.mpegurl
        #EXT-X-STREAM-INF:...,NAME="1080p"
        data-740296.json                            (relative, token NOT included)

5. GET https://e2e.majorplay.net/v/<videoId>/data-740296.json?t=<sig>
     -> media playlist whose segment lines are absolute and already signed:
        https://g5.akademivo.website/v/<videoId>/files/image-0.webp?t=<sig>
        (MPEG-TS payload, content-type application/octet-stream, disguised extension)

6. mpv plays the rewritten playlist. Verified: h264 1920x800 + AAC 2ch + VTT subs.
```

`t` is `c2_4/v/<videoId>/.<expiryUnix>-<sig>` — it expires with the redeem URL
(~3600 s). Segments inherit that expiry, so a long movie outlives its token.

`refresh-claim` exists for renewal:

```
POST /api/watch/session/refresh-claim  {"renewalToken": ..., "progressToken": ...}
POST /api/watch/session/redeem         re-redeem for a fresh signed URL
```

## CDN layout

Stream hosts are rotating "education" domains, mirroring the player's allow-list:
`e2e.majorplay.net` (edge), and `g1…g8.<domain>` for
`akademivo.website, edubambu.store, aspireheightsacademy.digital, …` (35 domains).
Path shape `/<v|cdn|files|subs-legacy>/<videoId>/…`. `.webp`/`.jpg` extensions are
disguises; subtitles are real `.vtt` under `subs-legacy/`.

## Client-relevant pitfalls

1. **Relative variants lose the token** — `mpv` resolves `data-740296.json`
   against the master path and drops `?t=`. The playlist must be rewritten with
   absolute, signed URLs (done in `build_playlist`).
2. **15-minute access token** — refresh on `401 Invalid token`, not on a timer only.
3. **1-hour stream token** — for anything longer than ~55 min, re-claim and rebuild
   the playlist, or front the stream with a local HLS proxy that re-signs on demand
   (the clean design for the GUI client).
4. **15-second preroll gate is server-side** — `claim` answers `pending` with
   `remainingMs` until `unlockAt`; polling faster does not help.
5. **`redeemUrl` has no `/api` prefix** — prepend it.
6. **UA matters on every `/api/watch/*` call** — browser UA, not the app UA.
7. Subtitle URLs are unsigned; fetch immediately after redeem.
