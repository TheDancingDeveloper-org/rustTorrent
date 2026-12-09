#!/usr/bin/env bash
# Authenticode-sign the desktop MSI (WI-5409) and regenerate
# SHA256SUMS-<tag>.txt so it lists the signed bytes.
#
#   sign-msi.sh <tag> <dir>
#
# Same environment contract as sign-windows.sh. Runs on Linux, after the MSI
# has been built on Windows from the already-signed executables.
set -euo pipefail

tag="${1:?usage: sign-msi.sh <tag> <dir>}"
dir="${2:?usage: sign-msi.sh <tag> <dir>}"
: "${RUSTTORRENT_AUTHENTICODE_PFX_B64:?RUSTTORRENT_AUTHENTICODE_PFX_B64 is not set}"
: "${RUSTTORRENT_AUTHENTICODE_PFX_PASSWORD:?RUSTTORRENT_AUTHENTICODE_PFX_PASSWORD is not set}"
tsa="${AUTHENTICODE_TSA_URL:-http://timestamp.digicert.com}"

msi="$dir/rtbit-desktop-$tag-windows-x86_64.msi"
test -f "$msi"

umask 077
work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/authenticode.XXXXXX")
trap 'rm -rf "$work"' EXIT
printf '%s' "$RUSTTORRENT_AUTHENTICODE_PFX_B64" | base64 -d > "$work/key.pfx"
printf '%s' "$RUSTTORRENT_AUTHENTICODE_PFX_PASSWORD" > "$work/pass"

osslsigncode sign \
  -pkcs12 "$work/key.pfx" \
  -readpass "$work/pass" \
  -h sha256 \
  -n "rustTorrent" \
  -i "https://github.com/TheDancingDeveloper-org/rustTorrent" \
  -ts "$tsa" \
  -in "$msi" -out "$work/signed.msi"
install -m 644 "$work/signed.msi" "$msi"

(cd "$dir" && sha256sum rtbit-*) > "$dir/SHA256SUMS-$tag.txt"
