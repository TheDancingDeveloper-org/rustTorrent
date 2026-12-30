#!/usr/bin/env bash
# Checks the runner selection policy (ci/check-runners.py, run by
# ci/migration-policy.sh). Each case writes one workflow to a temp directory and
# runs the real check there.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
check="$here/../ci/check-runners.py"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/.github/workflows"

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

# run_check <runs-on value> runs the check on a workflow with that runner.
run_check() {
  printf 'jobs:\n  job:\n    runs-on:%s\n    steps:\n      - run: true\n' "$1" \
    >"$work/.github/workflows/ci.yml"
  (cd "$work" && python3 "$check" 2>&1)
}

accept() {
  local out
  out="$(run_check "$1")" || fail "rejected runs-on:$1: $out"
}

# reject <runs-on value> <expected message>
reject() {
  local out
  ! out="$(run_check "$1")" || fail "accepted runs-on:$1"
  grep -qF -- "$2" <<<"$out" || fail "runs-on:$1 did not report '$2': $out"
}

unhosted="runner selection is not allowed"
dynamic="dynamic runner selection requires explicit review"

accept ' ubuntu-24.04'
mv "$work/.github/workflows/ci.yml" "$work/.github/workflows/release.yml"
if (cd "$work" && python3 "$check" >/dev/null 2>&1); then
  fail "accepted hosted release job"
fi
mv "$work/.github/workflows/release.yml" "$work/.github/workflows/ci.yml"
reject ' [ubuntu-24.04, linux]' "$unhosted"
accept ' ci-small'
accept ' [ci-small]'
accept $'\n      - ci-small'
accept ' [self-hosted, linux]'
accept ' [self-hosted, ci-small]'

reject ' [ci-small, linux]' "$unhosted"
reject $'\n      - ci-small\n      - linux' "$unhosted"
reject ' ubuntu-latest' "$unhosted"
reject ' [ubuntu-latest]' "$unhosted"
reject ' ${{ matrix.runner }}' "$dynamic"
reject ' [self-hosted, "${{ matrix.runner }}"]' "$dynamic"

echo "runner selection policy: ok"
