#!/usr/bin/env bash
# Build the rustTorrent desktop MSI with WiX (WI-5409). Runs on the
# self-hosted Windows runner (Git Bash) after the executables are signed.
#
#   build-msi.sh <tag> <bundle-dir> <out-dir>
#
# <bundle-dir> holds the signed rtbit-fluent.exe and rtbit.exe. The result is
# <out-dir>/rtbit-desktop-<tag>-windows-x86_64.msi (unsigned; sign-msi.sh signs
# it on Linux).
#
# Needs `wix` on PATH with the UI and Firewall extensions of the same pinned
# version (the workflows install them; see WIX_VERSION in the workflow).
#
# MSI ProductVersion must be numeric x.y.z, so the release tag maps by
# dropping the leading "v" and any pre-release or build suffix:
#   v0.2.0-beta.5 -> 0.2.0     v1.4.2 -> 1.4.2     v0.2.0+build -> 0.2.0
# Pre-releases of one x.y.z therefore share a ProductVersion; the package
# allows same-version upgrades so a later beta still replaces an earlier one.
set -euo pipefail

tag="${1:?usage: build-msi.sh <tag> <bundle-dir> <out-dir>}"
bundle="${2:?usage: build-msi.sh <tag> <bundle-dir> <out-dir>}"
out="${3:?usage: build-msi.sh <tag> <bundle-dir> <out-dir>}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

version="${tag#v}"
version="${version%%[-+]*}"
if ! [[ "$version" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)$ ]]; then
  echo "::error::cannot map tag '$tag' to an MSI x.y.z version" >&2
  exit 1
fi
if ((BASH_REMATCH[1] > 255 || BASH_REMATCH[2] > 255 || BASH_REMATCH[3] > 65535)); then
  echo "::error::version $version is outside the MSI ProductVersion range (255.255.65535)" >&2
  exit 1
fi

# The build copies from the bundle and writes the MSI from a temp directory
# (cd "$work" below), so resolve both arguments to absolute paths first.
test -d "$bundle" || { echo "::error::bundle dir not found: $bundle" >&2; exit 1; }
bundle="$(cd "$bundle" && pwd)"
mkdir -p "$out"
out="$(cd "$out" && pwd)"
test -f "$bundle/rtbit-fluent.exe"
test -f "$bundle/rtbit.exe"

work="$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/msi.XXXXXX")"
trap 'rm -rf "$work"' EXIT

# The installer's licence page shows the repository licence as RTF.
{
  printf '%s\n' '{\rtf1\ansi\deff0{\fonttbl{\f0 Courier New;}}\f0\fs18'
  sed -e 's/\r$//' -e 's/\\/\\\\/g' -e 's/{/\\{/g' -e 's/}/\\}/g' -e 's/$/\\par/' "$here/LICENSE"
  printf '%s\n' '}'
} > "$work/license.rtf"

msi="$out/rtbit-desktop-$tag-windows-x86_64.msi"
rm -f "$msi"
# Relative paths only: wix.exe is a native Windows program, and Git Bash
# would otherwise hand it POSIX-style absolute paths.
(
  cd "$work"
  cp "$here/packaging/windows/rustTorrent.wxs" .
  mkdir bundle
  cp "$bundle/rtbit-fluent.exe" "$bundle/rtbit.exe" bundle/
  wix build rustTorrent.wxs \
    -arch x64 \
    -ext WixToolset.UI.wixext \
    -ext WixToolset.Firewall.wixext \
    -d "Version=$version" \
    -d "BundleDir=bundle" \
    -o rustTorrent.msi
)
install -m 644 "$work/rustTorrent.msi" "$msi"
test -s "$msi"
echo "built $msi (ProductVersion $version)"
