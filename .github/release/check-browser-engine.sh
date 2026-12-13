#!/usr/bin/env bash
# check-browser-engine.sh: validates the published browser engine index at
# https://opencode.ai/update/api/latest/browser-engine/opencode.
#
# Note: queries the public opencode.ai/update endpoint (channel_rollout.duration_hours on `latest`
# must remain 0 until services/update exposes a rollout-exempt sidecar/active read endpoint).
#
# Revocation parity with crates/browser-pane/src/source.rs:
# - Validates both `revoked_versions` and `revokedVersions` (on metadata and root); fails closed if
#   any present slot is not an array of strings.
# - Normalizes `X.Y.Z.R` and `X.Y.Z-R` equivalently so revoked versions are excluded from active,
#   history, and CEF reuse checks.
. "$(dirname "$0")/lib.sh"

readonly DEFAULT_INDEX_URL="https://opencode.ai/update/api/latest/browser-engine/opencode"
readonly EXPECTED_WIN_TRUST="publisher:Anomaly Innovations, Inc https://anoma.ly/"
readonly EXPECTED_MAC_TRUST="publisher:5NZ4Q7NXJ4"
readonly ENGINE_TARGETS=(windows-x64 windows-arm64 macos-arm64 macos-x64 linux-x64 linux-arm64)
readonly CEF_TARGETS=(windows-x64-cef windows-arm64-cef macos-arm64-cef macos-x64-cef linux-x64-cef linux-arm64-cef)
readonly WRAPPER_TARGETS=(windows-x64-wrapper windows-arm64-wrapper macos-arm64-wrapper macos-x64-wrapper linux-x64-wrapper linux-arm64-wrapper)

for cmd in curl jq sed awk; do
  command -v "$cmd" > /dev/null || die "check-browser-engine.sh needs $cmd."
done

mode=""
version=""
cef_version=""
resolve_target=""
expected_sha256=""
download_to=""
linux_x64_sha256=""
linux_x64_sha256_set=false
linux_arm64_sha256=""
linux_arm64_sha256_set=false
cef_linux_x64_sha256=""
cef_linux_arm64_sha256=""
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
    --resolve-cef-target)
      [ -z "$mode" ] || die "Specify only one mode."
      [ $# -ge 2 ] || die "--resolve-cef-target requires a target (e.g. linux-x64-cef)."
      mode=--resolve-cef-target
      resolve_target=$2
      shift 2
      ;;
    --expected-sha256)
      [ $# -ge 2 ] || die "--expected-sha256 requires a value."
      [[ "$2" =~ ^[0-9a-f]{64}$ ]] || die "Invalid --expected-sha256 '$2' (expected 64 lowercase hex characters)."
      expected_sha256=$2
      shift 2
      ;;
    --download-to)
      [ $# -ge 2 ] || die "--download-to requires a file path."
      download_to=$2
      shift 2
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
    --cef-version)
      [ $# -ge 2 ] || die "--cef-version requires a value."
      cef_version=$2
      shift 2
      ;;
    --linux-x64-sha256 | --linux-sha256)
      [ $# -ge 2 ] || die "$1 requires a value."
      [[ "$2" =~ ^[0-9a-f]{64}$ ]] || die "Invalid $1 '$2' (expected 64 lowercase hex characters)."
      linux_x64_sha256=$2
      linux_x64_sha256_set=true
      shift 2
      ;;
    --linux-arm64-sha256)
      [ $# -ge 2 ] || die "--linux-arm64-sha256 requires a value."
      [[ "$2" =~ ^[0-9a-f]{64}$ ]] || die "Invalid --linux-arm64-sha256 '$2' (expected 64 lowercase hex characters)."
      linux_arm64_sha256=$2
      linux_arm64_sha256_set=true
      shift 2
      ;;
    --cef-linux-x64-sha256)
      [ $# -ge 2 ] || die "--cef-linux-x64-sha256 requires a value."
      if [ -n "$2" ]; then
        [[ "$2" =~ ^[0-9a-f]{64}$ ]] || die "Invalid --cef-linux-x64-sha256 '$2' (expected 64 lowercase hex characters)."
        cef_linux_x64_sha256=$2
      fi
      shift 2
      ;;
    --cef-linux-arm64-sha256)
      [ $# -ge 2 ] || die "--cef-linux-arm64-sha256 requires a value."
      if [ -n "$2" ]; then
        [[ "$2" =~ ^[0-9a-f]{64}$ ]] || die "Invalid --cef-linux-arm64-sha256 '$2' (expected 64 lowercase hex characters)."
        cef_linux_arm64_sha256=$2
      fi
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
        *) die "--index-url only accepts loopback http://127.0.0.1:<port>/... for local fixture tests." ;;
      esac
      shift 2
      ;;
    *) die "Unknown argument: $1" ;;
  esac
done

[ -n "$mode" ] || die "Usage: check-browser-engine.sh --plan-state|--assert-not-complete|--assert-published|--resolve-cef-target <target> ..."
if [ "$mode" = --resolve-cef-target ]; then
  case "$resolve_target" in
    windows-x64-cef | windows-arm64-cef | macos-arm64-cef | macos-x64-cef | linux-x64-cef | linux-arm64-cef) ;;
    *) die "Unsupported --resolve-cef-target '$resolve_target'." ;;
  esac
  [[ "$cef_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "--resolve-cef-target requires --cef-version X.Y.Z (got '$cef_version')."
else
  [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+-[0-9]+$ ]] || die "Invalid engine release version '$version' (expected X.Y.Z-R)."
  if [ -z "$cef_version" ]; then
    cef_version="${version%-*}"
  fi
  [[ "$cef_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "Invalid CEF version '$cef_version' (expected X.Y.Z)."
fi
if [ "$mode" = --assert-published ]; then
  [ "$linux_x64_sha256_set" = true ] || die "--assert-published requires --linux-x64-sha256 <64-hex>."
  [ "$linux_arm64_sha256_set" = true ] || die "--assert-published requires --linux-arm64-sha256 <64-hex>."
  if [ -n "$cef_linux_x64_sha256" ] || [ -n "$cef_linux_arm64_sha256" ]; then
    [ -n "$cef_linux_x64_sha256" ] && [ -n "$cef_linux_arm64_sha256" ] ||
      die "Specify both --cef-linux-x64-sha256 and --cef-linux-arm64-sha256 for split mode."
  fi
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Shared jq library for Rust-exact 4-part numeric version normalization (Version::parse parity)
# and fail-closed revocation parsing across both snake_case and camelCase slots.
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
  def valid_cef($targets; $t; $cef):
    valid_target($targets; $t) and ($targets[$t].url | contains("OpenCode-Browser-CEF-" + $cef + "-"));
  def has_all_cef($targets; $cef):
    valid_cef($targets; "windows-x64-cef"; $cef)
    and valid_cef($targets; "windows-arm64-cef"; $cef)
    and valid_cef($targets; "macos-arm64-cef"; $cef)
    and valid_cef($targets; "macos-x64-cef"; $cef)
    and valid_cef($targets; "linux-x64-cef"; $cef)
    and valid_cef($targets; "linux-arm64-cef"; $cef);
  def has_all_wrapper($targets):
    valid_target($targets; "windows-x64-wrapper")
    and valid_target($targets; "windows-arm64-wrapper")
    and valid_target($targets; "macos-arm64-wrapper")
    and valid_target($targets; "macos-x64-wrapper")
    and valid_target($targets; "linux-x64-wrapper")
    and valid_target($targets; "linux-arm64-wrapper");
  def has_all_combined($targets):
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
    die "Could not fetch browser engine index $index_url."
  if [ "$status" = 404 ] && [ "$allow_404" = true ]; then
    printf ''
    return 0
  fi
  [ "$status" = 200 ] || die "Browser engine index $index_url answered HTTP $status."
  validate_index_json "$out" ||
    die "Browser engine index $index_url is not valid opencode.ai/update JSON or has malformed revocations."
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

find_cef_entry_for() {
  local file=$1 want_cef=$2
  [ -n "$file" ] || return 1
  jq -c --arg cef "$want_cef" "$JQ_REVOCATION_LIB"'
    revoked_set as $rset
    | ($cef | norm_cef) as $ncef
    | if $ncef == null then empty
      else
        ([{version: .version, targets: .metadata.targets}] + (.metadata.history // []))
        | map(select(
            (.version | type == "string")
            and ((.version | ver_cef_prefix) == $ncef)
            and (is_revoked($rset; .version) | not)
            and (.targets | type == "object")
            and has_all_cef(.targets; $cef)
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

check_cef_url_allowlist() {
  local target=$1 cef_ver=$2 url=$3 hash=$4 plat ext expected_name allowed_ca allowed_legacy origin
  plat=${target%-cef}
  case "$plat" in
    macos-*) ext=zip ;;
    *) ext=tar.zst ;;
  esac
  expected_name="OpenCode-Browser-CEF-$cef_ver-$plat.$ext"
  allowed_ca="https://opencode.ai/files/bin/browser-cef-$cef_ver/$hash/$expected_name"
  allowed_legacy="https://opencode.ai/files/bin/browser-cef-$cef_ver/$expected_name"
  if [ "$url" = "$allowed_ca" ] || [ "$url" = "$allowed_legacy" ]; then
    return 0
  fi
  if [[ "$index_url" == http://127.0.0.1:*/* ]]; then
    origin=$(printf '%s' "$index_url" | sed -E 's|^(http://127\.0\.0\.1:[0-9]+).*|\1|')
    if [ "$url" = "$origin/files/bin/browser-cef-$cef_ver/$hash/$expected_name" ] ||
       [ "$url" = "$origin/files/bin/browser-cef-$cef_ver/$expected_name" ]; then
      return 0
    fi
  fi
  die "Unexpected $target URL '$url' (must match allowlisted opencode.ai/files/bin/browser-cef-$cef_ver prefix)."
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
        echo "check-browser-engine: attempt $attempt/$poll_attempts: non-revoked '$version' not yet served (waiting for D1 cache TTL)..." >&2
      else
        die "Browser engine index $index_url returned invalid JSON or malformed revocations."
      fi
    elif [ "$status" = 404 ]; then
      echo "check-browser-engine: attempt $attempt/$poll_attempts: HTTP 404 (waiting for D1 cache TTL)..." >&2
    else
      echo "check-browser-engine: attempt $attempt/$poll_attempts: HTTP $status; retrying..." >&2
    fi
    if [ "$attempt" -lt "$poll_attempts" ]; then
      sleep "$poll_sleep"
    fi
  done
  die "Browser engine index $index_url did not serve non-revoked '$version' after ${poll_attempts} attempts (last HTTP $status)."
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

verify_entry_targets_reachable() {
  local base_url=$1 entry_json=$2
  shift 2
  local target rel_url expected_size resolved headers actual_size
  for target in "$@"; do
    jq -e --arg t "$target" "$JQ_REVOCATION_LIB"' valid_target(.targets; $t)' <<< "$entry_json" > /dev/null ||
      die "Index $base_url entry lacks a valid '$target' target."
    rel_url=$(jq -r --arg t "$target" '.targets[$t].url' <<< "$entry_json")
    expected_size=$(jq -r --arg t "$target" '.targets[$t].size' <<< "$entry_json")
    resolved=$(resolve_url "$base_url" "$rel_url")
    headers="$work/head-$target.txt"
    curl -fsSI --location --retry 3 --connect-timeout 15 --max-time 30 "$resolved" -o "$headers" ||
      die "Target '$target' archive is not reachable at $resolved."
    actual_size=$(tr -d '\r' < "$headers" | awk 'BEGIN{IGNORECASE=1} /^content-length:[[:space:]]*[0-9]+[[:space:]]*$/ {v=$2} END{print v}')
    [ -n "$actual_size" ] || die "Target '$target' at $resolved returned no Content-Length header."
    [ "$actual_size" = "$expected_size" ] ||
      die "Target '$target' at $resolved has Content-Length $actual_size, expected $expected_size."
  done
}

check_source_rs() {
  local file=$1
  [ -f "$file" ] || die "Missing source.rs at $file."
  awk \
    -v expected="$DEFAULT_INDEX_URL" \
    -v win_trust="$EXPECTED_WIN_TRUST" \
    -v mac_trust="$EXPECTED_MAC_TRUST" \
    -v debug_loopback="http://127.0.0.1:47981/index.json" \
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
        if (name == "SOURCE" && rhs == "match option_env!(\"OPENCODE_BROWSER_ENGINE_SOURCE\") {") { cfg = ""; next }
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
          else if ((cfg == "#[cfg(target_os = \"macos\")]" || cfg == "#[cfg(all(target_os = \"macos\", any(target_arch = \"aarch64\", target_arch = \"x86_64\")))]") && val == expected) { has_mac_arm64 = 1; has_mac_x64 = 1 }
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
    ' "$file" || die "$file does not configure the required release engine defaults for all six targets."
}

case "$mode" in
  --plan-state)
    index_file=$(fetch_index true)
    cef_complete=false
    cef_x64=""
    cef_arm64=""
    cef_entry=$(find_cef_entry_for "$index_file" "$cef_version" || true)
    if [ -n "$cef_entry" ]; then
      cef_x64=$(jq -r '.targets["linux-x64-cef"].sha256' <<< "$cef_entry")
      cef_arm64=$(jq -r '.targets["linux-arm64-cef"].sha256' <<< "$cef_entry")
      [[ "$cef_x64" =~ ^[0-9a-f]{64}$ ]] || die "Invalid linux-x64-cef sha256 '$cef_x64' in $index_url."
      [[ "$cef_arm64" =~ ^[0-9a-f]{64}$ ]] || die "Invalid linux-arm64-cef sha256 '$cef_arm64' in $index_url."
      cef_complete=true
    fi

    in_history=false
    matched_entry=$(find_non_revoked_entry "$index_file" "$version" false || true)
    if [ -z "$matched_entry" ]; then
      matched_entry=$(find_non_revoked_entry "$index_file" "$version" true || true)
      [ -z "$matched_entry" ] || in_history=true
    fi

    if [ -n "$matched_entry" ] && jq -e --arg cef "$cef_version" "$JQ_REVOCATION_LIB"' has_all_cef(.targets; $cef) and has_all_wrapper(.targets) and has_all_combined(.targets)' <<< "$matched_entry" > /dev/null; then
      linux_x64_hash=$(jq -r '.targets["linux-x64-wrapper"].sha256' <<< "$matched_entry")
      linux_arm64_hash=$(jq -r '.targets["linux-arm64-wrapper"].sha256' <<< "$matched_entry")
      entry_cef_x64=$(jq -r '.targets["linux-x64-cef"].sha256' <<< "$matched_entry")
      entry_cef_arm64=$(jq -r '.targets["linux-arm64-cef"].sha256' <<< "$matched_entry")
      echo "complete=true"
      echo "in_history=$in_history"
      echo "mode=split"
      echo "cef_complete=true"
      echo "linux_x64_sha256=$linux_x64_hash"
      echo "linux_arm64_sha256=$linux_arm64_hash"
      echo "cef_linux_x64_sha256=$entry_cef_x64"
      echo "cef_linux_arm64_sha256=$entry_cef_arm64"
    elif [ -n "$matched_entry" ] && jq -e "$JQ_REVOCATION_LIB"' has_all_combined(.targets)' <<< "$matched_entry" > /dev/null; then
      linux_x64_hash=$(jq -r '.targets["linux-x64"].sha256' <<< "$matched_entry")
      linux_arm64_hash=$(jq -r '.targets["linux-arm64"].sha256' <<< "$matched_entry")
      echo "complete=true"
      echo "in_history=$in_history"
      echo "mode=legacy"
      echo "cef_complete=$cef_complete"
      echo "linux_x64_sha256=$linux_x64_hash"
      echo "linux_arm64_sha256=$linux_arm64_hash"
      echo "cef_linux_x64_sha256=$cef_x64"
      echo "cef_linux_arm64_sha256=$cef_arm64"
    else
      if version_exists_anywhere "$index_file" "$version"; then
        in_history=true
      fi
      echo "complete=false"
      echo "in_history=$in_history"
      echo "mode=none"
      echo "cef_complete=$cef_complete"
      echo "linux_x64_sha256="
      echo "linux_arm64_sha256="
      echo "cef_linux_x64_sha256=$cef_x64"
      echo "cef_linux_arm64_sha256=$cef_arm64"
    fi
    ;;

  --assert-not-complete)
    index_file=$(fetch_index true)
    if version_exists_anywhere "$index_file" "$version"; then
      die "Browser engine $version already exists in $index_url (live, history, or revoked); bump ENGINE_REVISION to publish a new engine."
    fi
    echo "ok - $index_url does not yet have browser engine $version"
    ;;

  --resolve-cef-target)
    index_file=$(fetch_index false)
    cef_entry=$(find_cef_entry_for "$index_file" "$cef_version" || true)
    [ -n "$cef_entry" ] || die "Live index and history lack non-revoked complete *-cef targets for CEF $cef_version."
    cef_ver_found=$(jq -er '.version' <<< "$cef_entry")
    cef_url=$(jq -er --arg t "$resolve_target" '.targets[$t].url' <<< "$cef_entry")
    cef_sha=$(jq -er --arg t "$resolve_target" '.targets[$t].sha256' <<< "$cef_entry")
    cef_size=$(jq -er --arg t "$resolve_target" '.targets[$t].size' <<< "$cef_entry")
    [[ "$cef_sha" =~ ^[0-9a-f]{64}$ ]] || die "Invalid $resolve_target sha256 '$cef_sha'."
    if [ -n "$expected_sha256" ] && [ "$cef_sha" != "$expected_sha256" ]; then
      die "Existing $resolve_target sha256 '$cef_sha' != planned '$expected_sha256'."
    fi
    check_cef_url_allowlist "$resolve_target" "$cef_version" "$cef_url" "$cef_sha"
    if [ -n "$download_to" ]; then
      dest=$(posix "$download_to")
      mkdir -p "$(dirname "$dest")"
      tmp_dl="$work/cef-download"
      curl -fsSL --retry 3 --connect-timeout 15 --max-time 600 -o "$tmp_dl" "$cef_url" ||
        die "Could not download $resolve_target from $cef_url."
      actual_size=$(size "$tmp_dl")
      [ "$actual_size" = "$cef_size" ] ||
        die "Downloaded $resolve_target size $actual_size != expected $cef_size."
      actual_sha=$(sha256 "$tmp_dl" | cut -c1-64)
      [ "$actual_sha" = "$cef_sha" ] ||
        die "Downloaded $resolve_target sha256 '$actual_sha' != expected '$cef_sha'."
      mv -f "$tmp_dl" "$dest"
    fi
    echo "version=$cef_ver_found"
    echo "url=$cef_url"
    echo "sha256=$cef_sha"
    echo "size=$cef_size"
    ;;

  --assert-published)
    if [ -n "$source_rs" ]; then
      check_source_rs "$source_rs"
    fi
    index_file=$(fetch_index_for_publish)
    entry=$(find_non_revoked_entry "$index_file" "$version" "$allow_history" || true)
    [ -n "$entry" ] || die "Browser engine index $index_url does not serve non-revoked '$version'."

    if [ -n "$cef_linux_x64_sha256" ]; then
      jq -e --arg cef "$cef_version" "$JQ_REVOCATION_LIB"' has_all_cef(.targets; $cef)' <<< "$entry" > /dev/null ||
        die "Browser engine $version lacks valid *-cef targets for CEF $cef_version."
      verify_entry_targets_reachable "$index_url" "$entry" "${CEF_TARGETS[@]}" "${WRAPPER_TARGETS[@]}" "${ENGINE_TARGETS[@]}"
      live_cef_x64=$(jq -r '.targets["linux-x64-cef"].sha256' <<< "$entry")
      [ "$live_cef_x64" = "$cef_linux_x64_sha256" ] ||
        die "Published linux-x64-cef sha256 '$live_cef_x64' does not match Linux x64 app pin '$cef_linux_x64_sha256'."
      live_cef_arm64=$(jq -r '.targets["linux-arm64-cef"].sha256' <<< "$entry")
      [ "$live_cef_arm64" = "$cef_linux_arm64_sha256" ] ||
        die "Published linux-arm64-cef sha256 '$live_cef_arm64' does not match Linux arm64 app pin '$cef_linux_arm64_sha256'."
      live_linux_x64=$(jq -r '.targets["linux-x64-wrapper"].sha256' <<< "$entry")
      [ "$live_linux_x64" = "$linux_x64_sha256" ] ||
        die "Published linux-x64-wrapper sha256 '$live_linux_x64' does not match Linux x64 app pin '$linux_x64_sha256'."
      live_linux_arm64=$(jq -r '.targets["linux-arm64-wrapper"].sha256' <<< "$entry")
      [ "$live_linux_arm64" = "$linux_arm64_sha256" ] ||
        die "Published linux-arm64-wrapper sha256 '$live_linux_arm64' does not match Linux arm64 app pin '$linux_arm64_sha256'."
      echo "ok - atomic dual release verified: $index_url serves non-revoked $version (18 targets + 4 Linux pins matched)"
    else
      verify_entry_targets_reachable "$index_url" "$entry" "${ENGINE_TARGETS[@]}"
      live_linux_x64=$(jq -r '.targets["linux-x64"].sha256' <<< "$entry")
      [ "$live_linux_x64" = "$linux_x64_sha256" ] ||
        die "Published linux-x64 sha256 '$live_linux_x64' does not match Linux x64 app pin '$linux_x64_sha256'."
      live_linux_arm64=$(jq -r '.targets["linux-arm64"].sha256' <<< "$entry")
      [ "$live_linux_arm64" = "$linux_arm64_sha256" ] ||
        die "Published linux-arm64 sha256 '$live_linux_arm64' does not match Linux arm64 app pin '$linux_arm64_sha256'."
      echo "ok - legacy combined release verified: $index_url serves non-revoked $version (${#ENGINE_TARGETS[@]} targets + 2 Linux pins matched)"
    fi
    ;;
esac
