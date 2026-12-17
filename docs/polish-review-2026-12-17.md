# rustTorrent polish review — 2026-12-17

Phase 2 (professionalisation / QOL / UX) of the repo polish pass, against
`main` at `32f40d5` (`v0.2.0-beta.8`). Pure visual design is out of scope
(Phase 1). This pass re-checks every finding of
[polish-review-2026-10-17.md](polish-review-2026-10-17.md) and adds new ones.
Security findings are **P0** regardless of section.

Abbreviations: `mod` = `crates/librtbit/src/http_api/mod.rs`,
`auth` = `crates/librtbit/src/http_api/auth.rs`, `main` = `crates/rtbit/src/main.rs`,
`webui` = `crates/librtbit/webui/src`.

## Summary

Almost all of the October work has landed: setup-token-gated first run,
argon2 password hashing with plaintext migration, per-IP login limiter,
`/fs/browse` root jail, `/healthz` plus Docker `HEALTHCHECK`, SBOM + cosign +
build provenance on releases, SHA-pinned actions, a single dependency bot,
`RTBIT_CORS_ALLOW_REGEXP` with a warning on bad patterns, `app/version` 5.x,
an on-complete hook, engine-reachability detection in the web UI, and a
beta/stable tag split.

The biggest remaining problem is **distribution**: every release since
2026-09-01 has been a pre-release, so the `:latest` image and the
`dl.rusttorrent.dev/latest/` binaries the README tells new users to install
are 3.5 months old and predate the security fixes above.

---

## P0 — security

| # | Finding | Evidence | Fix |
|---|---------|----------|-----|
| S1 | README quickstart installs a build without the first-run hardening. `docker run …:latest`, `docker-compose.example.yml`, `docker-compose.local.yml` and the `curl dl.rusttorrent.dev/latest/…` command all resolve to the 2026-09-01 build (GHCR `latest` last updated 2026-09-01T04:03Z; `dl.rusttorrent.dev/latest/rtbit-linux-x86_64` `last-modified: Tue, 01 Sep 2026`). That build predates the setup token, password hashing and login limiter, so a fresh install from the README has an open, first-come-claimable setup. | `README.md:39-47,85-89`, `docker-compose.example.yml:3`, `docker-compose.local.yml:3`, `.github/workflows/container.yml:42-49`, `RELEASING.md:12-21` | Short term: point the quickstart and examples at `:beta` and `dl.rusttorrent.dev/beta/` (or a pinned `v0.2.0-beta.8`) while the project is in beta. Then either cut a stable `v0.2.0`, or retag/withdraw the stale `latest` so nobody pulls it. |
| S2 | README says `latest` and `beta` "both point at the most recent `v*` release tag". That contradicts `RELEASING.md` and `container.yml` (pre-releases never move `latest`), and is the reason S1 went unnoticed. | `README.md:72-77` | Rewrite the tag paragraph to match `RELEASING.md`. |
| S3 | The compose files still publish `3030` on all interfaces (`"3030:3030"`, `RTBIT_HTTP_API_LISTEN_ADDR=0.0.0.0:3030`). With the setup token this is no longer an open claim, but the token is then the only gate, and it sits in `docker logs` for anyone with log access. | `docker-compose.yml:7,12`, `docker-compose.example.yml:7`, `docker-compose.local.yml:7`, `docker-compose.indexarr.yml:84` | Default to `127.0.0.1:3030:3030` in examples, with a comment on how to expose it after setup. |

## 1. Quick wins

| # | Area | Finding | Fix | Refs |
|---|------|---------|-----|------|
| Q1 | Onboarding | README "Configuration" says "the first browser visit walks through authentication setup" but never says a **setup token** is needed or where to find it (`docker logs rusttorrent`, or the `setup-token` file next to `credentials.json`). First-time users will get stuck on the setup page. | Add a "First run" step: where the token is printed and the file path; link `docs/FIRST-RUN-SETUP.md`. | `README.md:115-118`, `mod:283-292`, `auth:771` |
| Q2 | README accuracy | "Docker ready — multi-stage build producing a minimal scratch-based image": the runtime image is linuxserver Alpine 3.24, not scratch. | Say "Alpine-based image (linuxserver base, PUID/PGID)". | `README.md:32`, `Dockerfile:30` |
| Q3 | README accuracy | "Swagger documentation included" gives no URL. | Name the Swagger UI path and that it needs a session. | `README.md:20`, `mod:240-243` |
| Q4 | README accuracy | Prebuilt binaries section says "Linux and Windows" binaries under `latest`, which only moves on stable (see S1). | Document `latest` vs `beta` download paths. | `README.md:82-91` |
| Q5 | API compat docs | Parity doc counts drift each time a route lands; only 2 entries in the spec are still `missing`. | Generate the count table from `qbit_parity_spec.json` in the parity test, or link the test output, instead of hand counts. | `docs/QBIT-API-PARITY.md:20-27`, `crates/librtbit/src/http_api/handlers/qbit_parity_spec.json` |
| Q6 | Issues | `docs/issues/*.md` (completion hook, static API keys, SSRF) describe work that has since landed in part. | Mark each as done/partial with the PR, or move to GitHub issues. | `docs/issues/` |

## 2. High impact

| # | Area | Finding | Fix | Refs |
|---|------|---------|-----|------|
| H1 | Release | No stable release for 3.5 months; the beta train has no exit. Everyone who follows the docs is on the oldest build. | Define stable criteria (soak length, zero open P0) in `RELEASING.md` and cut `v0.2.0`; add a nightly check that fails if `latest` is older than the newest beta by more than N days. | `RELEASING.md`, `.github/workflows/promote-release.yml` |
| H2 | Config validation | No `--check-config`/`config check` subcommand. Config file uses `deny_unknown_fields` (good), but the only way to validate is to start the daemon. Operators can't pre-flight an upgrade. | `rtbit config check [--config FILE]`: parse file + env + flags, validate paths/ports/regexps, print the effective config with secrets masked, exit non-zero on error. | `main`, `crates/rtbit/src/config_file.rs` |
| H3 | Startup | The setup token is only discoverable from stderr. Container users who start detached and open the browser see a token field with no hint. | Setup page: say "printed in the server log and saved to `<path>`" (path from `/auth/status`). | `webui/components/auth/SetupPage.tsx`, `auth` (status response) |
| H4 | API compat | Transmission RPC is not offered. Several tools (some *arr setups, mobile remotes like Transmission Remote, Flood) speak only Transmission. qBittorrent compat is now near-complete, so this is the next largest interop gap vs. competitors. | Decide scope (operator): a minimal `/transmission/rpc` (`session-get`, `torrent-get`, `torrent-add`, `torrent-start/stop/remove`) behind a feature flag. | new `crates/librtbit/src/http_api/handlers/transmission/` |
| H5 | Notifications | No browser notifications for completed/errored torrents, and on-complete is configured only in the config file. | Optional Web Notifications toggle in settings; expose on-complete command/webhook in settings with a "test" button. | `webui` settings, `main:1363` |

## 3. Medium

| # | Area | Finding | Fix | Refs |
|---|------|---------|-----|------|
| M1 | Logging | `--log-file` level is a separate flag (`log_file_rust_log`) from console logging; easy to misconfigure. The WebUI log tab is fixed now (`866a838`). | Document both in `--help` examples and README; show the active filter in the Logs view. | `main:188-204` |
| M2 | Health | `/healthz` is liveness only. No readiness signal (session loaded, listen port bound, storage writable). | Add `/readyz` or a `?ready=1` mode; use it in compose `healthcheck`. | `crates/librtbit/src/http_api/handlers/healthz.rs`, `Dockerfile:65` |
| M3 | Distribution | No Homebrew/AUR/winget/Flatpak/Helm chart; competitors (qBittorrent, Transmission, Deluge) are in all distro repos. | Pick 1–2 channels (operator): AUR + Helm chart are cheapest for the self-host audience. | `packaging/` |
| M4 | Distribution | No macOS binary or desktop build. | Decide scope (operator). | `.github/workflows/release.yml` |
| M5 | Compose | Four compose files with overlapping purpose (`docker-compose.yml`, `.example`, `.local`, `.indexarr`). | Keep one example + the Indexarr overlay; document which to use. | repo root |
| M6 | Competitor parity | Missing vs qBittorrent: per-category share limits (issue 0007), RSS smart episode filter, IP filter / blocklist, sequential-download toggle in UI *(verify)*, scheduler for alternative speed limits. | Track as backlog items; share limits first (most *arr users rely on them). | `docs/issues/0007-per-category-share-limits.md` |

## 4. Low

| # | Finding | Fix | Refs |
|---|---------|-----|------|
| L1 | `CORS_ALLOW_REGEXP` (bare) is still accepted silently. | Log a deprecation warning when the bare name is used. | `mod:165-176` |
| L2 | `RELEASING.md` and `docs/ReleaseProcess.md` overlap. | Merge into one. | `docs/ReleaseProcess.md` |
| L3 | Top-level `SWARMFORGE-README.md` in `crates/` and `docs/SWARMFORGE-0.1.0-RELEASE.md` are easy to confuse with the app docs. | Move crate-publishing docs under `docs/swarmforge/`. | `crates/SWARMFORGE-README.md` |

## 5. Already good (verified on this pass)

- First run gated by a one-time setup token (written `0600`, removed after setup); the desktop client hides it from its stderr tail (`crates/rtbit-fluent/src/daemon/launch.rs:152`).
- Passwords hashed, legacy plaintext migrated on login (`auth:639-653`); API keys stored as SHA-256 (`auth:378`).
- Login limiter with per-IP backoff and a verify-slot cap (`auth:478-599`).
- `/fs/browse` restricted to configured roots (`handlers/configure.rs:1071`).
- `/healthz` public, Docker `HEALTHCHECK` present, banner/instance id header.
- Release: SBOM (CycloneDX), cosign keyless signature, build provenance; image provenance `mode=max` + SBOM; all actions SHA-pinned; Renovate disabled in favour of Dependabot; `cargo-auditable` binaries; `SECURITY.md` present.
- qBittorrent WebUI API: `app/version` 5.x, parity spec with replay tests for *arr and autobrr traffic; only 2 in-scope endpoints still `missing`.
- Web UI detects engine loss (`webui/helper/engineReachability.ts`), handles magnet paste, has ~100 `aria-*` attributes (up from ~2).
- On-complete hook (`main:1363`).
- Compose: `TZ` defaults to `Etc/UTC`; Indexarr postgres password is required from env.

## Suggested order of work

1. **WP1** (S1, S2, Q2–Q4) now: docs-only, stops new installs landing on the old build.
2. **WP2** (H1): cut a stable release or withdraw the stale `latest`.
3. **WP3** (S3, M5) and **WP4** (Q1, H3): first-run hardening and clarity.
4. **WP5** (H2) and **WP6** (M2): operator tooling.
5. **WP7** (Q5, Q6, L2, L3): docs hygiene.
6. **WP8** (H5, M1), then the operator-scoped **WP9** (H4) and **WP10** (M3, M4, M6).

## Work packages (each owns distinct files)

| WP | Title | Findings | Owns | Depends on |
|----|-------|----------|------|------------|
| WP1 | README install accuracy | S1 (docs part), S2, Q2, Q3, Q4 | `README.md` | — |
| WP2 | Stable release + `latest` freshness check | S1 (release part), H1 | `RELEASING.md`, `.github/workflows/promote-release.yml`, new `.github/workflows/latest-freshness.yml` | — |
| WP3 | Compose defaults | S3, M5 | `docker-compose.yml`, `docker-compose.example.yml`, `docker-compose.local.yml`, `docker-compose.indexarr.yml` | WP1 (image tag choice) |
| WP4 | Setup token discoverability | Q1 (UI part), H3 | `webui/components/auth/SetupPage.tsx`, `crates/librtbit/src/http_api/auth.rs` (status payload), `docs/FIRST-RUN-SETUP.md` | — |
| WP5 | `rtbit config check` | H2, L1 | `crates/rtbit/src/main.rs`, `crates/rtbit/src/config_file.rs`, `crates/librtbit/src/http_api/mod.rs` (CORS warning only) | — |
| WP6 | Readiness endpoint | M2 | `crates/librtbit/src/http_api/handlers/healthz.rs`, `Dockerfile` | — |
| WP7 | Docs hygiene | Q5, Q6, L2, L3 | `docs/QBIT-API-PARITY.md`, `docs/issues/`, `docs/ReleaseProcess.md`, `crates/SWARMFORGE-README.md`, `docs/SWARMFORGE-0.1.0-RELEASE.md`, `crates/librtbit/src/http_api/handlers/qbit_parity.rs` | — |
| WP8 | Notifications + on-complete in settings, logging docs | H5, M1 | `webui/components/settings/` (new Notifications section), `crates/librtbit/src/http_api/handlers/configure.rs` (on-complete get/set) | — |
| WP9 | Transmission RPC (flagged) | H4 | new `crates/librtbit/src/http_api/handlers/transmission/`, `crates/librtbit/Cargo.toml` (feature) | operator scope decision |
| WP10 | Distribution channels + parity backlog | M3, M4, M6 | `packaging/` (AUR, Helm), `.github/workflows/release.yml` (macOS) | operator scope decision |

WP5 and WP8 both touch Rust HTTP code but different files; WP4 owns
`auth.rs`, so WP5's CORS change stays in `mod.rs`.
