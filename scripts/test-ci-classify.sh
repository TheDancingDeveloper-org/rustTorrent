#!/usr/bin/env bash
# Checks the path scoping of ci.yml (ci/classify-changes.sh): each case feeds a
# list of changed files to the real script and compares its whole output.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
classify="$here/../ci/classify-changes.sh"

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

# output <key=value>... prints the complete output, with the given keys changed
# from their "nothing to run" defaults.
output() {
  local key kv value
  for key in rust rust_full rust_packages rust_client_packages rust_fluent \
    rust_webui_build webui website; do
    case "$key" in
      *_packages) value='' ;;
      *) value=false ;;
    esac
    for kv in "$@"; do
      [[ "${kv%%=*}" != "$key" ]] || value="${kv#*=}"
    done
    printf '%s=%s\n' "$key" "$value"
  done
}

# expect <name> <files, space-separated> <key=value>...
expect() {
  local name="$1" files="$2" want got
  shift 2
  want="$(output "$@")"
  got="$(tr ' ' '\n' <<<"$files" | EVENT=pull_request bash "$classify" --stdin)" ||
    fail "$name: classifier exited non-zero"
  [[ "$got" == "$want" ]] || fail "$name:"$'\n'"$(diff <(echo "$want") <(echo "$got") || true)"
}

client=crates/rtbit-client/tests/wire.rs
ui_core=crates/rtbit-ui-core/src/state.rs
api_types=crates/librtbit/src/http_api_types.rs
session=crates/librtbit/src/session.rs
daemon=crates/rtbit/src/main.rs

# Client crates: their own tests plus the app, never the daemon packages.
expect 'client only' "$client" \
  rust=true rust_fluent=true 'rust_client_packages=rtbit-client rtbit-fluent'
expect 'ui-core only' "$ui_core" \
  rust=true rust_fluent=true 'rust_client_packages=rtbit-ui-core rtbit-fluent'
expect 'client and ui-core' "$client crates/rtbit-client/src/lib.rs $ui_core" \
  rust=true rust_fluent=true 'rust_client_packages=rtbit-client rtbit-ui-core rtbit-fluent'
expect 'client and daemon' "$client $daemon" \
  rust=true rust_fluent=true rust_packages=rtbit \
  'rust_client_packages=rtbit-client rtbit-fluent'

# API types: the crate that defines and tests them, plus the app.
expect 'api types only' "$api_types" \
  rust=true rust_fluent=true rust_packages=swarmforge rust_client_packages=rtbit-fluent
expect 'api types and librtbit' "$api_types $session" \
  rust=true rust_fluent=true rust_packages=swarmforge rust_client_packages=rtbit-fluent
expect 'api types and daemon' "$api_types $daemon" \
  rust=true rust_fluent=true 'rust_packages=swarmforge rtbit' rust_client_packages=rtbit-fluent
expect 'api types and client' "$api_types $client" \
  rust=true rust_fluent=true rust_packages=swarmforge \
  'rust_client_packages=rtbit-client rtbit-fluent'

# Daemon crates and the web UI.
expect 'librtbit only' "$session" rust=true rust_packages=swarmforge
expect 'daemon only' "$daemon" rust=true rust_packages=rtbit
expect 'build script' crates/librtbit/build.rs \
  rust=true rust_packages=swarmforge rust_webui_build=true
expect 'web UI only' crates/librtbit/webui/src/main.tsx webui=true

# Everything else.
expect 'website' website/index.html website=true
expect 'docs' 'docs/ci.md README.md'
expect 'no files' ''
expect 'unmapped crate' crates/librtbit-core/src/lib.rs \
  rust=true rust_full=true rust_webui_build=true
for f in .github/workflows/ci.yml ci/classify-changes.sh Cargo.lock Cargo.toml \
  Dockerfile .dockerignore rust-toolchain.toml .cargo/config.toml fuzz/a tests/a benchv2/a; do
  expect "full workspace: $f" "$f" \
    rust=true rust_full=true rust_webui_build=true webui=true website=true
done

for event in merge_group workflow_dispatch; do
  got="$(EVENT="$event" bash "$classify" </dev/null)"
  want="$(output rust=true rust_full=true rust_fluent=true rust_webui_build=true webui=true website=true)"
  [[ "$got" == "$want" ]] || fail "$event does not run everything: $got"
done

# A pull request without a base must fail, not classify as "nothing changed".
if EVENT=pull_request BASE_SHA='' bash "$classify" </dev/null >/dev/null 2>&1; then
  fail 'accepted a pull request without BASE_SHA'
fi

# The diff mode compares with the merge base, so commits that landed on the
# base branch after the fork point do not count.
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
(
  cd "$work"
  export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
  git init -q -b main
  git config user.name test
  git config user.email test@example.invalid
  git commit -q --allow-empty -m root
  git checkout -q -b change
  mkdir -p "$(dirname "$daemon")"
  touch "$daemon"
  git add .
  git commit -q -m change
  git checkout -q main
  touch Cargo.lock
  git add .
  git commit -q -m base
  git checkout -q change
)
got="$(cd "$work" && EVENT=pull_request BASE_SHA="$(git rev-parse main)" bash "$classify")"
[[ "$got" == "$(output rust=true rust_packages=rtbit)" ]] || fail "diff mode: $got"

echo "CI path scoping: ok"
