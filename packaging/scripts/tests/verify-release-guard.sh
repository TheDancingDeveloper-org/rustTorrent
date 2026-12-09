#!/usr/bin/env bash
# Checks the VERIFY_RELEASE_DRY_RUN allowlist in verify-release.sh: the cosign
# skip is honoured only under release-dry-run.yml; anywhere else (release.yml,
# promote-release.yml calling release.yml, no ref at all) a set variable fails
# closed. Run from anywhere: bash packaging/scripts/tests/verify-release-guard.sh
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
script="$here/../verify-release.sh"
work=$(mktemp -d "${TMPDIR:-/tmp}/verify-release-guard.XXXXXX")
trap 'rm -rf "$work"' EXIT
# An empty release dir: every case stops before any artefact check that
# would need real files, after the guard has decided.
: > "$work/SHA256SUMS-v0.0.0.txt"
repo=TheDancingDeveloper-org/rustTorrent
fail=0

# run <dry-run value or "-" for unset> <workflow ref or "-" for unset>
run() {
  local -a envs=(RUSTTORRENT_AUTHENTICODE_CERT_PEM_B64=dummy)
  [ "$1" != - ] && envs+=("VERIFY_RELEASE_DRY_RUN=$1")
  [ "$2" != - ] && envs+=("GITHUB_WORKFLOW_REF=$2")
  set +e
  out=$(env -u VERIFY_RELEASE_DRY_RUN -u GITHUB_WORKFLOW_REF \
    "${envs[@]}" bash "$script" v0.0.0 "$work" 2>&1)
  rc=$?
  set -e
}

expect_refused() {
  run "$1" "$2"
  if [ "$rc" -eq 0 ] || ! grep -q 'VERIFY_RELEASE_DRY_RUN' <<<"$out" \
    || grep -q 'skipping the cosign' <<<"$out"; then
    echo "FAIL: dry-run=$1 ref=$2 should be refused (rc=$rc): $out" >&2
    fail=1
  else
    echo "ok: refused dry-run=$1 ref=$2"
  fi
}

expect_skip() {
  run "$1" "$2"
  if ! grep -q 'skipping the cosign' <<<"$out"; then
    echo "FAIL: dry-run=$1 ref=$2 should skip cosign (rc=$rc): $out" >&2
    fail=1
  else
    echo "ok: skipped cosign dry-run=$1 ref=$2"
  fi
}

expect_cosign() {
  run "$1" "$2"
  if grep -q 'skipping the cosign\|::error::VERIFY_RELEASE_DRY_RUN' <<<"$out"; then
    echo "FAIL: dry-run=$1 ref=$2 should go to the cosign check: $out" >&2
    fail=1
  else
    echo "ok: cosign path dry-run=$1 ref=$2"
  fi
}

expect_skip 1 "$repo/.github/workflows/release-dry-run.yml@refs/heads/main"
expect_refused 1 "$repo/.github/workflows/release.yml@refs/tags/v1.2.3"
expect_refused 1 "$repo/.github/workflows/promote-release.yml@refs/heads/main"
expect_refused 1 "$repo/.github/workflows/ci.yml@refs/heads/main"
expect_refused 1 -
expect_refused 0 "$repo/.github/workflows/release.yml@refs/tags/v1.2.3"
expect_refused yes "$repo/.github/workflows/release-dry-run.yml@refs/heads/main"
expect_cosign - "$repo/.github/workflows/release.yml@refs/tags/v1.2.3"
expect_cosign - "$repo/.github/workflows/promote-release.yml@refs/heads/main"

exit "$fail"
