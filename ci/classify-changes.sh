#!/usr/bin/env bash
# Maps the files a change touches to the CI areas that must run (docs/ci.md).
# Prints `key=value` lines for $GITHUB_OUTPUT. Tested by scripts/test-ci-classify.sh.
#
#   EVENT=pull_request BASE_SHA=<sha> ci/classify-changes.sh   # diff against the merge base
#   EVENT=pull_request ci/classify-changes.sh --stdin <files   # one path per line
#
# Any EVENT other than pull_request runs everything and reads no file list.
set -euo pipefail

: "${EVENT:?set EVENT to the GitHub event name}"

if [[ "$EVENT" != pull_request ]]; then
  printf '%s\n' rust=true rust_full=true rust_packages= rust_client_packages= \
    rust_fluent=true rust_webui_build=true webui=true website=true
  exit 0
fi

if [[ "${1:-}" == --stdin ]]; then
  files="$(cat)"
else
  merge_base="$(git merge-base "${BASE_SHA:?set BASE_SHA, or pass --stdin}" HEAD)"
  files="$(git diff --name-only "$merge_base" HEAD)"
fi

rust=false full=false fluent=false webui_build=false webui=false website=false
# Daemon packages take `--no-default-features --features default-tls`. Client
# packages have no such feature, so they are selected in a separate command.
packages=()
client_packages=()

add_package() {
  [[ " ${packages[*]-} " == *" $1 "* ]] || packages+=("$1")
}
add_client_package() {
  [[ " ${client_packages[*]-} " == *" $1 "* ]] || client_packages+=("$1")
}

while IFS= read -r f; do
  case "$f" in
    '') ;;
    # Anything that can change how the workspace resolves or builds
    # (workflows, task scripts, the lockfile or root manifest, the
    # toolchain, cargo config, the nested workspaces) takes the full
    # workspace.
    .github/*|ci/*|Dockerfile*|.dockerignore|rust-toolchain.toml|.cargo/*|\
    Cargo.toml|Cargo.lock|fuzz/*|tests/*|benchv2/*)
      rust=true webui=true website=true full=true ;;
    # The web UI is tested by its own jobs, not by a Rust build.
    crates/librtbit/webui/*) webui=true ;;
    # The native app consumes the daemon's API types directly.
    crates/librtbit/src/http_api_types.rs)
      rust=true fluent=true; add_package swarmforge ;;
    # The build script embeds the web UI, which only a `webui` build runs.
    crates/librtbit/build.rs)
      rust=true webui_build=true; add_package swarmforge ;;
    crates/librtbit/*) rust=true; add_package swarmforge ;;
    crates/rtbit/*) rust=true; add_package rtbit ;;
    # The native client and UI crates are dependencies of the fluent app, so
    # changes to either must test the app as well.
    crates/rtbit-client/*) rust=true fluent=true; add_client_package rtbit-client ;;
    crates/rtbit-ui-core/*) rust=true fluent=true; add_client_package rtbit-ui-core ;;
    website/*) website=true ;;
    # An unrecognised crate path (a new member, or a path we have not
    # mapped yet) is not safe to narrow, so it takes everything.
    crates/*) rust=true full=true ;;
  esac
done <<<"$files"

# Added last so the changed crates come first in the list.
if [[ "$fluent" == true ]]; then
  add_client_package rtbit-fluent
fi
# A Rust change we could not attribute to a package still needs the
# full workspace rather than no check at all.
if [[ "$rust" == true && ${#packages[@]} -eq 0 && ${#client_packages[@]} -eq 0 ]]; then
  full=true
fi
if [[ "$full" == true ]]; then
  webui_build=true
fi

printf '%s\n' "rust=$rust" "rust_full=$full" "rust_packages=${packages[*]-}" \
  "rust_client_packages=${client_packages[*]-}" "rust_fluent=$fluent" \
  "rust_webui_build=$webui_build" "webui=$webui" "website=$website"
