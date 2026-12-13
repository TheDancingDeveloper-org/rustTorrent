# API coverage matrix

Audit WI-5572 (2026-12-13). Goal: every runtime feature of rustTorrent is
reachable through the native HTTP API (`crates/librtbit/src/http_api/handlers/mod.rs`),
with an `rtbit-client` binding. The WebUI API v2 compat layer is tracked
separately in `QBIT-API-PARITY.md`.

## CLI flags and config settings

| Setting | Native route | Status |
|---|---|---|
| Rate limits, peer limit, concurrent init limit | `/torrents/limits` | covered |
| Listen port/IP, DHT, LSD, UPnP port forward, encryption, peer transport, mixed/anonymous mode, bind device, HTTP listen address | `/session/network` | covered (some apply on restart) |
| SOCKS proxy | `/session/proxy` | covered |
| IP blocklist/allowlist | `/session/ip-filter` | covered as filter text; URL sources are startup-only |
| Peer timeouts, recheck rate, fastresume validation | `/session/advanced` | covered |
| Download/completed folders | `/session/folders` | covered |
| Watch folders | `/session/watch_folders` | covered |
| On-complete actions | `/session/on_complete` | covered |
| Queue settings | `/session/queue` | covered |
| Alt speed and schedule | `/speed/alt`, `/speed/schedule` | covered |
| Log filter | `POST /rust_log` | write only; GET is WI-5575 |
| Announce port | `/session/network` | covered (applies at once, saved) |
| Minimum free disk space | `/session/queue` | covered (applies at once, saved) |
| Indexarr enabled/URL/API key | status only | gap: WI-5575 |
| RSS settings | GET only | gap: WI-5575 |
| Disable upload, disable trackers, tracker refresh interval, UPnP media server | `/session/network` | covered, applies at once (WI-5576) |
| Read-only user (`auth set-read-only-user`) | none | gap: WI-5577 |
| Log files, runtime threads, umask, persistence location, DHT persistence, fetch allowlist, shutdown timeout, `--http-api-allow-create` | none | startup-only by design |

## rtbit-fluent

Fluent depends only on `rtbit-client`; it never calls librtbit directly.
Window state, table preferences, tray, autostart, file associations and
notifications are desktop-local by design. Fluent still sets the admin
password through the CLI and toggles remote access by restarting the daemon.
Moving both onto `/auth/change_credentials` and `/session/network` is WI-5577.

## Web UI

Every Web UI call matches a server route. WI-5572 fixed super seeding: it
posted to `/super_seed` instead of `/super_seeding`.

## rtbit-client bindings

WI-5572 added `banned_peers`, `unban_peers`, `create_tags`, `delete_tags`,
`rename_tag`, `set_torrents_tags`, `set_log_filter` and `change_credentials`.

Routes still without a binding:
- `/dht/*`, `/stream_logs`, `/healthz`, `/fs/browse`
- `stats/v1`, `playlist`, `stream`, `peer_stats/prometheus` (consumed by browsers and scrapers)
- `/indexarr/*`, `/rss/settings`
- `/torrents/create`, `/auth/api_keys` (WI-5577)
