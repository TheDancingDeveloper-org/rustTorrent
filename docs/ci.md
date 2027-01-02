# CI: pull requests, the merge queue, and `main`

A pull request gets fast feedback on what it changed. The merge queue proves
that the exact tree `main` will become still passes everything. Without a
queue, every PR ran the whole suite and each merge forced sibling PRs to rebase
and run it all again.

## What runs where

| Event | `ci.yml` | `policy` / `runner-policy` |
|---|---|---|
| `pull_request` | only the areas the diff touches (below) | full |
| `merge_group` (the queue) | **everything** | full |
| `push` to `main` | not run; the queue already tested that tree | full |

Only `pull_request` narrows. A `merge_group` entry and a manual run take the
full workspace (`rust_full=true`), and the five required contexts are the same
on both `pull_request` and `merge_group`.

Container-backed compat checks (the real-qBittorrent differential harness and
the Sonarr end-to-end smoke) run on demand in `compat-nightly.yml`, not per PR.
See [TESTING.md](TESTING.md#webui-api-v2-compatibility-client-replay-and-differential-testing).

### Path scoping on a pull request

`ci.yml`'s `classify changes` job diffs the PR against its merge base and maps
the paths with `ci/classify-changes.sh`. `scripts/test-ci-classify.sh` tests
that mapping; add a case there when you change a rule.

| Changed paths | Runs |
|---|---|
| `.github/`, `ci/`, `.cargo/`, `Dockerfile*`, `.dockerignore`, `rust-toolchain.toml` | everything, as in the queue |
| `crates/librtbit/` (outside the web UI) | `rust`, scoped to `swarmforge` |
| `crates/librtbit/src/http_api_types.rs` | `rust`, scoped to `swarmforge` and `rtbit-fluent` (API type consumer) |
| `crates/librtbit/build.rs` | `rust`, scoped to `swarmforge`, plus the embedded web UI build check |
| `crates/rtbit/` | `rust`, scoped to `rtbit` |
| `crates/rtbit-client/` | `rust`, scoped to `rtbit-client` and `rtbit-fluent` (reverse dependency) |
| `crates/rtbit-ui-core/` | `rust`, scoped to `rtbit-ui-core` and `rtbit-fluent` (reverse dependency) |
| `crates/librtbit/webui/` | `webui`, `gui-e2e` |
| `Cargo.toml`, `Cargo.lock`, `fuzz/`, `tests/`, `benchv2/`, any other `crates/*` path | `rust`, full workspace |
| `website/` | `website` |
| anything else (docs, design) | nothing; the skipped jobs report success |

A PR that matches several rows runs all of them, with each package selected
once.

The scope is deliberately conservative. Any crate not in the table, a new
member, a root-level file or a change that alters how the workspace resolves
(the lockfile, the root manifest, the toolchain, cargo config, workflows and
task scripts) takes the full workspace. The scope is also widened when the
classifier sees a Rust change it cannot attribute to a package, so it never
silently runs nothing.

A narrowed `rust` job runs clippy and nextest once for each of two package
lists, and skips a list that is empty:

- **Daemon packages** (`rust_packages`: `swarmforge`, `rtbit`) take
  `--no-default-features --features default-tls`. Only these two crates have
  `default-tls`. When `swarmforge` is selected, `swarmforge/http-api` and
  `swarmforge/http-api-client` are added: without them the crate compiles
  without `http_api_types.rs`, the HTTP API and RSS, and their tests are
  silently missing. `rtbit` always enables both, so the full workspace run
  needs no extra features.
- **Client packages** (`rust_client_packages`: `rtbit-client`, `rtbit-ui-core`,
  `rtbit-fluent`) run without the daemon feature flags.

The gpui system libraries are installed only when `rtbit-fluent` is in scope
or the run is full.

### Embedded web UI build check

`crates/librtbit/build.rs` builds the web UI when the `webui` feature is on. It
skips `npm ci` when the stamp in `node_modules` matches the host triple, the
Node and npm versions, and the contents of `package.json` and
`package-lock.json`. If either version cannot be read, it always installs.

Full runs and PRs that touch `build.rs` run `cargo check -p swarmforge` with
the `webui` feature twice in the `rust` job. The check fails if the second pass
does not rebuild the UI, or if it runs `npm ci` again.

### Cache and test runner

The `rust` job restores a shared `Swatinem/rust-cache` cache keyed on the
toolchain and the manifests, and runs `cargo nextest` instead of `cargo test`.
Only the queue and manual runs save the cache: a pull request is untrusted
input, and letting it write the shared key would let one PR evict or poison
what every other run restores. Both actions are pinned by commit SHA.

`cargo nextest` does not run doctests. Every doc fence in this workspace is
`text`, `ignore` or `no_run` with no assertions, so there is nothing for it to
skip today; if a doctest gains assertions, add a `cargo test --doc` step rather
than assume nextest covered it.

The `scripts` job is not path-scoped: it runs `scripts/check-repo-hygiene.sh`,
`scripts/test-ci-classify.sh`, `scripts/test-publish.sh`,
`scripts/test-runner-policy.sh`, `packaging/scripts/test-render.sh`,
`packaging/scripts/tests/verify-release-guard.sh` and
`scripts/test_import_qbit.py` on every run, because they take seconds and guard
files outside every scoped path.

`ci.yml` no longer uses `paths-ignore`. A required check that never starts
leaves a PR or queue entry waiting forever; a skipped job reports success.

### Concurrency

`ci`, `policy` and `runner-policy` cancel in progress per ref (`github.ref`),
so a force-push cancels the superseded run. `policy` also keys its group on
the event and ignores pushes to `gh-readonly-queue/**`, so a queue branch push
cannot cancel the required `merge_group` run. Each queue entry has its own
`gh-readonly-queue/main/pr-N-<sha>` ref, so entries never cancel each other.

### Runners

GitHub-hosted Ubuntu 24.04 runners handle CI, migration and runner policy,
website checks, CodeQL, Fluent screenshots, MSE and uTP interop, nightly
compatibility and live ISO tests. The local runner check limits hosted Linux
jobs to these workflow files. The shared policy checks job names as well.

Container publishing, retention, release rehearsals, releases and promotion
still use self-hosted runners.

## Fork pull requests

A fork pull request fails `policy` and skips `ci.yml` until a maintainer
approves one commit of it. The repository still has access to self-hosted
runners and a fork can change which runners a workflow requests.

1. Review the head commit and note its SHA. Read any change to `.github/`,
   `ci/`, `Dockerfile*`, build scripts and tests. A fork can edit the workflows
   themselves, so GitHub's run approval is the real gate.
2. Add the `safe-to-test` label. Add no other label at the same time.
3. Check that the new runs are for the SHA you reviewed, then approve them.
4. Wait for those runs to finish, then land through the merge queue. Never
   merge directly: skipped checks from earlier runs also count as success.

The label counts only on the event that adds it. After a new push, review again,
then remove and re-add the label. Removing the label does not withdraw an
approval; close or dequeue the pull request instead. Adding any other label to a
fork pull request afterwards fails `policy` again; re-add `safe-to-test`.

The review bot's status labels (`Ready to merge`, `Maintainer review`,
`Requires fixes`) do not do this. `pr-status.yml` adds them with the built-in
`GITHUB_TOKEN`, and GitHub starts no workflow for what that token does. Adding
one by hand does restart the checks. `Ready to merge` means that the automated
reviews passed; it does not look at CI and is not `safe-to-test`.

## MSE interop runs in the merge queue and on dispatch only

`mse-interop.yml` runs `tests/mse-interop/run.sh` (rtbit against qBittorrent in
all nine protocol-encryption mode pairs, plus a pcap check) on `merge_group`
and `workflow_dispatch`, on `[self-hosted, linux, docker]`. It has no
`pull_request` trigger and is not a required check, so it never gates a PR.

`utp-interop.yml` runs `tests/utp-interop/run.sh` the same way: rtbit with
`--peer-transport utp` against qBittorrent and Transmission, downloading both
ways with MSE `prefer` and `required`, with a pcap check that no TCP
connection was made. Merge queue and dispatch only, not a required check.

## CodeQL runs on tagged releases and manual dispatch only

`codeql.yml` (advanced setup, `rust` and `javascript-typescript`) has no
`pull_request`, `merge_group` or branch `push` trigger. It runs for tagged
releases only, from two callers:

| Release build | How CodeQL is triggered |
|---|---|
| `v*` tag pushed by hand (pre-release or stable) | `push` tag trigger in `codeql.yml` |
| Stable promotion (`promote-release.yml`) | `codeql` job calls `codeql.yml` with the stable tag |

The stable tag is created with the workflow token, which fires no push event,
so the promotion must call CodeQL explicitly. There is no `release:` trigger,
which would double-run the tag builds. Dev builds and any other ad-hoc scans
are manual `workflow_dispatch` runs only: `container.yml` does not call
`codeql.yml`, and the `ref` input chooses what to scan.

A called workflow inherits the caller's ref, so `analyze` would otherwise
upload a stable-tag scan as `refs/heads/main`. `codeql.yml` therefore resolves
`inputs.ref` to a full `refs/...` ref (accepting `refs/...`, `heads/...`,
`tags/...`, or a branch or tag name; empty means `github.ref`) and passes the
checked-out commit (`git rev-parse HEAD`) as `sha`, so results are filed
against the scanned tag or branch.

GitHub's default CodeQL setup is turned off for this repository, so
`codeql.yml` is the only code-scanning configuration. Results land in the
Security tab under the `/language:<lang>` categories. The workflow is not a
required check, because it does not run on pull requests.

## Release dry run

`.github/workflows/release-dry-run.yml` runs the same build `release.yml`
runs on a tag, with no publishing: no deploy, no Authenticode signing, no
provenance attestation, no cosign signature, no GitHub release, and no release
secrets. It runs:

- on a pull request that touches `.github/workflows/release*.yml`,
  `packaging/**`, `scripts/publish.sh` or `systemd/**`;
- on manual dispatch. There is no schedule.

If a manually dispatched dry run fails, the workflow opens the
`[CI] Release dry run is failing` tracking issue, or comments with the latest
failed run when that issue is already open. Pull-request failures remain on the
pull request and do not create tracking issues.

It derives the tag from the `crates/rtbit/Cargo.toml` version (the release
version `scripts/check-repo-hygiene.sh` enforces everywhere), builds the Linux
and Windows binaries, the `.deb`, the `.rpm`, the service-files tarball, the
vendored-crates tarball and the CycloneDX SBOM, checks the checksum manifest,
and uploads the set as a 7-day artifact. A release tag is therefore not the
first time the packaging path runs.

Neither the dry run nor `release.yml` sets a job-level `RUSTFLAGS`. Each
target's profile environment is exported inside its own build step, and
`.cargo/config.toml` scopes its rustflags to the `arm*` targets, so the
Windows cross build cannot leak flags into the host build (the failure mode
rustnzb #264 hit).

## Landing

Enqueue with `gh pr merge --auto --rebase` (or the workspace `land-pr`, which
detects the queue and follows the entry's `merge_group` runs). Do not rebase a
PR by hand while it is queued.

## The merge queue (operator)

The queue ruleset on `main` (`POST repos/TheDancingDeveloper-org/rustTorrent/rulesets`):

```json
{"name":"main merge queue","target":"branch","enforcement":"active",
 "conditions":{"ref_name":{"include":["refs/heads/main"],"exclude":[]}},
 "rules":[{"type":"merge_queue","parameters":{"merge_method":"REBASE",
   "max_entries_to_build":3,"min_entries_to_merge":1,"max_entries_to_merge":3,
   "min_entries_to_merge_wait_minutes":5,"grouping_strategy":"ALLGREEN",
   "check_response_timeout_minutes":120}}]}
```

All five required checks are live on `main` as branch protection contexts:
`policy`, `rust`, `webui`, `gui-e2e` and `runner-policy / runner-policy`.
Each of them posts on both `pull_request` and `merge_group`, so a queue entry
never waits for a context that will not start. If a required context is ever
renamed, rename it in branch protection in the same change, or the queue stalls.
