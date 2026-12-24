#!/usr/bin/env bash
# Install the pinned WiX toolset and the extensions build-msi.sh uses into a
# per-run directory (WI-5424). Runs on the self-hosted Windows runner (Git
# Bash); nothing goes into the runner's global WiX or NuGet caches:
# NUGET_PACKAGES, DOTNET_CLI_HOME and NUGET_HTTP_CACHE_PATH all point under
# <dest-dir> for every dotnet call here.
#
#   install-wix.sh <dest-dir>
#
# Each .nupkg is downloaded from nuget.org into <dest-dir>, checked against the
# SHA-512 pinned below, and its NuGet signature verified with
# `dotnet nuget verify --all` before anything is installed from it. The wix
# tool is then installed from that local folder only (a nuget.config that
# clears every other source), and the extension DLLs are unpacked into
# <dest-dir>/ext, which build-msi.sh reads through WIX_EXT_DIR.
#
# When GITHUB_PATH / GITHUB_ENV are set, the tool directory is added to PATH
# and WIX_EXT_DIR is exported for later steps.
#
# Bump: change WIX_VERSION and every hash together, from
#   curl -sSf https://api.nuget.org/v3-flatcontainer/<id>/<v>/<id>.<v>.nupkg | sha512sum
set -euo pipefail

dest="${1:?usage: install-wix.sh <dest-dir>}"

WIX_VERSION=5.0.2
# package id (lowercase, as nuget.org's flat container names it) and SHA-512
packages=(
  "wix cfe7eed5d79371a57e4d10a8e3ee87ac9e3c49d9e3fb27908e3312b53237196ecdc4510f6a49d809dc6b7f4a84be0757ae361d8cb9e464a0ac352a934cea3638"
  "wixtoolset.ui.wixext 5da662e69dfa6e9bdece714bef201a55085fd7dfd660c31b90aa35a9223574396617b7efcc7ff6e5d953a44bd10ba9503ba0e43ae746fed35cf516575e83c9f8"
  "wixtoolset.firewall.wixext f55d91fabf76513b6826e69fb32eeda884da751e57a9b7cad59362343bdc333b253d79e91cedd37b514ba57fd5cc8dfd24aaab778f8b2ce8e6c12bb735c54a9c"
)

command -v dotnet >/dev/null || { echo "::error::the .NET SDK (dotnet) is not on this runner's PATH" >&2; exit 1; }

winpath() {
  if command -v cygpath >/dev/null; then cygpath -w "$1"; else printf '%s\n' "$1"; fi
}

rm -rf "$dest"
mkdir -p "$dest/feed" "$dest/tool" "$dest/ext"
dest="$(cd "$dest" && pwd)"
mkdir -p "$dest/packages" "$dest/dotnet-home" "$dest/http-cache"

# Keep dotnet and NuGet off the runner's global state: the global packages
# folder (~/.nuget/packages) could otherwise already hold a wix/$WIX_VERSION
# from an earlier run, and `dotnet tool install` would use that copy instead
# of the hashed .nupkg in the local feed. With these under <dest-dir>, the
# packages folder starts empty, so the verified file is the one installed.
NUGET_PACKAGES="$(winpath "$dest/packages")"
DOTNET_CLI_HOME="$(winpath "$dest/dotnet-home")"
NUGET_HTTP_CACHE_PATH="$(winpath "$dest/http-cache")"
export NUGET_PACKAGES DOTNET_CLI_HOME NUGET_HTTP_CACHE_PATH

for entry in "${packages[@]}"; do
  id="${entry%% *}"
  want="${entry#* }"
  file="$dest/feed/$id.$WIX_VERSION.nupkg"
  curl -sSfL --retry 3 -o "$file" "https://api.nuget.org/v3-flatcontainer/$id/$WIX_VERSION/$id.$WIX_VERSION.nupkg"
  got="$(sha512sum "$file" | cut -d' ' -f1)"
  if [ "$got" != "$want" ]; then
    echo "::error::$id $WIX_VERSION: SHA-512 $got does not match the pinned $want" >&2
    exit 1
  fi
  dotnet nuget verify --all "$(winpath "$file")"
done

# Install the tool from the verified local feed only.
cat > "$dest/nuget.config" <<XML
<?xml version="1.0" encoding="utf-8"?>
<configuration>
  <packageSources>
    <clear />
    <add key="verified" value="$(winpath "$dest/feed")" />
  </packageSources>
</configuration>
XML
dotnet tool install wix --version "$WIX_VERSION" \
  --tool-path "$(winpath "$dest/tool")" \
  --configfile "$(winpath "$dest/nuget.config")"

for ext in WixToolset.UI.wixext WixToolset.Firewall.wixext; do
  id="$(printf '%s' "$ext" | tr '[:upper:]' '[:lower:]')"
  rm -rf "$dest/unpack"
  mkdir "$dest/unpack"
  if command -v unzip >/dev/null; then
    unzip -q "$dest/feed/$id.$WIX_VERSION.nupkg" "wixext5/$ext.dll" -d "$dest/unpack"
  else
    # Windows' own bsdtar reads zip archives. Name it in full: Git Bash's GNU tar
    # comes first on PATH. Git for Windows 2.56 no longer ships unzip.
    (cd "$dest/unpack" && "$(cygpath -u "$SYSTEMROOT")/System32/tar.exe" -xf "$(winpath "$dest/feed/$id.$WIX_VERSION.nupkg")" "wixext5/$ext.dll")
  fi
  cp "$dest/unpack/wixext5/$ext.dll" "$dest/ext/"
  test -s "$dest/ext/$ext.dll"
done

if [ -n "${GITHUB_PATH:-}" ]; then
  winpath "$dest/tool" >> "$GITHUB_PATH"
fi
if [ -n "${GITHUB_ENV:-}" ]; then
  echo "WIX_EXT_DIR=$(winpath "$dest/ext")" >> "$GITHUB_ENV"
fi
echo "installed wix $WIX_VERSION into $dest"
