#!/usr/bin/env bash
# publish-browser-engine.sh <win_dir> <mac_dir> <linux_dir> [<cef_win_dir> <cef_mac_dir> <cef_linux_dir>]:
# Uploads browser-engine wrapper + combined (and optional CEF runtime) archives to opencode.ai/files
# and atomically publishes channel=latest, name=browser-engine, distribution=opencode with all 18
# targets and up to 16 prior history entries to opencode.ai/update.
. "$(dirname "$0")/lib.sh"

win_dir=$1 mac_dir=$2 linux_dir=$3
cef_win_dir=${4:-} cef_mac_dir=${5:-} cef_linux_dir=${6:-}

: "${CEF_VERSION:?Missing CEF_VERSION}"
: "${ENGINE_VERSION:?Missing ENGINE_VERSION}"
: "${ENGINE_RELEASE_VERSION:?Missing ENGINE_RELEASE_VERSION}"
: "${BUILD_CEF:?Missing BUILD_CEF}"
: "${LINUX_X64_SHA256:?Missing LINUX_X64_SHA256}"
: "${LINUX_ARM64_SHA256:?Missing LINUX_ARM64_SHA256}"
: "${LINUX_X64_COMBINED_SHA256:?Missing LINUX_X64_COMBINED_SHA256}"
: "${LINUX_ARM64_COMBINED_SHA256:?Missing LINUX_ARM64_COMBINED_SHA256}"
: "${CEF_LINUX_X64_SHA256:?Missing CEF_LINUX_X64_SHA256}"
: "${CEF_LINUX_ARM64_SHA256:?Missing CEF_LINUX_ARM64_SHA256}"
NOTES_URL=${NOTES_URL:-"https://github.com/${GITHUB_REPOSITORY:-anomalyco/opencode}/commit/${GITHUB_SHA:-dev}"}
INDEX_URL=${OPENCODE_BROWSER_ENGINE_INDEX_URL:-https://opencode.ai/update/api/latest/browser-engine/opencode}

check_linux_sha() {
  local label=$1 name=$2 expected=$3 sums=$4 actual
  [[ "$expected" =~ ^[0-9a-f]{64}$ ]] || die "Invalid $label '$expected'."
  actual=$(awk -v f="$name" 'substr($0, 67) == f { print $1 }' "$sums")
  [ "$actual" = "$expected" ] || die "$label SHA256SUMS '$actual' differs from '$expected'."
}

win_x64_wrap="$win_dir/sign-engine-windows/OpenCode-Browser-Engine-Wrapper-$ENGINE_VERSION-windows-x64.tar.zst"
win_arm64_wrap="$win_dir/sign-engine-windows/OpenCode-Browser-Engine-Wrapper-$ENGINE_VERSION-windows-arm64.tar.zst"
win_x64="$win_dir/sign-engine-windows/OpenCode-Browser-Engine-$ENGINE_VERSION-windows-x64.tar.zst"
win_arm64="$win_dir/sign-engine-windows/OpenCode-Browser-Engine-$ENGINE_VERSION-windows-arm64.tar.zst"
mac_arm64_wrap="$mac_dir/sign-engine-macos-arm64/OpenCode-Browser-Engine-Wrapper-$ENGINE_VERSION-macos-arm64.zip"
mac_x64_wrap="$mac_dir/sign-engine-macos-x64/OpenCode-Browser-Engine-Wrapper-$ENGINE_VERSION-macos-x64.zip"
mac_arm64="$mac_dir/sign-engine-macos-arm64/OpenCode-Browser-Engine-$ENGINE_VERSION-macos-arm64.zip"
mac_x64="$mac_dir/sign-engine-macos-x64/OpenCode-Browser-Engine-$ENGINE_VERSION-macos-x64.zip"
linux_x64_wrap_name="OpenCode-Browser-Engine-Wrapper-$ENGINE_VERSION-linux-x64.tar.zst"
linux_x64_wrap="$linux_dir/build-engine-linux-x64/$linux_x64_wrap_name"
linux_arm64_wrap_name="OpenCode-Browser-Engine-Wrapper-$ENGINE_VERSION-linux-arm64.tar.zst"
linux_arm64_wrap="$linux_dir/build-engine-linux-arm64/$linux_arm64_wrap_name"
linux_x64_name="OpenCode-Browser-Engine-$ENGINE_VERSION-linux-x64.tar.zst"
linux_x64="$linux_dir/build-engine-linux-x64/$linux_x64_name"
linux_arm64_name="OpenCode-Browser-Engine-$ENGINE_VERSION-linux-arm64.tar.zst"
linux_arm64="$linux_dir/build-engine-linux-arm64/$linux_arm64_name"

check_linux_sha LINUX_X64_SHA256 "$linux_x64_wrap_name" "$LINUX_X64_SHA256" "$linux_dir/build-engine-linux-x64/SHA256SUMS"
check_linux_sha LINUX_ARM64_SHA256 "$linux_arm64_wrap_name" "$LINUX_ARM64_SHA256" "$linux_dir/build-engine-linux-arm64/SHA256SUMS"
check_linux_sha LINUX_X64_COMBINED_SHA256 "$linux_x64_name" "$LINUX_X64_COMBINED_SHA256" "$linux_dir/build-engine-linux-x64/SHA256SUMS"
check_linux_sha LINUX_ARM64_COMBINED_SHA256 "$linux_arm64_name" "$LINUX_ARM64_COMBINED_SHA256" "$linux_dir/build-engine-linux-arm64/SHA256SUMS"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

live="$work/live.json"
live_status=$(curl -sS --retry 3 --connect-timeout 15 --max-time 30 -w '%{http_code}' "$INDEX_URL" -o "$live") ||
  die "Could not fetch live browser-engine index from $INDEX_URL"
has_live=false
if [ "$live_status" = 200 ]; then
  jq -e 'type == "object" and (.version | type == "string") and (.metadata | type == "object") and (.metadata.targets | type == "object")' "$live" > /dev/null ||
    die "Live browser-engine index $INDEX_URL is not valid JSON"
  has_live=true
elif [ "$live_status" != 404 ]; then
  die "Live browser-engine index $INDEX_URL answered HTTP $live_status"
fi

if ! dry_run; then
  check_args=(--assert-not-complete --version "$ENGINE_RELEASE_VERSION" --cef-version "$CEF_VERSION")
  case "$INDEX_URL" in http://127.0.0.1:*) check_args+=(--index-url "$INDEX_URL") ;; esac
  bash "$release_dir/check-browser-engine.sh" "${check_args[@]}"
fi

if [ "$BUILD_CEF" = true ]; then
  cef_win_x64="$cef_win_dir/sign-cef-windows/OpenCode-Browser-CEF-$CEF_VERSION-windows-x64.tar.zst"
  cef_win_arm64="$cef_win_dir/sign-cef-windows/OpenCode-Browser-CEF-$CEF_VERSION-windows-arm64.tar.zst"
  cef_mac_arm64="$cef_mac_dir/sign-cef-macos-arm64/OpenCode-Browser-CEF-$CEF_VERSION-macos-arm64.zip"
  cef_mac_x64="$cef_mac_dir/sign-cef-macos-x64/OpenCode-Browser-CEF-$CEF_VERSION-macos-x64.zip"
  cef_linux_x64_name="OpenCode-Browser-CEF-$CEF_VERSION-linux-x64.tar.zst"
  cef_linux_x64="$cef_linux_dir/build-cef-linux-x64/$cef_linux_x64_name"
  cef_linux_arm64_name="OpenCode-Browser-CEF-$CEF_VERSION-linux-arm64.tar.zst"
  cef_linux_arm64="$cef_linux_dir/build-cef-linux-arm64/$cef_linux_arm64_name"
  check_linux_sha CEF_LINUX_X64_SHA256 "$cef_linux_x64_name" "$CEF_LINUX_X64_SHA256" "$cef_linux_dir/build-cef-linux-x64/SHA256SUMS"
  check_linux_sha CEF_LINUX_ARM64_SHA256 "$cef_linux_arm64_name" "$CEF_LINUX_ARM64_SHA256" "$cef_linux_dir/build-cef-linux-arm64/SHA256SUMS"
  cef_files=$(upload_files_content_addressed "bin/browser-cef-$CEF_VERSION" \
    "$cef_win_x64" "$cef_win_arm64" "$cef_mac_arm64" "$cef_mac_x64" "$cef_linux_x64" "$cef_linux_arm64")
  cef_targets=$(jq -n --arg ver "$CEF_VERSION" --argjson f "$cef_files" '{
    "windows-x64-cef":   $f["OpenCode-Browser-CEF-\($ver)-windows-x64.tar.zst"],
    "windows-arm64-cef": $f["OpenCode-Browser-CEF-\($ver)-windows-arm64.tar.zst"],
    "macos-arm64-cef":   $f["OpenCode-Browser-CEF-\($ver)-macos-arm64.zip"],
    "macos-x64-cef":     $f["OpenCode-Browser-CEF-\($ver)-macos-x64.zip"],
    "linux-x64-cef":     $f["OpenCode-Browser-CEF-\($ver)-linux-x64.tar.zst"],
    "linux-arm64-cef":   $f["OpenCode-Browser-CEF-\($ver)-linux-arm64.tar.zst"]
  }')
else
  [ "$has_live" = true ] || die "BUILD_CEF=false requires an existing browser-engine index with *-cef targets."
  cef_entry=$(jq -c --arg cef "$CEF_VERSION" '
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
    def ver_cef_prefix:
      parse_ver | if . == null then null else "\(.[0]).\(.[1]).\(.[2])" end;
    def norm_cef:
      if type != "string" then null
      else
        (gsub("\\A\\s+|\\s+\\z"; "") | split(".")) as $parts
        | if ($parts | length) == 3 then
            ($parts | map(parse_u32)) as $nums
            | if ($nums | all(. != null)) then "\($nums[0]).\($nums[1]).\($nums[2])" else null end
          else null end
      end;
    def valid_rev_slot($obj; $key):
      if ($obj | has($key)) then ($obj[$key] | type == "array") and ($obj[$key] | all(type == "string")) else true end;
    def valid_cef($targets; $t; $cef):
      ($targets[$t]) as $e
      | ($e | type == "object")
      and ($e.url | type == "string") and ($e.url | contains("OpenCode-Browser-CEF-" + $cef + "-"))
      and ($e.size | type == "number") and ($e.size > 0) and ($e.size == ($e.size | floor))
      and ($e.sha256 | type == "string") and ($e.sha256 | test("^[0-9a-f]{64}$"));
    if (valid_rev_slot(.metadata; "revoked_versions")
        and valid_rev_slot(.metadata; "revokedVersions")
        and valid_rev_slot(.; "revoked_versions")
        and valid_rev_slot(.; "revokedVersions")) | not then
      error("malformed revocation list")
    else
      ((.metadata.revoked_versions // []) + (.metadata.revokedVersions // []) + (.revoked_versions // []) + (.revokedVersions // []) | map(norm_ver) | map(select(. != null)) | unique) as $revoked
      | ($cef | norm_cef) as $ncef
      | if $ncef == null then empty
        else
          ([{version: .version, targets: .metadata.targets}] + (.metadata.history // []))
          | map(select(
              (.version | type == "string")
              and ((.version | ver_cef_prefix) == $ncef)
              and (((.version | norm_ver) as $v | ($v != null) and any($revoked[]; . == $v)) | not)
              and (.targets | type == "object")
              and valid_cef(.targets; "windows-x64-cef"; $cef)
              and valid_cef(.targets; "windows-arm64-cef"; $cef)
              and valid_cef(.targets; "macos-arm64-cef"; $cef)
              and valid_cef(.targets; "macos-x64-cef"; $cef)
              and valid_cef(.targets; "linux-x64-cef"; $cef)
              and valid_cef(.targets; "linux-arm64-cef"; $cef)
            ))
          | .[0] // empty
        end
    end
  ' "$live") || die "Live index has malformed revocation metadata."
  [ -n "$cef_entry" ] || die "Neither active release nor metadata.history carries valid *-cef targets for CEF $CEF_VERSION."
  live_cef_x64=$(jq -er '.targets["linux-x64-cef"].sha256' <<< "$cef_entry")
  live_cef_arm64=$(jq -er '.targets["linux-arm64-cef"].sha256' <<< "$cef_entry")
  [ "$live_cef_x64" = "$CEF_LINUX_X64_SHA256" ] || die "Existing linux-x64-cef sha256 '$live_cef_x64' != planned '$CEF_LINUX_X64_SHA256'."
  [ "$live_cef_arm64" = "$CEF_LINUX_ARM64_SHA256" ] || die "Existing linux-arm64-cef sha256 '$live_cef_arm64' != planned '$CEF_LINUX_ARM64_SHA256'."
  cef_targets=$(jq '{
    "windows-x64-cef":   .targets["windows-x64-cef"],
    "windows-arm64-cef": .targets["windows-arm64-cef"],
    "macos-arm64-cef":   .targets["macos-arm64-cef"],
    "macos-x64-cef":     .targets["macos-x64-cef"],
    "linux-x64-cef":     .targets["linux-x64-cef"],
    "linux-arm64-cef":   .targets["linux-arm64-cef"]
  }' <<< "$cef_entry")
fi

engine_files=$(upload_files_content_addressed "bin/browser-engine-$ENGINE_RELEASE_VERSION" \
  "$win_x64_wrap" "$win_arm64_wrap" "$mac_arm64_wrap" "$mac_x64_wrap" "$linux_x64_wrap" "$linux_arm64_wrap" \
  "$win_x64" "$win_arm64" "$mac_arm64" "$mac_x64" "$linux_x64" "$linux_arm64")

targets=$(jq -n --arg ver "$ENGINE_VERSION" --argjson cef "$cef_targets" --argjson f "$engine_files" '
  $cef + {
    "windows-x64-wrapper":   $f["OpenCode-Browser-Engine-Wrapper-\($ver)-windows-x64.tar.zst"],
    "windows-arm64-wrapper": $f["OpenCode-Browser-Engine-Wrapper-\($ver)-windows-arm64.tar.zst"],
    "macos-arm64-wrapper":   $f["OpenCode-Browser-Engine-Wrapper-\($ver)-macos-arm64.zip"],
    "macos-x64-wrapper":     $f["OpenCode-Browser-Engine-Wrapper-\($ver)-macos-x64.zip"],
    "linux-x64-wrapper":     $f["OpenCode-Browser-Engine-Wrapper-\($ver)-linux-x64.tar.zst"],
    "linux-arm64-wrapper":   $f["OpenCode-Browser-Engine-Wrapper-\($ver)-linux-arm64.tar.zst"],
    "windows-x64":           $f["OpenCode-Browser-Engine-\($ver)-windows-x64.tar.zst"],
    "windows-arm64":         $f["OpenCode-Browser-Engine-\($ver)-windows-arm64.tar.zst"],
    "macos-arm64":           $f["OpenCode-Browser-Engine-\($ver)-macos-arm64.zip"],
    "macos-x64":             $f["OpenCode-Browser-Engine-\($ver)-macos-x64.zip"],
    "linux-x64":             $f["OpenCode-Browser-Engine-\($ver)-linux-x64.tar.zst"],
    "linux-arm64":           $f["OpenCode-Browser-Engine-\($ver)-linux-arm64.tar.zst"]
  }
')

history='[]'
revoked='[]'
if [ "$has_live" = true ]; then
  history=$(jq --arg cur "$ENGINE_RELEASE_VERSION" '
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
OPENCODE_VERSION=$ENGINE_RELEASE_VERSION
publish_update browser-engine opencode "$metadata"
