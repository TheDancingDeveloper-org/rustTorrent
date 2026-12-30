# Codex Guidance

This directory already has Claude project guidance.

Before changing files here:

- Read the workspace-level `AGENTS.md` before changing files.
- Read `CLAUDE.md` in this directory and follow it as local project guidance.
- Do not edit `CLAUDE.md` unless the user explicitly asks for that.

## CI and landing

PR checks are path-scoped and the merge queue runs the full suite. Land by
enqueuing (`gh pr merge --auto --rebase`), not by rebasing after every sibling
merge. See `docs/ci.md`.

The required `policy` check (`ci/migration-policy.sh`) fails any commit whose
author, committer or message (trailers included) contains the legacy
identifier in its `forbidden` variable, so commit with the GitHub noreply
address, never a personal one.

## Writing and running tests

See [docs/TESTING.md](docs/TESTING.md) and [CONTRIBUTING.md](CONTRIBUTING.md)
for the full suite.

- **Web UI unit tests (`crates/librtbit/webui/src/helper/*.test.mjs`)**:
  `tsconfig.json` has `allowJs: true`, `checkJs: true`, and `strict: true`,
  and `npm run build` runs `tsc --noEmit`. Start new `.test.mjs` files with
  `// @ts-nocheck` (as used by existing helper tests) unless they are fully
  type-checked with JSDoc, or `npm run build` will fail. Run from
  `crates/librtbit/webui`:
  - `npm test` (`node --test src/helper/*.test.mjs`)
  - `npm run lint`
  - `npm run build`
  - `npm run test:e2e` for UI-visible changes (Playwright mock suite).
- **Rust tests**: Run targeted checks for the crate(s) you touch (the merge
  queue runs the full workspace). `<crate>` is the Cargo package name
  (`crates/librtbit` is `swarmforge`). Only `swarmforge` and `rtbit` have
  `default-tls`; for any other crate drop
  `--no-default-features --features default-tls`:
  - `cargo fmt --all -- --check`
  - `cargo clippy -p <crate> --no-default-features --features default-tls -- -D warnings`
  - `cargo nextest run -p <crate> --all-targets --locked --no-default-features --features default-tls`
  - `cargo nextest` does not run doctests; API e2e tests in
    `crates/rtbit/tests/api_e2e/` are `#[ignore]` and run with
    `--run-ignored only`.
  - When touching `crates/rtbit-client/`, `crates/rtbit-ui-core/`, or
    `crates/librtbit/src/http_api_types.rs`, also run
    `cargo nextest run -p rtbit-fluent` (without `default-tls`).
- **Scripts / hygiene**: `make check-repo` (or the scripts listed in
  `docs/TESTING.md`).
