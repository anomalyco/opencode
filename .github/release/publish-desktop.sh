#!/usr/bin/env bash
# publish-desktop.sh <macos_arm64_dir> <macos_x64_dir> <windows_dir> <linux_x64_dir> <linux_arm64_dir> [<patches_dir>]:
# Uploads all 20 canonical Rune desktop archives (plus optional stable .AppImage.zsync and verified
# .ocpatch deltas) to write-once digest-qualified R2 keys (opencode.ai/files/bin/$OPENCODE_VERSION/<sha256>/<name>)
# and atomically registers the dual-format desktop update record on opencode.ai/update:
#   - metadata.targets:   20 Rune targets (with verified patches[] merged)
#   - metadata.files:     20 canonical opencode-desktop-* filenames (services/site) + optional .zsync + 20 Rune target-slug aliases
#   - metadata.manifests: desktop.yml, desktop-mac.yml, desktop-linux.yml, desktop-linux-arm64.yml
#                         (served by services/update as latest*.yml for electron-updater transition, zero .blockmap)
#   - metadata.history:   up to K=4 prior Rune desktop releases for ocpatch-v1 delta generation
. "$(dirname "$0")/lib.sh"

macos_arm64=$1 macos_x64=$2 windows=$3 linux_x64=$4 linux_arm64=$5
patches_dir=${6:-}

UPDATE_BASE_URL=${OPENCODE_UPDATE_BASE_URL:-https://opencode.ai/update}
UPDATE_BASE_URL=${UPDATE_BASE_URL%/}
STAGING_PCT=${OPENCODE_STAGING_PERCENTAGE:-100}
[[ "$STAGING_PCT" =~ ^([0-9]|[1-9][0-9]|100)$ ]] || die "Invalid OPENCODE_STAGING_PERCENTAGE: $STAGING_PCT"

if [ -z "${NOTES_URL:-}" ]; then
  if [ "$OPENCODE_CHANNEL" = latest ]; then
    NOTES_URL="https://github.com/${GITHUB_REPOSITORY:-anomalyco/opencode}/releases/tag/v$OPENCODE_VERSION"
  else
    NOTES_URL="https://github.com/${GITHUB_REPOSITORY:-anomalyco/opencode}/commit/${GITHUB_SHA:-dev}"
  fi
fi

# 20 canonical desktop files
mac_arm64_zip="$macos_arm64/opencode-desktop-mac-arm64.zip"
mac_arm64_zst="$macos_arm64/opencode-desktop-mac-arm64.tar.zst"
mac_arm64_dmg="$macos_arm64/opencode-desktop-mac-arm64.dmg"
mac_x64_zip="$macos_x64/opencode-desktop-mac-x64.zip"
mac_x64_zst="$macos_x64/opencode-desktop-mac-x64.tar.zst"
mac_x64_dmg="$macos_x64/opencode-desktop-mac-x64.dmg"

win_x64_zip="$windows/opencode-desktop-win-x64.zip"
win_x64_zst="$windows/opencode-desktop-win-x64.tar.zst"
win_x64_exe="$windows/opencode-desktop-win-x64.exe"
win_arm64_zip="$windows/opencode-desktop-win-arm64.zip"
win_arm64_zst="$windows/opencode-desktop-win-arm64.tar.zst"
win_arm64_exe="$windows/opencode-desktop-win-arm64.exe"

linux_x64_zst="$linux_x64/opencode-desktop-linux-x86_64.tar.zst"
linux_x64_appimage="$linux_x64/opencode-desktop-linux-x86_64.AppImage"
linux_x64_deb="$linux_x64/opencode-desktop-linux-amd64.deb"
linux_x64_rpm="$linux_x64/opencode-desktop-linux-x86_64.rpm"
linux_arm64_zst="$linux_arm64/opencode-desktop-linux-arm64.tar.zst"
linux_arm64_appimage="$linux_arm64/opencode-desktop-linux-arm64.AppImage"
linux_arm64_deb="$linux_arm64/opencode-desktop-linux-arm64.deb"
linux_arm64_rpm="$linux_arm64/opencode-desktop-linux-aarch64.rpm"

all_full=(
  "$mac_arm64_zip" "$mac_arm64_zst" "$mac_arm64_dmg"
  "$mac_x64_zip" "$mac_x64_zst" "$mac_x64_dmg"
  "$win_x64_zip" "$win_x64_zst" "$win_x64_exe"
  "$win_arm64_zip" "$win_arm64_zst" "$win_arm64_exe"
  "$linux_x64_zst" "$linux_x64_appimage" "$linux_x64_deb" "$linux_x64_rpm"
  "$linux_arm64_zst" "$linux_arm64_appimage" "$linux_arm64_deb" "$linux_arm64_rpm"
)

for zsync_file in \
  "$linux_x64/opencode-desktop-linux-x86_64.AppImage.zsync" \
  "$linux_arm64/opencode-desktop-linux-arm64.AppImage.zsync"; do
  if [ -s "$zsync_file" ]; then
    all_full+=("$zsync_file")
  fi
done

# Optional verified ocpatch-v1 delta files
patches_manifest_json='{}'
patch_files=()
if [ -n "$patches_dir" ] && [ -f "$patches_dir/patches-manifest.json" ]; then
  patches_manifest_json=$(cat "$patches_dir/patches-manifest.json")
  while IFS= read -r pfile; do
    pfile=${pfile%$'\r'}
    [ -n "$pfile" ] || continue
    test -s "$patches_dir/$pfile" || die "Missing verified patch file: $patches_dir/$pfile"
    patch_files+=("$patches_dir/$pfile")
  done < <(jq -r '.[] | .[] | .file' "$patches_dir/patches-manifest.json" | sort -u)
fi

# Upload full archives and verified .ocpatch files to write-once digest-qualified R2 keys
uploaded_full=$(upload_files_content_addressed "bin/$OPENCODE_VERSION" "${all_full[@]}")
uploaded_patches='{}'
if [ "${#patch_files[@]}" -gt 0 ]; then
  uploaded_patches=$(upload_files_content_addressed "bin/$OPENCODE_VERSION" "${patch_files[@]}")
fi

# Build all 20 Rune metadata.targets, attaching verified patches[] with content-addressed R2 URLs.
targets=$(jq -n \
  --argjson f "$uploaded_full" \
  --argjson pf "$uploaded_patches" \
  --argjson pm "$patches_manifest_json" '
  def with_patches($target; $entry):
    (($pm[$target] // []) | map({
      from_sha256: .from_sha256,
      from_version: .from_version,
      format: .format,
      url: ($pf[.file].url // error("missing uploaded url for patch " + .file)),
      size: .size,
      sha256: .sha256
    })) as $p
    | if ($p | length) > 0 then $entry + {patches: $p} else $entry end;
  {
    "macos-arm64":          with_patches("macos-arm64";          $f["opencode-desktop-mac-arm64.zip"]),
    "macos-arm64-zst":      with_patches("macos-arm64-zst";      $f["opencode-desktop-mac-arm64.tar.zst"]),
    "macos-arm64-dmg":      $f["opencode-desktop-mac-arm64.dmg"],
    "macos-x64":            with_patches("macos-x64";            $f["opencode-desktop-mac-x64.zip"]),
    "macos-x64-zst":        with_patches("macos-x64-zst";        $f["opencode-desktop-mac-x64.tar.zst"]),
    "macos-x64-dmg":        $f["opencode-desktop-mac-x64.dmg"],
    "windows-x64":          with_patches("windows-x64";          $f["opencode-desktop-win-x64.zip"]),
    "windows-x64-zst":      with_patches("windows-x64-zst";      $f["opencode-desktop-win-x64.tar.zst"]),
    "windows-x64-setup":    $f["opencode-desktop-win-x64.exe"],
    "windows-arm64":        with_patches("windows-arm64";        $f["opencode-desktop-win-arm64.zip"]),
    "windows-arm64-zst":    with_patches("windows-arm64-zst";    $f["opencode-desktop-win-arm64.tar.zst"]),
    "windows-arm64-setup":  $f["opencode-desktop-win-arm64.exe"],
    "linux-x64-zst":        with_patches("linux-x64-zst";        $f["opencode-desktop-linux-x86_64.tar.zst"]),
    "linux-x64-appimage":   with_patches("linux-x64-appimage";   $f["opencode-desktop-linux-x86_64.AppImage"]),
    "linux-x64-deb":        $f["opencode-desktop-linux-amd64.deb"],
    "linux-x64-rpm":        $f["opencode-desktop-linux-x86_64.rpm"],
    "linux-arm64-zst":      with_patches("linux-arm64-zst";      $f["opencode-desktop-linux-arm64.tar.zst"]),
    "linux-arm64-appimage": with_patches("linux-arm64-appimage"; $f["opencode-desktop-linux-arm64.AppImage"]),
    "linux-arm64-deb":      $f["opencode-desktop-linux-arm64.deb"],
    "linux-arm64-rpm":      $f["opencode-desktop-linux-aarch64.rpm"]
  }
')

# Build metadata.files: canonical opencode-desktop-* keys (services/site) + 20 Rune target-slug aliases
# so GET /update/api/<channel>/desktop/opencode/<slug> 302-redirects cleanly for both callers.
files_with_aliases=$(jq -n --argjson f "$uploaded_full" --argjson t "$targets" '
  $f + ($t | with_entries(.value |= {url: .url, sha256: .sha256, size: .size}))
')

# Build electron-updater manifests (keyed as desktop*.yml for services/update, zero .blockmap),
# reading exact content-addressed URLs from the returned $uploaded_full map.
release_date=$(date -u +%Y-%m-%dT%H:%M:%S.000Z)
feed() {
  for file in "$@"; do
    local name url
    name=$(basename "$file")
    url=$(jq -er --arg n "$name" '.[$n].url' <<< "$uploaded_full")
    jq -n --arg url "$url" \
      --arg sha512 "$(openssl dgst -sha512 -binary "$file" | base64 | tr -d '\n')" \
      --argjson size "$(size "$file")" \
      '{url: $url, sha512: $sha512, size: $size}'
  done | jq -s --arg date "$release_date" --arg ch "$OPENCODE_CHANNEL" --argjson pct "$STAGING_PCT" '
    {files: ., releaseDate: $date}
    + (if $ch == "latest" and $pct < 100 then {stagingPercentage: $pct} else {} end)
  '
}

win_feed=("$win_arm64_exe" "$win_x64_exe")
mac_feed=("$mac_arm64_zip" "$mac_arm64_dmg" "$mac_x64_zip" "$mac_x64_dmg")
linux_feed=("$linux_x64_appimage" "$linux_x64_deb" "$linux_x64_rpm")
linux_arm_feed=("$linux_arm64_appimage" "$linux_arm64_deb" "$linux_arm64_rpm")

manifests=$(jq -n \
  --argjson win "$(feed "${win_feed[@]}")" \
  --argjson mac "$(feed "${mac_feed[@]}")" \
  --argjson linux "$(feed "${linux_feed[@]}")" \
  --argjson linux_arm64 "$(feed "${linux_arm_feed[@]}")" \
  '{"desktop.yml": $win, "desktop-mac.yml": $mac, "desktop-linux.yml": $linux, "desktop-linux-arm64.yml": $linux_arm64}')

# Build metadata.history (up to K=4 prior Rune releases with nested .patches stripped).
history='[]'
live=$(mktemp)
trap 'rm -f "$live"' EXIT
if [ "$OPENCODE_CHANNEL" = latest ] || [ "$OPENCODE_CHANNEL" = dev ]; then
  live_status=$(curl -sS --retry 3 --connect-timeout 15 --max-time 30 -w '%{http_code}' \
    "$UPDATE_BASE_URL/api/$OPENCODE_CHANNEL/desktop/opencode" -o "$live" || echo "000")
  if [ "$live_status" = 200 ] && jq -e '(.version | type == "string") and (.metadata.targets | type == "object")' "$live" > /dev/null 2>&1; then
    history=$(jq --arg cur "$OPENCODE_VERSION" '
      ([{version: .version, targets: (.metadata.targets | with_entries(.value |= del(.patches)))}] + (.metadata.history // []))
      | map(select((.version | type == "string") and .version != $cur and (.targets | type == "object")))
      | map(.targets |= with_entries(.value |= del(.patches)))
      | reduce .[] as $item ([]; if any(.[]; .version == $item.version) then . else . + [$item] end)
      | .[0:4]
    ' "$live")
  fi
fi

publish_update desktop opencode "$(jq -n \
  --arg notes_url "$NOTES_URL" \
  --argjson targets "$targets" \
  --argjson files "$files_with_aliases" \
  --argjson manifests "$manifests" \
  --argjson history "$history" \
  '{notes_url: $notes_url, targets: $targets, files: $files, manifests: $manifests, history: $history}')"
