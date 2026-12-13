#!/usr/bin/env bash
# check-office-engine.sh: validates the published office engine index at
# https://opencode.ai/update/api/latest/office-engine/opencode.
#
# Note: queries the public opencode.ai/update endpoint (channel_rollout.duration_hours on `latest`
# must remain 0 until services/update exposes a rollout-exempt sidecar/active read endpoint).
#
# Revocation parity with features/office/src/engine/source.rs:
# - Validates both `revoked_versions` and `revokedVersions` (on metadata and root); fails closed if
#   any present slot is not an array of strings.
# - Normalizes `X.Y.Z.R` and `X.Y.Z-R` equivalently so revoked versions are excluded from active
#   and history checks.
. "$(dirname "$0")/lib.sh"

readonly DEFAULT_INDEX_URL="https://opencode.ai/update/api/latest/office-engine/opencode"
readonly EXPECTED_WIN_TRUST="publisher:Anomaly Innovations, Inc https://anoma.ly/"
readonly EXPECTED_MAC_TRUST="publisher:5NZ4Q7NXJ4"
readonly ENGINE_TARGETS=(windows-x64 windows-arm64 macos-arm64 macos-x64 linux-x64 linux-arm64)

for cmd in curl jq sed awk; do
  command -v "$cmd" > /dev/null || die "check-office-engine.sh needs $cmd."
done

mode=""
version=""
linux_x64_sha256=""
linux_x64_sha256_set=false
linux_arm64_sha256=""
linux_arm64_sha256_set=false
source_rs=""
allow_history=false
index_url="$DEFAULT_INDEX_URL"
poll_attempts="${OPENCODE_ENGINE_POLL_ATTEMPTS:-15}"
poll_sleep="${OPENCODE_ENGINE_POLL_SLEEP:-5}"

while [ $# -gt 0 ]; do
  case "$1" in
    --plan-state | --assert-not-complete | --assert-published)
      [ -z "$mode" ] || die "Specify only one mode."
      mode=$1
      shift
      ;;
    --allow-history)
      allow_history=true
      shift
      ;;
    --version)
      [ $# -ge 2 ] || die "--version requires a value."
      version=$2
      shift 2
      ;;
    --linux-x64-sha256)
      [ $# -ge 2 ] || die "--linux-x64-sha256 requires a value."
      [[ "$2" =~ ^[0-9a-f]{64}$ ]] || die "Invalid --linux-x64-sha256 '$2'."
      linux_x64_sha256=$2
      linux_x64_sha256_set=true
      shift 2
      ;;
    --linux-arm64-sha256)
      [ $# -ge 2 ] || die "--linux-arm64-sha256 requires a value."
      [[ "$2" =~ ^[0-9a-f]{64}$ ]] || die "Invalid --linux-arm64-sha256 '$2'."
      linux_arm64_sha256=$2
      linux_arm64_sha256_set=true
      shift 2
      ;;
    --source-rs)
      [ $# -ge 2 ] || die "--source-rs requires a value."
      source_rs=$2
      shift 2
      ;;
    --index-url)
      [ $# -ge 2 ] || die "--index-url requires a value."
      case "$2" in
        http://127.0.0.1:*/*) index_url=$2 ;;
        *) die "--index-url only accepts loopback http://127.0.0.1:<port>/..." ;;
      esac
      shift 2
      ;;
    *) die "Unknown argument: $1" ;;
  esac
done

[ -n "$mode" ] || die "Usage: check-office-engine.sh --plan-state|--assert-not-complete|--assert-published --version <bo-rev> ..."
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+-[0-9]+$ ]] || die "Invalid office engine release version '$version' (expected X.Y.Z-R)."
if [ "$mode" = --assert-published ]; then
  [ "$linux_x64_sha256_set" = true ] || die "--assert-published requires --linux-x64-sha256 <64-hex>."
  [ "$linux_arm64_sha256_set" = true ] || die "--assert-published requires --linux-arm64-sha256 <64-hex>."
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

readonly JQ_REVOCATION_LIB='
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
    if ($obj | has($key)) then
      ($obj[$key] | type == "array") and ($obj[$key] | all(type == "string"))
    else true end;
  def revoked_set:
    if (valid_rev_slot(.metadata; "revoked_versions")
        and valid_rev_slot(.metadata; "revokedVersions")
        and valid_rev_slot(.; "revoked_versions")
        and valid_rev_slot(.; "revokedVersions")) then
      ((.metadata.revoked_versions // [])
       + (.metadata.revokedVersions // [])
       + (.revoked_versions // [])
       + (.revokedVersions // []))
      | map(norm_ver) | map(select(. != null)) | unique
    else error("malformed revocation list") end;
  def is_revoked($rset; $v):
    ($v | norm_ver) as $nv | ($nv != null) and any($rset[]; . == $nv);
  def valid_target($targets; $t):
    ($targets[$t]) as $e
    | ($e | type == "object")
    and ($e.url | type == "string") and ($e.url | length > 0)
    and ($e.size | type == "number") and ($e.size > 0) and ($e.size == ($e.size | floor))
    and ($e.sha256 | type == "string") and ($e.sha256 | test("^[0-9a-f]{64}$"));
  def has_all_targets($targets):
    valid_target($targets; "windows-x64")
    and valid_target($targets; "windows-arm64")
    and valid_target($targets; "macos-arm64")
    and valid_target($targets; "macos-x64")
    and valid_target($targets; "linux-x64")
    and valid_target($targets; "linux-arm64");
'

validate_index_json() {
  local file=$1
  jq -e "$JQ_REVOCATION_LIB"'
    type == "object"
    and (.version | type == "string")
    and (.metadata | type == "object")
    and (.metadata.targets | type == "object")
    and ((revoked_set | type) == "array")
  ' "$file" > /dev/null
}

fetch_index() {
  local allow_404=$1 out="$work/index.json" status
  status=$(curl -sS --retry 3 --connect-timeout 15 --max-time 30 -w '%{http_code}' "$index_url" -o "$out") ||
    die "Could not fetch office engine index $index_url."
  if [ "$status" = 404 ] && [ "$allow_404" = true ]; then
    printf ''
    return 0
  fi
  [ "$status" = 200 ] || die "Office engine index $index_url answered HTTP $status."
  validate_index_json "$out" ||
    die "Office engine index $index_url is not valid opencode.ai/update JSON or has malformed revocations."
  printf '%s' "$out"
}

find_non_revoked_entry() {
  local file=$1 want_ver=$2 include_history=$3
  [ -n "$file" ] || return 1
  jq -c --arg v "$want_ver" --argjson hist "$include_history" "$JQ_REVOCATION_LIB"'
    revoked_set as $rset
    | ($v | norm_ver) as $wv
    | if $wv == null then empty
      else
        (if $hist then [{version: .version, targets: .metadata.targets}] + (.metadata.history // [])
         else [{version: .version, targets: .metadata.targets}] end)
        | map(select(
            (.version | type == "string")
            and ((.version | norm_ver) == $wv)
            and (is_revoked($rset; .version) | not)
            and (.targets | type == "object")
          ))
        | .[0] // empty
      end
  ' "$file"
}

version_exists_anywhere() {
  local file=$1 want_ver=$2
  [ -n "$file" ] || return 1
  jq -e --arg v "$want_ver" "$JQ_REVOCATION_LIB"'
    revoked_set as $rset
    | ($v | norm_ver) as $wv
    | ($wv != null) and (
        is_revoked($rset; $v)
        or ((.version | norm_ver) == $wv)
        or any((.metadata.history // [])[]; ((.version // "") | norm_ver) == $wv)
      )
  ' "$file" > /dev/null
}

fetch_index_for_publish() {
  local out="$work/index.json" attempt status entry
  for ((attempt = 1; attempt <= poll_attempts; attempt++)); do
    status=$(curl -sS --connect-timeout 15 --max-time 30 -w '%{http_code}' "$index_url" -o "$out") || status="000"
    if [ "$status" = 200 ]; then
      if validate_index_json "$out" 2>/dev/null; then
        entry=$(find_non_revoked_entry "$out" "$version" "$allow_history" || true)
        if [ -n "$entry" ]; then
          printf '%s' "$out"
          return 0
        fi
        echo "check-office-engine: attempt $attempt/$poll_attempts: non-revoked '$version' not yet served (waiting for D1 cache TTL)..." >&2
      else
        die "Office engine index $index_url returned invalid JSON or malformed revocations."
      fi
    elif [ "$status" = 404 ]; then
      echo "check-office-engine: attempt $attempt/$poll_attempts: HTTP 404 (waiting for D1 cache TTL)..." >&2
    else
      echo "check-office-engine: attempt $attempt/$poll_attempts: HTTP $status; retrying..." >&2
    fi
    if [ "$attempt" -lt "$poll_attempts" ]; then
      sleep "$poll_sleep"
    fi
  done
  die "Office engine index $index_url did not serve non-revoked '$version' after ${poll_attempts} attempts (last HTTP $status)."
}

resolve_url() {
  local base=$1 rel=$2 origin dir
  case "$rel" in
    https://* | http://*) printf '%s' "$rel" ;;
    /*)
      origin=$(printf '%s' "$base" | sed -E 's|^([a-zA-Z]+://[^/]+).*|\1|')
      printf '%s%s' "$origin" "$rel"
      ;;
    *)
      dir=${base%/*}
      printf '%s/%s' "$dir" "$rel"
      ;;
  esac
}

check_source_rs() {
  local file=$1
  [ -f "$file" ] || die "Missing source.rs at $file."
  awk \
    -v expected="$DEFAULT_INDEX_URL" \
    -v win_trust="$EXPECTED_WIN_TRUST" \
    -v mac_trust="$EXPECTED_MAC_TRUST" \
    -v debug_loopback="http://127.0.0.1:47982/index.json" \
    '
    BEGIN {
      cfg = ""; release_source = ""; in_target = 0; err = ""
      has_win = 0; has_mac_arm64 = 0; has_mac_x64 = 0; has_linux_x64 = 0; has_linux_arm64 = 0
      has_win_trust = 0; has_mac_arm64_trust = 0; has_mac_x64_trust = 0
      has_t_win_x64 = 0; has_t_win_arm64 = 0; has_t_mac_arm64 = 0; has_t_mac_x64 = 0; has_t_linux_x64 = 0; has_t_linux_arm64 = 0
    }
    {
      line = $0; sub(/\r$/, "", line); gsub(/^[[:space:]]+|[[:space:]]+$/, "", line)
      if (line == "" || line ~ /^\/\//) next
      if (in_target) {
        if (line ~ /"windows-x64"/) has_t_win_x64 = 1
        if (line ~ /"windows-arm64"/) has_t_win_arm64 = 1
        if (line ~ /"macos-arm64"/) has_t_mac_arm64 = 1
        if (line ~ /"macos-x64"/) has_t_mac_x64 = 1
        if (line ~ /"linux-x64"/) has_t_linux_x64 = 1
        if (line ~ /"linux-arm64"/) has_t_linux_arm64 = 1
        if (line ~ /^};$/) in_target = 0
        next
      }
      if (line ~ /^const[[:space:]]+TARGET[[:space:]]*:[[:space:]]*&str[[:space:]]*=/) { in_target = 1; cfg = ""; next }
      if (line ~ /^#\[cfg\(/) { cfg = line; next }
      if (line ~ /^(pub[[:space:]]+)?const[[:space:]]+[A-Z0-9_]*SOURCE[[:space:]]*:[[:space:]]*&str[[:space:]]*=[[:space:]]*/) {
        name = line; sub(/^(pub[[:space:]]+)?const[[:space:]]+/, "", name); sub(/[[:space:]]*:.*/, "", name)
        rhs = line; sub(/^[^=]*=[[:space:]]*/, "", rhs); sub(/[[:space:]]*;[[:space:]]*$/, "", rhs)
        if (name == "SOURCE" && rhs == "match option_env!(\"OPENCODE_OFFICE_ENGINE_SOURCE\") {") { cfg = ""; next }
        if (rhs ~ /^".*"$/) val = substr(rhs, 2, length(rhs) - 2)
        else if (rhs == "RELEASE_SOURCE" && release_source != "") val = release_source
        else { err = err "unsupported SOURCE expression for " name ": " rhs "\n"; cfg = ""; next }
        if (name == "RELEASE_SOURCE") {
          if (val != expected) err = err "RELEASE_SOURCE is \"" val "\", expected \"" expected "\"\n"
          else release_source = val
          cfg = ""; next
        }
        if (val != "" && val != expected) {
          if (!(cfg == "#[cfg(all(windows, debug_assertions))]" && val == debug_loopback)) {
            err = err name " under " (cfg == "" ? "<unconditional>" : cfg) " is \"" val "\", expected \"" expected "\"\n"
          }
        }
        if (name == "DEV_SOURCE") {
          if (cfg == "#[cfg(all(windows, not(debug_assertions)))]" && val == expected) has_win = 1
          else if (cfg == "#[cfg(target_os = \"macos\")]" && val == expected) { has_mac_arm64 = 1; has_mac_x64 = 1 }
          else if (cfg == "#[cfg(all(target_os = \"linux\", target_arch = \"x86_64\"))]" && val == expected) has_linux_x64 = 1
          else if (cfg == "#[cfg(all(target_os = \"linux\", target_arch = \"aarch64\"))]" && val == expected) has_linux_arm64 = 1
        }
        cfg = ""; next
      }
      if (line ~ /^(pub[[:space:]]+)?const[[:space:]]+DEV_TRUST[[:space:]]*:[[:space:]]*&str[[:space:]]*=[[:space:]]*".*";$/) {
        rhs = line; sub(/^[^=]*=[[:space:]]*"/, "", rhs); sub(/";$/, "", rhs)
        if (cfg == "#[cfg(all(windows, not(debug_assertions)))]") {
          if (rhs == win_trust) has_win_trust = 1
          else err = err "windows release DEV_TRUST is \"" rhs "\", expected \"" win_trust "\"\n"
        } else if (cfg == "#[cfg(target_os = \"macos\")]") {
          if (rhs == mac_trust) { has_mac_arm64_trust = 1; has_mac_x64_trust = 1 }
          else err = err "macos DEV_TRUST is \"" rhs "\", expected \"" mac_trust "\"\n"
        }
        cfg = ""; next
      }
      if (line !~ /^#\[/) cfg = ""
    }
    END {
      if (!has_win) err = err "missing windows release DEV_SOURCE == " expected "\n"
      if (!has_mac_arm64) err = err "missing macos arm64 DEV_SOURCE == " expected "\n"
      if (!has_mac_x64) err = err "missing macos x64 DEV_SOURCE == " expected "\n"
      if (!has_linux_x64) err = err "missing linux x86_64 DEV_SOURCE == " expected "\n"
      if (!has_linux_arm64) err = err "missing linux aarch64 DEV_SOURCE == " expected "\n"
      if (!has_win_trust) err = err "missing windows release DEV_TRUST == " win_trust "\n"
      if (!has_mac_arm64_trust) err = err "missing macos arm64 DEV_TRUST == " mac_trust "\n"
      if (!has_mac_x64_trust) err = err "missing macos x64 DEV_TRUST == " mac_trust "\n"
      if (!has_t_win_x64) err = err "TARGET missing windows-x64\n"
      if (!has_t_win_arm64) err = err "TARGET missing windows-arm64\n"
      if (!has_t_mac_arm64) err = err "TARGET missing macos-arm64\n"
      if (!has_t_mac_x64) err = err "TARGET missing macos-x64\n"
      if (!has_t_linux_x64) err = err "TARGET missing linux-x64\n"
      if (!has_t_linux_arm64) err = err "TARGET missing linux-arm64\n"
      if (err != "") { printf "%s", err > "/dev/stderr"; exit 1 }
    }
    ' "$file" || die "$file does not configure the required release office engine defaults for all six targets."
}

case "$mode" in
  --plan-state)
    index_file=$(fetch_index true)
    in_history=false
    matched_entry=$(find_non_revoked_entry "$index_file" "$version" false || true)
    if [ -z "$matched_entry" ]; then
      matched_entry=$(find_non_revoked_entry "$index_file" "$version" true || true)
      [ -z "$matched_entry" ] || in_history=true
    fi
    if [ -n "$matched_entry" ] && jq -e "$JQ_REVOCATION_LIB"' has_all_targets(.targets)' <<< "$matched_entry" > /dev/null; then
      linux_x64_hash=$(jq -r '.targets["linux-x64"].sha256' <<< "$matched_entry")
      linux_arm64_hash=$(jq -r '.targets["linux-arm64"].sha256' <<< "$matched_entry")
      echo "complete=true"
      echo "in_history=$in_history"
      echo "linux_x64_sha256=$linux_x64_hash"
      echo "linux_arm64_sha256=$linux_arm64_hash"
    else
      if version_exists_anywhere "$index_file" "$version"; then
        in_history=true
      fi
      echo "complete=false"
      echo "in_history=$in_history"
      echo "linux_x64_sha256="
      echo "linux_arm64_sha256="
    fi
    ;;

  --assert-not-complete)
    index_file=$(fetch_index true)
    if version_exists_anywhere "$index_file" "$version"; then
      die "Office engine $version already exists in $index_url (live or history); bump OFFICE_ENGINE_REVISION to publish a new engine."
    fi
    echo "ok - $index_url does not yet have office engine $version"
    ;;

  --assert-published)
    if [ -n "$source_rs" ]; then
      check_source_rs "$source_rs"
    fi
    index_file=$(fetch_index_for_publish)
    entry=$(find_non_revoked_entry "$index_file" "$version" "$allow_history" || true)
    [ -n "$entry" ] || die "Office engine index $index_url does not serve non-revoked '$version'."
    for target in "${ENGINE_TARGETS[@]}"; do
      jq -e --arg t "$target" "$JQ_REVOCATION_LIB"' valid_target(.targets; $t)' <<< "$entry" > /dev/null ||
        die "Office engine $version lacks a valid '$target' target."
      rel_url=$(jq -r --arg t "$target" '.targets[$t].url' <<< "$entry")
      expected_size=$(jq -r --arg t "$target" '.targets[$t].size' <<< "$entry")
      resolved=$(resolve_url "$index_url" "$rel_url")
      headers="$work/head-$target.txt"
      curl -fsSI --location --retry 3 --connect-timeout 15 --max-time 30 "$resolved" -o "$headers" ||
        die "Target '$target' archive is not reachable at $resolved."
      actual_size=$(tr -d '\r' < "$headers" | awk 'BEGIN{IGNORECASE=1} /^content-length:[[:space:]]*[0-9]+[[:space:]]*$/ {v=$2} END{print v}')
      [ -n "$actual_size" ] || die "Target '$target' at $resolved returned no Content-Length header."
      [ "$actual_size" = "$expected_size" ] ||
        die "Target '$target' at $resolved has Content-Length $actual_size, expected $expected_size."
    done
    live_linux_x64=$(jq -r '.targets["linux-x64"].sha256' <<< "$entry")
    [ "$live_linux_x64" = "$linux_x64_sha256" ] ||
      die "Published office linux-x64 sha256 '$live_linux_x64' does not match pin '$linux_x64_sha256'."
    live_linux_arm64=$(jq -r '.targets["linux-arm64"].sha256' <<< "$entry")
    [ "$live_linux_arm64" = "$linux_arm64_sha256" ] ||
      die "Published office linux-arm64 sha256 '$live_linux_arm64' does not match pin '$linux_arm64_sha256'."
    echo "ok - $index_url serves non-revoked $version (${#ENGINE_TARGETS[@]} targets verified, linux-x64 and linux-arm64 sha256 matched)"
    ;;
esac
