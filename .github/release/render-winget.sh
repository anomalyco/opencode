#!/usr/bin/env bash
# render-winget.sh: writes the WinGet manifests for Anomaly.OpenCode and Anomaly.OpenCode.Desktop.
# Submission to microsoft/winget-pkgs is paused until the packages are accepted, so the workflow
# only uploads them.
#
# Modes:
#   render-winget.sh --from-published <out dir>
#     Reads confirmed published CLI and desktop file metadata from opencode.ai/update (never points
#     WinGet at unpublished bytes; works identically on normal latest, desktop-recovery, and attach-only).
#   render-winget.sh <sign-windows dir> <sign-desktop-windows dir> <out dir>
#     Dry-run / local rendering mode from staged signed artifacts.
. "$(dirname "$0")/lib.sh"

from_published=false
if [ "${1:-}" = --from-published ]; then
  from_published=true
  shift
  out=${1:?Missing output directory}
else
  cli=${1:?Missing CLI dir}
  desktop=${2:?Missing desktop dir}
  out=${3:?Missing output directory}
fi

sum_file() { sha256 "$1" | cut -c1-64 | tr a-f A-F; }
date=$(date -u +%F)
header() {
  printf '# yaml-language-server: $schema=https://aka.ms/winget-manifest.%s.1.12.0.schema.json\n\nPackageIdentifier: %s\nPackageVersion: %s\n' \
    "$2" "$1" "$OPENCODE_VERSION"
}
footer() { printf 'ManifestType: %s\nManifestVersion: 1.12.0\n' "$1"; }
manifests() {
  local id=$1 name=$2 description=$3 moniker=$4
  shift 4
  mkdir -p "$out/$id"
  { header "$id" version; echo "DefaultLocale: en-US"; footer version; } > "$out/$id/$id.yaml"
  { header "$id" installer; printf '%s\n' "$@" "ReleaseDate: $date"; footer installer; } > "$out/$id/$id.installer.yaml"
  {
    header "$id" defaultLocale
    printf '%s\n' "PackageLocale: en-US" "Publisher: OpenCode" "PublisherUrl: https://anoma.ly/" \
      "PublisherSupportUrl: https://github.com/anomalyco/opencode/issues" "PrivacyUrl: https://opencode.ai/legal/privacy-policy" \
      "PackageName: $name" "PackageUrl: https://opencode.ai/" "License: MIT" "LicenseUrl: https://github.com/anomalyco/opencode/blob/HEAD/LICENSE" \
      "ShortDescription: $description" "Moniker: $moniker" "Tags:" "- ai" "- coding-agent" "- developer-tools" \
      "Documentations:" "- DocumentLabel: Docs" "  DocumentUrl: https://opencode.ai/docs"
    footer defaultLocale
  } > "$out/$id/$id.locale.en-US.yaml"
}

if [ "$from_published" = true ]; then
  UPDATE_BASE_URL=${OPENCODE_UPDATE_BASE_URL:-https://opencode.ai/update}
  UPDATE_BASE_URL=${UPDATE_BASE_URL%/}
  case "$UPDATE_BASE_URL" in
    https://opencode.ai/update | http://127.0.0.1:*) ;;
    *) die "Unsupported OPENCODE_UPDATE_BASE_URL: $UPDATE_BASE_URL" ;;
  esac
  poll_attempts="${OPENCODE_WINGET_POLL_ATTEMPTS:-15}"
  poll_sleep="${OPENCODE_WINGET_POLL_SLEEP:-5}"
  work=$(mktemp -d)
  trap 'rm -rf "$work"' EXIT

  fetch_published_component() {
    local comp=$1 dst=$2 attempt status ver
    for ((attempt = 1; attempt <= poll_attempts; attempt++)); do
      status=$(curl -sS --connect-timeout 15 --max-time 30 -w '%{http_code}' \
        "$UPDATE_BASE_URL/api/latest/$comp/opencode" -o "$dst") || status="000"
      if [ "$status" = 200 ]; then
        ver=$(jq -r '.version // ""' "$dst" 2>/dev/null || true)
        if [ "$ver" = "$OPENCODE_VERSION" ]; then
          return 0
        fi
        echo "render-winget: attempt $attempt/$poll_attempts: $comp serves '$ver', waiting for '$OPENCODE_VERSION'..." >&2
      else
        echo "render-winget: attempt $attempt/$poll_attempts: $comp HTTP $status; retrying..." >&2
      fi
      if [ "$attempt" -lt "$poll_attempts" ]; then sleep "$poll_sleep"; fi
    done
    die "Published latest/$comp/opencode did not serve '$OPENCODE_VERSION' after $poll_attempts attempts."
  }

  read_published_entry() {
    local file=$1 name=$2 url hash origin
    url=$(jq -er --arg n "$name" '.metadata.files[$n].url' "$file") ||
      die "Published metadata lacks url for '$name'."
    hash=$(jq -er --arg n "$name" '.metadata.files[$n].sha256' "$file") ||
      die "Published metadata lacks sha256 for '$name'."
    [[ "$hash" =~ ^[0-9a-f]{64}$ ]] || die "Invalid published sha256 '$hash' for '$name'."
    if [ "$url" != "https://opencode.ai/files/bin/$OPENCODE_VERSION/$hash/$name" ] &&
       [ "$url" != "https://opencode.ai/files/bin/$OPENCODE_VERSION/$name" ]; then
      if [[ "$UPDATE_BASE_URL" == http://127.0.0.1:* ]]; then
        origin=$(printf '%s' "$UPDATE_BASE_URL" | sed -E 's|^(http://127\.0\.0\.1:[0-9]+).*|\1|')
        [ "$url" = "$origin/files/bin/$OPENCODE_VERSION/$hash/$name" ] ||
          [ "$url" = "$origin/files/bin/$OPENCODE_VERSION/$name" ] ||
          die "Unexpected published URL '$url' for '$name'."
      else
        die "Unexpected published URL '$url' for '$name'."
      fi
    fi
    printf '%s\t%s\n' "$url" "$(printf '%s' "$hash" | tr a-f A-F)"
  }

  fetch_published_component cli "$work/cli.json"
  fetch_published_component desktop "$work/desktop.json"

  cli_x64_entry=$(read_published_entry "$work/cli.json" "opencode-windows-x64-baseline.zip")
  IFS=$'\t' read -r cli_x64_url cli_x64_sha <<< "$cli_x64_entry"
  [ -n "$cli_x64_url" ] && [ -n "$cli_x64_sha" ] || die "Empty published entry for opencode-windows-x64-baseline.zip."

  cli_arm64_entry=$(read_published_entry "$work/cli.json" "opencode-windows-arm64.zip")
  IFS=$'\t' read -r cli_arm64_url cli_arm64_sha <<< "$cli_arm64_entry"
  [ -n "$cli_arm64_url" ] && [ -n "$cli_arm64_sha" ] || die "Empty published entry for opencode-windows-arm64.zip."

  desk_x64_entry=$(read_published_entry "$work/desktop.json" "opencode-desktop-win-x64.exe")
  IFS=$'\t' read -r desk_x64_url desk_x64_sha <<< "$desk_x64_entry"
  [ -n "$desk_x64_url" ] && [ -n "$desk_x64_sha" ] || die "Empty published entry for opencode-desktop-win-x64.exe."

  desk_arm64_entry=$(read_published_entry "$work/desktop.json" "opencode-desktop-win-arm64.exe")
  IFS=$'\t' read -r desk_arm64_url desk_arm64_sha <<< "$desk_arm64_entry"
  [ -n "$desk_arm64_url" ] && [ -n "$desk_arm64_sha" ] || die "Empty published entry for opencode-desktop-win-arm64.exe."
else
  base="https://opencode.ai/files/bin/$OPENCODE_VERSION"
  cli_x64_url="$base/opencode-windows-x64-baseline.zip"
  cli_x64_sha=$(sum_file "$cli/opencode-windows-x64-baseline.zip")
  cli_arm64_url="$base/opencode-windows-arm64.zip"
  cli_arm64_sha=$(sum_file "$cli/opencode-windows-arm64.zip")
  desk_x64_hash=$(sha256 "$desktop/opencode-desktop-win-x64.exe" | cut -c1-64)
  desk_x64_url="$base/$desk_x64_hash/opencode-desktop-win-x64.exe"
  desk_x64_sha=$(printf '%s' "$desk_x64_hash" | tr a-f A-F)
  desk_arm64_hash=$(sha256 "$desktop/opencode-desktop-win-arm64.exe" | cut -c1-64)
  desk_arm64_url="$base/$desk_arm64_hash/opencode-desktop-win-arm64.exe"
  desk_arm64_sha=$(printf '%s' "$desk_arm64_hash" | tr a-f A-F)
fi

manifests Anomaly.OpenCode "OpenCode CLI" "The open source AI coding agent for the terminal." opencode \
  "InstallerType: zip" "NestedInstallerType: portable" "NestedInstallerFiles:" \
  "- RelativeFilePath: opencode.exe" "  PortableCommandAlias: opencode" "Commands:" "- opencode" "Installers:" \
  "- Architecture: x64" "  InstallerUrl: $cli_x64_url" "  InstallerSha256: $cli_x64_sha" \
  "- Architecture: arm64" "  InstallerUrl: $cli_arm64_url" "  InstallerSha256: $cli_arm64_sha"

# The display name and uninstall key match what opencode-rune-setup registers for ai.opencode.desktop.
manifests Anomaly.OpenCode.Desktop "OpenCode" "The open source AI coding agent as a desktop app." opencode-desktop \
  "InstallerType: exe" "Scope: user" "InstallerSwitches:" "  Silent: --silent" "  SilentWithProgress: --silent" \
  "UpgradeBehavior: install" "ProductCode: ai.opencode.desktop" \
  "Protocols:" "- opencode" "Installers:" \
  "- Architecture: x64" "  InstallerUrl: $desk_x64_url" "  InstallerSha256: $desk_x64_sha" \
  "- Architecture: arm64" "  InstallerUrl: $desk_arm64_url" "  InstallerSha256: $desk_arm64_sha"
tail -n +1 "$out"/*/*
