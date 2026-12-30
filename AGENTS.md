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

[docs/TESTING.md](docs/TESTING.md) has the exact commands, package names and
feature flags. Run only the checks for what you touch; the merge queue runs
the full suite.

- **Rust**: follow
  [Targeted checks](docs/TESTING.md#targeted-checks-for-the-crates-you-touch).
  `crates/librtbit` is the package `swarmforge`; test it with
  `--features default-tls,http-api,http-api-client`, because `default-tls`
  alone passes but skips the HTTP API and RSS tests. Changes to API types or
  the client crates also need the `rtbit-fluent` tests.
- **API end to end**: `#[ignore]` by default; see
  [API end-to-end tests](docs/TESTING.md#api-end-to-end-tests).
- **Web UI**: run `npm ci` first on a fresh checkout, then the
  [unit and build checks](docs/TESTING.md#web-ui-unit-and-build-checks). Start
  new `.test.mjs` files with `// @ts-nocheck` or `npm run build` can fail. For
  UI-visible changes also run the
  [browser suite](docs/TESTING.md#browser-gui-tests).
- **Scripts and hygiene**: `make check-repo`, or the
  [script checks](docs/TESTING.md#release-and-packaging-script-checks).
