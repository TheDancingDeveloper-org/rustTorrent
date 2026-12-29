# API coverage matrix

Audit WI-5572 (2026-12-13). Goal: every runtime feature of rustTorrent is
reachable through the native HTTP API (`crates/librtbit/src/http_api/handlers/mod.rs`),
with an `rtbit-client` binding. The WebUI API v2 compat layer is tracked
separately in `QBIT-API-PARITY.md`.

## CLI flags and config settings

| Setting | Native route | Status |
|---|---|---|
| Rate limits, peer limit, concurrent init limit | `/torrents/limits` | covered |
| Listen port/IP, DHT, LSD, UPnP port forward, encryption, peer transport, mixed/anonymous mode, bind device | `/session/network` | covered (some apply on restart) |
| HTTP API listen address | `/session/network` (display only) | refused by design: a write would expose the Web UI. Set `--http-api-listen-addr` at startup |
| SOCKS proxy | `/session/proxy` | covered |
| IP blocklist/allowlist | `/session/ip-filter` | covered as filter text; URL sources are startup-only |
| Peer timeouts, recheck rate, fastresume validation | `/session/advanced` | covered |
| Download/completed folders | `/session/folders` | covered |
| Watch folders | `/session/watch_folders` | covered |
| On-complete actions | `/session/on_complete` | covered |
| Queue settings | `/session/queue` | covered |
| Alt speed and schedule | `/speed/alt`, `/speed/schedule` | covered |
| Log filter | `/rust_log` | covered |
| Announce port | `/session/network` | covered (applies at once, saved) |
| Minimum free disk space | `/session/queue` | covered (applies at once, saved) |
| Indexarr enabled/URL/API key | `/indexarr/config` | covered; the key is write-only |
| RSS settings | `/rss/settings` | covered |
| RSS tracked series | `/rss/series`, `/rss/series/{id}`, `/rss/series/{id}/episodes`, `/rss/series/{id}/matches`, `/rss/series/{id}/catch-up` | covered; catch-up is bounded in time and reports what is left |
| RSS notification targets | `/rss/notifications`, `/rss/notifications/{id}`, `/rss/notifications/{id}/test` | covered; keys, tokens and the webhook path are write-only |
| Disable upload, disable trackers, tracker refresh interval, UPnP media server | `/session/network` | covered, applies at once (WI-5576) |
| Admin credentials (`auth reset-password`) | `/auth/change_credentials` | covered; needs the current password |
| Read-only user (`auth set-read-only-user`, `auth remove-read-only-user`) | `GET`/`POST`/`DELETE /auth/read_only_user` | covered (admin only) |
| Log files, runtime threads, umask, persistence location, DHT persistence, fetch allowlist, shutdown timeout, `--http-api-allow-create` | none | startup-only by design |

## rtbit-fluent

Fluent depends only on `rtbit-client`; it never calls librtbit directly.
Window state, table preferences, tray, autostart, file associations and
notifications are desktop-local by design. Fluent changes the admin password on
the running daemon through `/auth/change_credentials`. It still creates the
first account with `rtbit auth provision`, before the daemon first starts. The
remote-access switch and the port restart the daemon with a new
`--http-api-listen-addr`, because `/session/network` refuses to move the HTTP
listener.

## Web UI

Every Web UI call matches a server route. WI-5572 fixed super seeding: it
posted to `/super_seed` instead of `/super_seeding`.

## rtbit-client bindings

WI-5572 added `banned_peers`, `unban_peers`, `create_tags`, `delete_tags`,
`rename_tag`, `set_torrents_tags`, `set_log_filter` and `change_credentials`.
WI-5575 added `log_filter`, `rss_settings`, `set_rss_settings`,
`indexarr_config` and `set_indexarr_config`.
WI-5577 added `read_only_user`, `set_read_only_user`, `remove_read_only_user`,
`api_keys`, `create_api_key`, `delete_api_key` and `create_torrent`.

Routes still without a binding:
- `/dht/*`, `/stream_logs`, `/healthz`, `/fs/browse`
- `stats/v1`, `playlist`, `stream`, `peer_stats/prometheus` (consumed by browsers and scrapers)
- `/indexarr/*` except `/indexarr/config`
- `/rss/series*`, `/rss/notifications*`
