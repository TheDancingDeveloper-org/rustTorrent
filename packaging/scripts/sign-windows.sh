#!/usr/bin/env bash
# Authenticode-sign every Windows executable in a release directory and
# build the desktop bundle zip from the signed executables, and regenerate
# SHA256SUMS-<tag>.txt so it lists the signed bytes.
#
#   sign-windows.sh <tag> <dir>
#
# Reads the signing key from the environment, never from argv:
#   RUSTTORRENT_AUTHENTICODE_PFX_B64       base64 PKCS#12 (key and certificate)
#   RUSTTORRENT_AUTHENTICODE_PFX_PASSWORD  its password
#   AUTHENTICODE_TSA_URL                   RFC 3161 timestamp server (optional)
# The decoded PKCS#12 and the password file live in a private temp directory
# that is removed on exit.
set -euo pipefail

tag="${1:?usage: sign-windows.sh <tag> <dir>}"
dir="${2:?usage: sign-windows.sh <tag> <dir>}"
: "${RUSTTORRENT_AUTHENTICODE_PFX_B64:?RUSTTORRENT_AUTHENTICODE_PFX_B64 is not set}"
: "${RUSTTORRENT_AUTHENTICODE_PFX_PASSWORD:?RUSTTORRENT_AUTHENTICODE_PFX_PASSWORD is not set}"
tsa="${AUTHENTICODE_TSA_URL:-http://timestamp.digicert.com}"

# Every Windows executable the release ships: the standalone daemon (gnu), and
# the desktop bundle's native client and native daemon (msvc). All three must
# be present; the glob below picks them up.
test -f "$dir/rtbit-$tag-windows-x86_64.exe"
test -f "$dir/rtbit-fluent-$tag-windows-x86_64.exe"
test -f "$dir/rtbit-msvc-$tag-windows-x86_64.exe"
exes=("$dir"/rtbit*-"$tag"-windows-x86_64.exe)

umask 077
work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/authenticode.XXXXXX")
trap 'rm -rf "$work"' EXIT
printf '%s' "$RUSTTORRENT_AUTHENTICODE_PFX_B64" | base64 -d > "$work/key.pfx"
printf '%s' "$RUSTTORRENT_AUTHENTICODE_PFX_PASSWORD" > "$work/pass"

for exe in "${exes[@]}"; do
  osslsigncode sign \
    -pkcs12 "$work/key.pfx" \
    -readpass "$work/pass" \
    -h sha256 \
    -n "rustTorrent" \
    -i "https://github.com/TheDancingDeveloper-org/rustTorrent" \
    -ts "$tsa" \
    -in "$exe" -out "$work/signed.exe"
  install -m 644 "$work/signed.exe" "$exe"
  # osslsigncode refuses to overwrite its -out file, so each executable needs
  # a fresh one.
  rm -f "$work/signed.exe"
done

# The desktop bundle (WI-5409 installer input): the signed client and daemon
# under their install names. Zipped here, after signing, so it carries the
# signed bytes.
bundle="$work/bundle"
mkdir "$bundle"
install -m 755 "$dir/rtbit-fluent-$tag-windows-x86_64.exe" "$bundle/rtbit-fluent.exe"
install -m 755 "$dir/rtbit-msvc-$tag-windows-x86_64.exe" "$bundle/rtbit.exe"
zip_out="$dir/rtbit-desktop-$tag-windows-x86_64.zip"
rm -f "$zip_out"
zip_abs="$(cd "$dir" && pwd)/rtbit-desktop-$tag-windows-x86_64.zip"
(cd "$bundle" && python3 -m zipfile -c "$zip_abs" rtbit-fluent.exe rtbit.exe)
test -s "$zip_out"

(cd "$dir" && sha256sum rtbit-*) > "$dir/SHA256SUMS-$tag.txt"
