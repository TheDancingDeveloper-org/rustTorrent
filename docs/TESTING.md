# Testing

The checks below cover the engine, daemon API, browser UI and native desktop client.

## Rust unit and integration tests

Run the workspace suite with:

```sh
cargo test --workspace --no-default-features --features default-tls
```

The `librtbit` suite includes a deterministic in-process BEP 15 UDP tracker. It
tests connect, announce, and scrape packets through the production tracker
client. A full swarm test then creates a torrent, announces a seed and leech to
that tracker, verifies peer discovery without preconfigured peers, transfers the
payload over the production peer protocol, and compares the downloaded bytes.
No public tracker or internet peer is required.

Authentication tests cover token issuance and rotation, refresh revocation,
credential validation, on-disk reload, malformed credential files, and private
credential-file permissions. `http_api/auth_middleware_tests.rs` runs a real
in-process server to check how the router applies them: the pre-setup lock,
read-only API keys and Basic users refused on writes, and unknown bearer
tokens refused. qBittorrent compatibility tests cover its special
category filter values in addition to numeric boundary behavior.

### Targeted checks for the crates you touch

The merge queue runs the full workspace, so check only the crates you changed
before pushing. `-p` takes the Cargo package name, which is not always the
directory name: `crates/librtbit` is `swarmforge`.

| Package | Feature flags |
|---|---|
| `swarmforge` | `--no-default-features --features default-tls,http-api,http-api-client` |
| `rtbit` | `--no-default-features --features default-tls` |
| any other crate | none; `default-tls` exists only on the two packages above |

```sh
cargo fmt --all -- --check

# crates/librtbit
cargo clippy -p swarmforge --no-default-features --features default-tls,http-api,http-api-client -- -D warnings
cargo nextest run -p swarmforge --all-targets --locked --no-default-features --features default-tls,http-api,http-api-client

# crates/rtbit
cargo clippy -p rtbit --no-default-features --features default-tls -- -D warnings
cargo nextest run -p rtbit --all-targets --locked --no-default-features --features default-tls

# any other crate
cargo clippy -p <crate> -- -D warnings
cargo nextest run -p <crate> --all-targets --locked
```

`swarmforge` also builds and passes with `default-tls` alone, but that silently
leaves out about half of its tests. Workspace runs do not have this gap because
`rtbit` turns the HTTP features on. Measured on 2026-12-30 with Rust 1.101.0:

| `swarmforge` features | Result |
|---|---|
| `default-tls` | 343 passed, 5 skipped |
| `default-tls,http-api,http-api-client` | 711 passed, 5 skipped |

The 368 extra tests are all of `http_api`, `http_api_types`, `rss`, `autobrr`
and `timestamp`, plus two in `safe_fetch`. `http-api` enables the `rss`
feature, which gates `autobrr` and `timestamp` too. `http-api-client` compiles
the `http_api_client` module, which has no unit tests of its own.

On Linux, `default-tls` links the system OpenSSL, so it needs `pkg-config` and
the OpenSSL headers (`libssl-dev` on Debian and Ubuntu). The
`rust:1.101.0-bookworm` image already has both.

When you change `crates/rtbit-client/`, `crates/rtbit-ui-core/` or
`crates/librtbit/src/http_api_types.rs`, also test the desktop client, without
`default-tls`. On Linux it needs the packages described under
[Native desktop client](#native-desktop-client).

```sh
cargo nextest run -p rtbit-fluent --all-targets --locked
```

`cargo nextest` does not run doctests. It also skips `#[ignore]` tests, such as
the [API end-to-end tests](#api-end-to-end-tests), unless you pass
`--run-ignored only`.

## Native desktop client

Run the toolkit-independent state tests, HTTP client tests and gpui tests together.
The Linux supervisor integration tests build and launch the real daemon, which
also requires Node.js 24 and npm for its embedded UI.

```sh
cargo nextest run --locked -p rtbit-client -p rtbit-ui-core -p rtbit-fluent --all-targets
```

The main-screen tests use a gpui test window and a loopback HTTP server.
They check keyboard navigation, confirmation and cancellation, the IDs sent
for a filtered selection, and the selection and error after a refusal.

For rendered windows on Linux, install the packages listed in
[the screenshot workflow](../.github/workflows/fluent-screenshots.yml) and run
the fixture under Xvfb with software Vulkan.

```sh
cargo build --locked -p rtbit-fluent --example visual_fixture
bash scripts/screenshots-xvfb.sh --theme all
```

Use `--only remove-dialog` to capture just the bulk removal confirmation.
The script checks state and frame geometry in each theme. The queue runs
the dark theme by default.

## Web UI unit and build checks

```sh
cd crates/librtbit/webui
npm ci
npm test
npm run lint
npm run build
```

Run `npm ci` first on a fresh checkout; the other commands fail without
`node_modules`.

`npm run build` runs `tsc --noEmit`, and `tsconfig.json` sets `allowJs`,
`checkJs` and `strict`, so it type-checks the unit tests in
`src/helper/*.test.mjs` as well. Start a new `.test.mjs` file with
`// @ts-nocheck`, as the existing helper tests do, unless it is fully typed
with JSDoc. For UI-visible changes also run the
[browser GUI tests](#browser-gui-tests).

## Release and packaging script checks

```sh
bash scripts/check-repo-hygiene.sh
bash scripts/test-publish.sh
bash scripts/test-runner-policy.sh
bash packaging/scripts/test-render.sh
```

`test-render.sh` feeds the AUR, Homebrew and winget renderers a fake
checksum file. It checks that every placeholder is filled with the right
checksum and that each renderer fails when its artifact is missing. CI's
`scripts` job runs all three on every run.

## Browser GUI tests

Install Chromium once, then run the Playwright suite:

```sh
cd crates/librtbit/webui
npx playwright install chromium
npm run test:e2e
```

The suite starts the deterministic mock UI automatically and checks loading and
virtualization of 1,000 torrents, searching and status filters, selection and
pause actions, configuration, and the responsive mobile card layout. Use
`npm run test:e2e:headed` for an interactive browser.

The move and removal specs load the real application with Playwright routing
daemon requests to a local fixture. Run `npm run test:e2e -- remove-torrent`
to check cancellation, file deletion, partial failure and card-view removal.
The fixture records requests without touching any downloads.

`e2e/audit-regressions.spec.ts` keeps the 2026-10-17 UI audit findings closed:
accessible names, landmarks and headings, sort and resize semantics, menu
placement, dialog names, touch targets and page overflow. Each test names the
finding IDs it covers. The status of every finding is in
`docs/ui-audit-verification-2026-10-20.md`.

To re-take the audit screenshot set (same names, viewports and schemes as
`design/audits/2026-10-17/`), run the capture spec. It is skipped unless
`AUDIT_CAPTURE_DIR` is set:

```sh
AUDIT_CAPTURE_DIR=$PWD/../../../design/audits/$(date +%F) \
  npx playwright test audit-capture
```

GitHub Actions scopes PR checks by path and runs the full suite in the merge queue.
The `gui-e2e` job starts headless Chromium. Failed runs upload
the Playwright trace and a screenshot as job artifacts for diagnosis.

## API end-to-end tests

`crates/rtbit/tests/api_e2e/` boots real `rtbit` server processes driven
entirely via the HTTP API. Offline transfer tests use an in-process stub HTTP tracker
to connect a seeder and a downloader on `127.0.0.1`.

| Test | What it covers |
|---|---|
| `download_extract_forget_delete` | Multi-file download, completed-folder move, auto-extract, category creation and torrent removal from the list |
| `removal_only_deletes_requested_files` | Re-add a local multi-file torrent without a peer, check file hashes after forget and verify deletion preserves an unrelated sibling |
| `sigkill_mid_download_resumes` | Throttled download, `SIGKILL`, restart with `--fastresume`, resume to 100%, SHA256 verification |
| `rss_feed_rule_auto_download` | Local RSS feed server, add feed + filter rule via API, automatic download on rule match, episode history |

The tests are `#[ignore]`. The full Rust job (including the merge queue)
runs them separately. Run them locally with the same flags:

```sh
cargo nextest run -p rtbit --test api_e2e --run-ignored only --no-default-features --features default-tls
```

The harness (`harness.rs`) provides `Daemon` (lifecycle), `StubTracker`
(minimal HTTP tracker), `StaticHttpServer` (RSS/torrent serving),
`create_torrent_file` (bencode with SHA1 piece hashing), and
`create_test_payload` (deterministic data with known SHA256).

### Live-network ISO tests

`test_live_iso.rs` runs the same API against the public swarm, using the
official Debian amd64 netinst `.torrent` (found from Debian's `bt-cd`
listing). They are `#[ignore]` and also skip unless `RTBIT_E2E_LIVE_ISOS=1`,
so the merge-queue run above stays offline and deterministic.

| Test | What it covers |
|---|---|
| `live_iso_torrent_file_lifecycle` | Add by `.torrent` file; `on_added` / `on_removed` (and, with full download, on-complete) hooks; tracker `Working` and live peers over TCP + uTP with DHT/LSD on; pieces downloaded and marked have; pause holds progress; recheck re-verifies pieces on disk; download rate limit enforced on resume; delete with files |
| `live_iso_magnet_via_dht` | Bare `magnet:` with no trackers: peers from the DHT, metadata over BEP 9, then pieces downloaded; delete |

```sh
RTBIT_E2E_LIVE_ISOS=1 cargo nextest run -p rtbit --test api_e2e --run-ignored only \
  -E 'test(live_iso)' --no-capture --no-default-features --features default-tls
```

Set `RTBIT_E2E_LIVE_FULL=1` to download the whole ISO (~800 MB) and check its
SHA-256 against Debian's `SHA256SUMS`. `RTBIT_E2E_LIVE_TORRENT_URL`,
`RTBIT_E2E_LIVE_SHA256SUMS_URL` and `RTBIT_E2E_LIVE_TIMEOUT_SECS` (default
300) override the defaults. CI runs them on demand in
`.github/workflows/live-iso-e2e.yml`; it is never a required check.

## WebUI API v2 compatibility: client replay and differential testing

Beyond the shape checks in `qbit_parity.rs`, two layers test the compat API the
way real clients use it. Both read the same fixtures in
`crates/librtbit/src/http_api/handlers/qbit_replay/`: recorded request
sequences from Sonarr's download-client proxy and the Python
`qbittorrent-api` library, each step with the client-visible outcome it
expects. `qbit_replay.rs` documents the fixture format.

**Client replay (per PR).** `qbit_replay.rs` replays every fixture in-process
against the compat router and asserts each step's expectations:

```sh
cargo test -p swarmforge --lib --features http-api qbit_replay
```

A divergence from upstream that is not fixed yet is recorded on the step as
`known_gap` (`{status, note}`). The replay asserts the current behaviour, so the
test fails when the gap is fixed until the entry is removed.

**Differential harness (on demand).** `scripts/qbit-diff/run.sh` starts a real
qBittorrent container (auth bypassed, DHT/LSD/PeX/queueing off) next to a
rustTorrent image, replays the fixtures against both in lockstep, and writes a
Markdown report. Status codes must match. Every JSON field the reference returns
must exist with the same type unless the parity spec lists it in that
endpoint's `missing_fields`. Fields named in a step's `diff.values` must be
equal. This is the only test that shows parity against upstream rather than
asserting it.

```sh
RTBIT_IMAGE=ghcr.io/thedancingdeveloper-org/rusttorrent:staging \
  scripts/qbit-diff/run.sh qbit-diff-report.md --report-only
```

**Sonarr end to end (on demand).** `tests/sonarr-e2e/run.sh` brings up Sonarr
and rustTorrent. Through Sonarr's API it configures rustTorrent as a
qBittorrent download client, runs Sonarr's own connection test, saves the
client, and checks Sonarr's health reports no download-client problem.

**MSE/PE interop (merge queue).** `tests/mse-interop/run.sh` runs rtbit in each
of `--encryption disabled|prefer|required` against qBittorrent (libtorrent) in
the same three modes, transfers a small torrent per cell, and asserts the
outcome, rtbit's `/stats` mse counters and a pcap showing `BitTorrent protocol`
never crosses the wire where MSE is used. It needs docker and runs in
`.github/workflows/mse-interop.yml` on `merge_group` and `workflow_dispatch`
only. See `tests/mse-interop/README.md`.

Both container checks run in `.github/workflows/compat-nightly.yml` (on
dispatch, against `:staging` by default). The diff job reports without
failing until the known gaps are closed. Dispatch it with `strict_diff` to gate
on a clean diff. Each driver runs in a container on the compose network, so it
also works where the docker daemon does not share the caller's network.
