#!/usr/bin/env bash
# publish-office-engine.sh <win_dir> <mac_dir> <linux_dir>:
# Uploads all 6 office-engine archives to opencode.ai/files and atomically publishes
# channel=latest, name=office-engine, distribution=opencode with 6 targets and up to 16 prior
# history entries to opencode.ai/update.
. "$(dirname "$0")/lib.sh"

win_dir=$1 mac_dir=$2 linux_dir=$3

: "${OFFICE_VERSION:?Missing OFFICE_VERSION}"
: "${OFFICE_RELEASE_VERSION:?Missing OFFICE_RELEASE_VERSION}"
: "${LINUX_X64_SHA256:?Missing LINUX_X64_SHA256}"
: "${LINUX_ARM64_SHA256:?Missing LINUX_ARM64_SHA256}"
NOTES_URL=${NOTES_URL:-"https://github.com/${GITHUB_REPOSITORY:-anomalyco/opencode}/commit/${GITHUB_SHA:-dev}"}
INDEX_URL=${OPENCODE_OFFICE_ENGINE_INDEX_URL:-https://opencode.ai/update/api/latest/office-engine/opencode}

check_linux_sha() {
  local arch=$1 name=$2 expected=$3 sums=$4 actual
  [[ "$expected" =~ ^[0-9a-f]{64}$ ]] || die "Invalid office LINUX_${arch}_SHA256 '$expected'."
  actual=$(awk -v f="$name" 'substr($0, 67) == f { print $1 }' "$sums")
  [[ "$actual" =~ ^[0-9a-f]{64}$ ]] || die "Missing SHA256SUMS entry for $name."
  [ "$actual" = "$expected" ] || die "Linux $arch office engine SHA256SUMS '$actual' != '$expected'."
}

win_x64="$win_dir/sign-office-windows/OpenCode-Office-Engine-$OFFICE_VERSION-windows-x64.tar.zst"
win_arm64="$win_dir/sign-office-windows/OpenCode-Office-Engine-$OFFICE_VERSION-windows-arm64.tar.zst"
mac_arm64="$mac_dir/sign-office-macos-arm64/OpenCode-Office-Engine-$OFFICE_VERSION-macos-arm64.zip"
mac_x64="$mac_dir/sign-office-macos-x64/OpenCode-Office-Engine-$OFFICE_VERSION-macos-x64.zip"
linux_x64_name="OpenCode-Office-Engine-$OFFICE_VERSION-linux-x64.tar.zst"
linux_x64="$linux_dir/build-office-linux-x64/$linux_x64_name"
linux_arm64_name="OpenCode-Office-Engine-$OFFICE_VERSION-linux-arm64.tar.zst"
linux_arm64="$linux_dir/build-office-linux-arm64/$linux_arm64_name"

check_linux_sha x64 "$linux_x64_name" "$LINUX_X64_SHA256" "$linux_dir/build-office-linux-x64/SHA256SUMS"
check_linux_sha arm64 "$linux_arm64_name" "$LINUX_ARM64_SHA256" "$linux_dir/build-office-linux-arm64/SHA256SUMS"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

live="$work/live.json"
live_status=$(curl -sS --retry 3 --connect-timeout 15 --max-time 30 -w '%{http_code}' "$INDEX_URL" -o "$live") ||
  die "Could not fetch live office-engine index from $INDEX_URL"
has_live=false
if [ "$live_status" = 200 ]; then
  jq -e 'type == "object" and (.version | type == "string") and (.metadata | type == "object") and (.metadata.targets | type == "object")' "$live" > /dev/null ||
    die "Live office-engine index $INDEX_URL is not valid JSON"
  has_live=true
elif [ "$live_status" != 404 ]; then
  die "Live office-engine index $INDEX_URL answered HTTP $live_status"
fi

if ! dry_run; then
  check_args=(--assert-not-complete --version "$OFFICE_RELEASE_VERSION")
  case "$INDEX_URL" in http://127.0.0.1:*) check_args+=(--index-url "$INDEX_URL") ;; esac
  bash "$release_dir/check-office-engine.sh" "${check_args[@]}"
fi

office_files=$(upload_files_content_addressed "bin/office-engine-$OFFICE_RELEASE_VERSION" \
  "$win_x64" "$win_arm64" "$mac_arm64" "$mac_x64" "$linux_x64" "$linux_arm64")

targets=$(jq -n --arg ver "$OFFICE_VERSION" --argjson f "$office_files" '{
  "windows-x64":   $f["OpenCode-Office-Engine-\($ver)-windows-x64.tar.zst"],
  "windows-arm64": $f["OpenCode-Office-Engine-\($ver)-windows-arm64.tar.zst"],
  "macos-arm64":   $f["OpenCode-Office-Engine-\($ver)-macos-arm64.zip"],
  "macos-x64":     $f["OpenCode-Office-Engine-\($ver)-macos-x64.zip"],
  "linux-x64":     $f["OpenCode-Office-Engine-\($ver)-linux-x64.tar.zst"],
  "linux-arm64":   $f["OpenCode-Office-Engine-\($ver)-linux-arm64.tar.zst"]
}')

history='[]'
revoked='[]'
if [ "$has_live" = true ]; then
  history=$(jq --arg cur "$OFFICE_RELEASE_VERSION" '
    def parse_u32:
      if (type == "string") and test("\\A\\+?[0-9]+\\z") then
        sub("\\A\\+"; "")
        | sub("\\A0+(?=[0-9])"; "")
        | if length <= 10 then
            tonumber | if (. >= 0 and . <= 4294967295) then . else null end
          else null end
      else null end;
    def parse_ver:
      if type != "string" then null
      else
        (gsub("\\A\\s+|\\s+\\z"; "") | split("[.-]"; "")) as $parts
        | if ($parts | length) == 4 then
            ($parts | map(parse_u32)) as $nums
            | if ($nums | all(. != null)) then $nums else null end
          else null end
      end;
    def norm_ver:
      parse_ver | if . == null then null else "\(.[0]).\(.[1]).\(.[2])-\(.[3])" end;
    ($cur | norm_ver) as $ncur
    | ([{version: .version, targets: .metadata.targets}] + (.metadata.history // []))
    | map(select(
        (.version | type == "string")
        and ((.version | norm_ver) as $nv | ($nv != null) and ($nv != $ncur))
        and (.targets | type == "object")
      ))
    | reduce .[] as $item ([]; if any(.[]; (.version | norm_ver) == ($item.version | norm_ver)) then . else . + [$item] end)
    | .[0:16]
  ' "$live")
  revoked=$(jq -e '
    def parse_u32:
      if (type == "string") and test("\\A\\+?[0-9]+\\z") then
        sub("\\A\\+"; "")
        | sub("\\A0+(?=[0-9])"; "")
        | if length <= 10 then
            tonumber | if (. >= 0 and . <= 4294967295) then . else null end
          else null end
      else null end;
    def parse_ver:
      if type != "string" then null
      else
        (gsub("\\A\\s+|\\s+\\z"; "") | split("[.-]"; "")) as $parts
        | if ($parts | length) == 4 then
            ($parts | map(parse_u32)) as $nums
            | if ($nums | all(. != null)) then $nums else null end
          else null end
      end;
    def norm_ver:
      parse_ver | if . == null then null else "\(.[0]).\(.[1]).\(.[2])-\(.[3])" end;
    def valid_rev_slot($obj; $key):
      if ($obj | has($key)) then ($obj[$key] | type == "array") and ($obj[$key] | all(type == "string")) else true end;
    if (valid_rev_slot(.metadata; "revoked_versions")
        and valid_rev_slot(.metadata; "revokedVersions")
        and valid_rev_slot(.; "revoked_versions")
        and valid_rev_slot(.; "revokedVersions")) then
      ((.metadata.revoked_versions // [])
       + (.metadata.revokedVersions // [])
       + (.revoked_versions // [])
       + (.revokedVersions // []))
      | map(norm_ver) | map(select(. != null)) | unique
    else error("malformed revocation list") end
  ' "$live") || die "Live index has malformed revocation metadata"
fi

metadata=$(jq -n \
  --arg notes_url "$NOTES_URL" \
  --argjson targets "$targets" \
  --argjson history "$history" \
  --argjson revoked "$revoked" \
  '{notes_url: $notes_url, targets: $targets, history: $history}
   + (if ($revoked | length) > 0 then {revoked_versions: $revoked} else {} end)')

OPENCODE_CHANNEL=latest
OPENCODE_VERSION=$OFFICE_RELEASE_VERSION
publish_update office-engine opencode "$metadata"
