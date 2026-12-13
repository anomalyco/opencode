#!/usr/bin/env bash
# engine-feed.sh: plans, resolves CEF, and publishes channel-scoped sidecar engine manifests on opencode.ai/update.
#   engine-feed.sh --plan <browser|office>
#   engine-feed.sh --plan-all
#   engine-feed.sh --resolve-cef <platform>-cef --cef-version <X.Y.Z> [--download <dest>]
#   engine-feed.sh --publish <browser|office> <artifacts-dir>
#   engine-feed.sh --revoke <browser|office> <version> [version...]
. "$(dirname "$0")/lib.sh"

case "${OPENCODE_CHANNEL:-dev}" in
  latest) readonly ENGINE_CHANNEL="latest" ;;
  dev|pr) readonly ENGINE_CHANNEL="dev" ;;
  *) die "Unsupported sidecar engine channel '${OPENCODE_CHANNEL:-}'" ;;
esac
readonly BROWSER_INDEX_URL="${OPENCODE_BROWSER_ENGINE_INDEX_URL:-https://opencode.ai/update/api/${ENGINE_CHANNEL}/browser-engine/opencode}"
readonly OFFICE_INDEX_URL="${OPENCODE_OFFICE_ENGINE_INDEX_URL:-https://opencode.ai/update/api/${ENGINE_CHANNEL}/office-engine/opencode}"
readonly CHANNEL_INDEX_URL="${OPENCODE_CHANNEL_INDEX_URL:-https://opencode.ai/update/api/${ENGINE_CHANNEL}}"
readonly ARCH_TARGETS=(windows-x64 windows-arm64 macos-arm64 macos-x64 linux-x64 linux-arm64)
readonly ARCH_JSON=$(printf '%s\n' "${ARCH_TARGETS[@]}" | jq -R . | jq -cs .)
# services/update caches D1 lookups per Worker isolate for 60s (readTtl = 60_000). Wait 65s under the per-channel
# lock before mutating reads and before post-write verification so serialized writes never observe stale cache rows.
readonly FEED_CACHE_WAIT=${OPENCODE_FEED_CACHE_WAIT:-65}
[[ "$FEED_CACHE_WAIT" =~ ^[0-9]+$ ]] || die "Invalid OPENCODE_FEED_CACHE_WAIT: $FEED_CACHE_WAIT"

# Shared jq library mirroring Rust Version::parse (trim, split '.'/'-', u32 with '+'/leading zeros),
# collect_revoked_versions fail-closed validation, and reusable CEF / completeness queries.
readonly JQ_VER_LIB='
  def arch_keys: '"$ARCH_JSON"';
  def cef_keys: [arch_keys[] | "\(.)-cef"];
  def wrapper_keys: [arch_keys[] | "\(.)-wrapper"];
  def parse_u32:
    if type != "string" or (test("^\\+?[0-9]+$") | not) then null
    else sub("^\\+"; "") | sub("^0+"; "") | (if . == "" then "0" else . end)
      | if length > 10 then null else tonumber | if . <= 4294967295 then . else null end end end;
  def trim_ws: gsub("^\\p{White_Space}+|\\p{White_Space}+$"; "");
  def parse_ver:
    if type != "string" then null
    else trim_ws | split("[.-]"; "")
      | if length != 4 then null else map(parse_u32) | if any(. == null) then null else . end end end;
  def norm_ver: parse_ver | if . == null then null else "\(.[0]).\(.[1]).\(.[2])-\(.[3])" end;
  def ver_prefix: parse_ver | if . == null then null else "\(.[0]).\(.[1]).\(.[2])" end;
  def norm_cef:
    if type != "string" then null
    else trim_ws | split(".")
      | if length != 3 then null else map(parse_u32) | if any(. == null) then null else "\(.[0]).\(.[1]).\(.[2])" end end end;
  def slot_ok($obj; $k): ($obj | has($k) | not) or (($obj[$k] | type == "array") and ($obj[$k] | all(type == "string")));
  def valid_rev_slots:
    slot_ok(.metadata; "revoked_versions") and slot_ok(.metadata; "revokedVersions")
    and slot_ok(.; "revoked_versions") and slot_ok(.; "revokedVersions");
  def valid_envelope:
    type == "object" and (.version | type == "string") and (.metadata | type == "object")
    and (.metadata.targets | type == "object") and valid_rev_slots;
  def revoked_raw:
    [(.metadata.revoked_versions // []), (.metadata.revokedVersions // []), (.revoked_versions // []), (.revokedVersions // [])] | add;
  def revoked_norm: [revoked_raw[] | norm_ver | select(. != null)] | unique;
  def is_revoked($raw; $rraw; $rnorm):
    ($rraw | index($raw) != null) or (($raw | norm_ver) as $nv | $nv != null and ($rnorm | index($nv) != null));
  def valid_target($targets; $k):
    ($targets | type == "object") and ($targets[$k] | type == "object")
    and ($targets[$k].url | type == "string") and ($targets[$k].url | test("^(https://|http://127\\.0\\.0\\.1:)"))
    and ($targets[$k].size | type == "number") and ($targets[$k].size > 0) and ($targets[$k].size == ($targets[$k].size | floor))
    and ($targets[$k].sha256 | type == "string") and ($targets[$k].sha256 | test("^[0-9a-f]{64}$"));
  def valid_cef_targets($targets; $cef):
    all(cef_keys[]; valid_target($targets; .) and ($targets[.].url | contains("OpenCode-Browser-CEF-\($cef)-")));
  def entries:
    [{version: .version, targets: .metadata.targets}]
    + ((.metadata.history // []) | if type == "array" then map(select(type == "object" and (.version | type == "string") and (.targets | type == "object"))) else [] end);
  def live_entries:
    revoked_raw as $rraw | revoked_norm as $rnorm | [entries[] | select(is_revoked(.version; $rraw; $rnorm) | not)];
  def select_cef_entry($cef):
    ($cef | norm_cef) as $cn
    | [live_entries[] | select((.version | ver_prefix) == $cn and valid_cef_targets(.targets; $cef))] | first;
  def browser_complete($want; $cef):
    ($want | norm_ver) as $wn
    | live_entries | any(.targets as $t | (.version | norm_ver) == $wn and valid_cef_targets($t; $cef)
        and all(wrapper_keys[]; valid_target($t; .)) and all(arch_keys[]; valid_target($t; .)));
  def office_complete($want):
    ($want | norm_ver) as $wn
    | live_entries | any(.targets as $t | (.version | norm_ver) == $wn and all(arch_keys[]; valid_target($t; .)));
  def browser_promotable($e):
    ($e.version | ver_prefix) as $cef
    | $cef != null
      and ((valid_cef_targets($e.targets; $cef) and all(wrapper_keys[]; valid_target($e.targets; .)))
           or all(arch_keys[]; valid_target($e.targets; .)));
  def office_promotable($e):
    all(arch_keys[]; valid_target($e.targets; .));
'

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Retries transient network errors, HTTP 429, and HTTP 5xx (e.g. services/update D1 overload 503).
fetch_index() {
  local url=$1 out=$2 attempt status rc delay
  for attempt in 1 2 3; do
    rc=0
    status=$(curl -sS --connect-timeout 15 --max-time 30 -w '%{http_code}' "$url" -o "$out") || rc=$?
    if [ "$rc" = 0 ] && { [ "$status" = 200 ] || [ "$status" = 404 ]; }; then
      printf '%s' "$status"
      return 0
    fi
    if [ "$rc" = 0 ] && [ "$status" -ge 400 ] && [ "$status" -lt 500 ] && [ "$status" != 429 ]; then
      printf '%s' "$status"
      return 0
    fi
    echo "::warning::Engine index fetch attempt $attempt failed ($url: rc=$rc status=${status:-none})" >&2
    if [ "$attempt" = 3 ]; then
      [ "$rc" = 0 ] || die "Could not fetch engine index $url"
      printf '%s' "$status"
      return 0
    fi
    delay=${OPENCODE_FEED_RETRY_DELAY:-$((attempt * 2))}
    [ "$delay" = 0 ] || sleep "$delay"
  done
}

check_not_revoked() {
  local kind=$1 want=$2 idx=$3
  if jq -e --arg want "$want" "$JQ_VER_LIB"'revoked_raw as $rraw | revoked_norm as $rnorm | is_revoked($want; $rraw; $rnorm)' "$idx" > /dev/null; then
    die "Requested $kind engine version $want is revoked in revoked_versions; bump the engine revision before building or publishing."
  fi
}

wait_feed_cache() {
  local reason=$1
  if dry_run || [ "$FEED_CACHE_WAIT" -eq 0 ]; then return 0; fi
  echo "Waiting ${FEED_CACHE_WAIT}s for update-service read cache to expire ($reason)..." >&2
  sleep "$FEED_CACHE_WAIT"
}

# Ensures a fetched manifest is the authoritative active row for (ENGINE_CHANNEL, artifact_name, opencode) rather than
# a rollout fallback (active=false) or mismatched coordinate.
assert_authoritative_envelope() {
  local artifact_name=$1 url=$2 idx=$3 coords
  jq -e "$JQ_VER_LIB valid_envelope" "$idx" > /dev/null || die "Invalid live index JSON from $url"
  if ! jq -e --arg ch "$ENGINE_CHANNEL" --arg name "$artifact_name" \
      '.channel == $ch and .name == $name and .distribution == "opencode"' "$idx" > /dev/null; then
    coords=$(jq -r '[(.channel // "null"), (.name // "null"), (.distribution // "null")] | join("/")' "$idx")
    die "Live $artifact_name feed ($url) returned mismatched coordinates ($coords); expected $ENGINE_CHANNEL/$artifact_name/opencode."
  fi
  if jq -e '.active == false' "$idx" > /dev/null; then
    die "Live $artifact_name feed ($url) returned an inactive rollout fallback (active=false, version=$(jq -r '.version' "$idx")) on channel '$ENGINE_CHANNEL'. Set the '$ENGINE_CHANNEL' rollout duration to 0 hours in https://opencode.ai/update/admin, wait 60s for the isolate cache to expire, and retry so stale rollout history cannot overwrite the active row."
  fi
  jq -e '.active == true' "$idx" > /dev/null ||
    die "Live $artifact_name feed ($url) is missing authoritative active=true state; refusing to mutate manifest."
}

# Fails closed if the channel listing reveals an active staged rollout (any returned artifact with active=false).
assert_channel_not_rolling_out() {
  local target_url=$1 ch_idx="$work/channel.json" ch_status
  # Stay offline during loopback tests unless OPENCODE_CHANNEL_INDEX_URL is explicitly supplied.
  if [[ "$target_url" == http://127.0.0.1:* ]] && [ -z "${OPENCODE_CHANNEL_INDEX_URL:-}" ]; then
    return 0
  fi
  ch_status=$(fetch_index "$CHANNEL_INDEX_URL" "$ch_idx")
  if [ "$ch_status" = 404 ]; then return 0; fi
  [ "$ch_status" = 200 ] || die "Channel rollout check failed ($CHANNEL_INDEX_URL returned HTTP $ch_status)"
  if jq -e '(.artifacts // []) | any(.active == false)' "$ch_idx" > /dev/null; then
    die "Channel '$ENGINE_CHANNEL' has an active staged rollout ($CHANNEL_INDEX_URL returned an inactive fallback row). Set rollout duration to 0 hours in https://opencode.ai/update/admin, wait 60s for the isolate cache to expire, and retry."
  fi
}

# Confirms after cache expiry that the live feed serves the expected active version and retains every expected revocation.
# Distinguishes a committed-but-rollout-hidden write (HTTP 404 or active=false after HTTP 2xx /api/publish) from a failed
# write or content mismatch: revocations always fail closed if rollout hides them; normal publishes emit a warning instead
# of aborting downstream release steps after CLI, Docker, and the engine row have already committed.
verify_published_feed() {
  local mode=$1 artifact_name=$2 url=$3 expected_ver=$4 expected_revoked=$5 verify_idx="$work/verify.json" v_status
  if dry_run; then return 0; fi
  wait_feed_cache "before verifying $artifact_name on $ENGINE_CHANNEL"
  v_status=$(fetch_index "$url" "$verify_idx")
  if [ "$v_status" = 404 ] || { [ "$v_status" = 200 ] && jq -e '.active == false' "$verify_idx" > /dev/null 2>&1; }; then
    local msg="COMMITTED BUT NOT YET VISIBLE: POST /api/publish committed $artifact_name $expected_ver on '$ENGINE_CHANNEL', but live lookup ($url) returned HTTP $v_status (rollout-gated/inactive) after ${FEED_CACHE_WAIT}s. Set rollout duration to 0 hours in https://opencode.ai/update/admin and verify the live feed after 60s."
    if [ "$mode" = revoke ]; then
      die "$msg"
    fi
    echo "::warning::$msg" >&2
    return 0
  fi
  [ "$v_status" = 200 ] || die "Post-publish verification failed for $artifact_name ($url returned HTTP $v_status)"
  assert_authoritative_envelope "$artifact_name" "$url" "$verify_idx"
  jq -e --arg want_ver "$expected_ver" --argjson want_rev "$expected_revoked" "$JQ_VER_LIB"'
    ((.version | norm_ver // .version) == $want_ver)
    and (([revoked_raw[] | (norm_ver // .)] | unique) as $live_rev
         | (($want_rev - $live_rev) | length) == 0)
  ' "$verify_idx" > /dev/null ||
    die "Post-publish verification mismatch for $artifact_name on $ENGINE_CHANNEL: expected active=$expected_ver with revoked=$expected_revoked, got active=$(jq -r '.version' "$verify_idx") with revoked=$(jq -c "$JQ_VER_LIB"'[revoked_raw[] | (norm_ver // .)] | unique' "$verify_idx")"
  echo "Verified live $artifact_name on $ENGINE_CHANNEL: active=true version=$expected_ver revoked=$expected_revoked" >&2
}

cmd_plan() {
  local kind=${1:-} repo idx="$work/index-$1.json" status url rev
  repo=$(cd "$release_dir/../.." && pwd)
  case "$kind" in
    browser)
      cef_version=$(awk '{sub(/\r$/,"")} /^name = "cef-dll-sys"$/{f=1;next} f && /^version = /{sub(/^version = "[^+]*\+/, ""); sub(/"$/, ""); print; exit}' "$repo/packages/desktop/apps/browser-engine/Cargo.lock")
      rev=$(awk '{sub(/\r$/,"")} /^pub const ENGINE_REVISION: u32 = [0-9]+;$/{sub(/^pub const ENGINE_REVISION: u32 = /, ""); sub(/;$/, ""); print; exit}' "$repo/packages/desktop/crates/browser-pane/src/installer.rs")
      [[ "$cef_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ && "$rev" =~ ^[0-9]+$ ]] || die "Could not parse browser engine version"
      version="$cef_version.$rev" release_version="$cef_version-$rev" url=$BROWSER_INDEX_URL
      ;;
    office)
      bo_version=$(awk '{sub(/\r$/,"")} /^name = "betteroffice-opc"$/{f=1;next} f && /^version = /{sub(/^version = "/, ""); sub(/"$/, ""); print; exit}' "$repo/packages/desktop/apps/office-engine/Cargo.lock")
      rev=$(awk '{sub(/\r$/,"")} /^pub const OFFICE_ENGINE_REVISION: u32 = [0-9]+;$/{sub(/^pub const OFFICE_ENGINE_REVISION: u32 = /, ""); sub(/;$/, ""); print; exit}' "$repo/packages/desktop/features/office/src/engine/installer.rs")
      [[ "$bo_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ && "$rev" =~ ^[0-9]+$ ]] || die "Could not parse office engine version"
      version="$bo_version.$rev" release_version="$bo_version-$rev" url=$OFFICE_INDEX_URL
      ;;
    *) die "Usage: engine-feed.sh --plan <browser|office>" ;;
  esac
  local artifact_name
  [ "$kind" = browser ] && artifact_name=browser-engine || artifact_name=office-engine
  assert_channel_not_rolling_out "$url"
  status=$(fetch_index "$url" "$idx")
  if [ "$status" = 404 ]; then
    if ! dry_run && [ "${OPENCODE_ALLOW_INIT_ENGINE_FEED:-false}" != true ]; then
      die "Live $artifact_name feed ($url) returned HTTP 404. Because staged rollouts can also hide an existing row as 404, refusing to initialize an empty feed automatically. Verify in https://opencode.ai/update/admin that channel '$ENGINE_CHANNEL' has rollout duration = 0 hours and no existing $artifact_name row, then dispatch release.yml with init_engine_feed=true (OPENCODE_ALLOW_INIT_ENGINE_FEED=true) to bootstrap."
    fi
    echo "build=true"
    [ "$kind" != browser ] || { echo "build_cef=true"; echo "cef_version=$cef_version"; }
    echo "version=$version"
    echo "release_version=$release_version"
    return
  fi
  [ "$status" = 200 ] || die "Engine index $url returned HTTP $status"
  assert_authoritative_envelope "$artifact_name" "$url" "$idx"
  check_not_revoked "$kind" "$release_version" "$idx"

  if [ "$kind" = browser ]; then
    jq -r --arg want "$release_version" --arg cef "$cef_version" "$JQ_VER_LIB"'
      browser_complete($want; $cef) as $complete
      | (select_cef_entry($cef) != null) as $cef_ok
      | "build=\(if $complete then "false" else "true" end)",
        "build_cef=\(if $complete or $cef_ok then "false" else "true" end)"
    ' "$idx" | tr -d '\r'
    echo "cef_version=$cef_version"
  else
    jq -r --arg want "$release_version" "$JQ_VER_LIB"'
      "build=\(if office_complete($want) then "false" else "true" end)"
    ' "$idx" | tr -d '\r'
  fi
  echo "version=$version"
  echo "release_version=$release_version"
}

cmd_plan_all() {
  local b_plan o_plan
  b_plan=$(cmd_plan browser)
  o_plan=$(cmd_plan office)
  echo "browser_engine=$(sed -n 's/^build=//p' <<< "$b_plan")"
  echo "browser_cef=$(sed -n 's/^build_cef=//p' <<< "$b_plan")"
  echo "cef_version=$(sed -n 's/^cef_version=//p' <<< "$b_plan")"
  echo "browser_version=$(sed -n 's/^version=//p' <<< "$b_plan")"
  echo "browser_release_version=$(sed -n 's/^release_version=//p' <<< "$b_plan")"
  echo "office_engine=$(sed -n 's/^build=//p' <<< "$o_plan")"
  echo "office_version=$(sed -n 's/^version=//p' <<< "$o_plan")"
  echo "office_release_version=$(sed -n 's/^release_version=//p' <<< "$o_plan")"
}

cmd_resolve_cef() {
  local target=${1:-} cef_ver="" download="" idx="$work/index.json" status entry url expected_size expected_sha
  shift || true
  while [ $# -gt 0 ]; do
    case "$1" in
      --cef-version) cef_ver=${2:-}; shift 2 ;;
      --download) download=${2:-}; shift 2 ;;
      *) die "Unknown --resolve-cef option: $1" ;;
    esac
  done
  printf '%s-cef\n' "${ARCH_TARGETS[@]}" | grep -Fxq "$target" || die "Invalid CEF target '$target'"
  [[ "$cef_ver" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "Invalid --cef-version '$cef_ver'"

  status=$(fetch_index "$BROWSER_INDEX_URL" "$idx")
  [ "$status" = 200 ] || die "Could not resolve CEF $cef_ver: $BROWSER_INDEX_URL returned HTTP $status"
  entry=$(jq -e --arg t "$target" --arg cef "$cef_ver" "$JQ_VER_LIB"'
    (if valid_envelope then . else error("invalid envelope") end)
    | select_cef_entry($cef) as $e
    | if $e == null then error("no non-revoked CEF entry") else $e.targets[$t] end
    | select(.url | test("^(https://opencode\\.ai/files/|http://127\\.0\\.0\\.1:)"))
  ' "$idx") || die "No trusted non-revoked '$target' entry for CEF $cef_ver in $BROWSER_INDEX_URL"

  if [ -n "$download" ]; then
    download=$(posix "$download")
    url=$(jq -er '.url' <<< "$entry" | tr -d '\r')
    expected_size=$(jq -er '.size' <<< "$entry" | tr -d '\r')
    expected_sha=$(jq -er '.sha256' <<< "$entry" | tr -d '\r')
    mkdir -p "$(dirname "$download")"
    curl -fsSL --retry 3 --connect-timeout 15 --max-time 300 -o "$download.part" "$url" ||
      die "Failed to download CEF archive $url"
    [ "$(size "$download.part")" = "$expected_size" ] || die "CEF archive size mismatch for $target"
    [ "$(sha256 "$download.part" | cut -c1-64)" = "$expected_sha" ] || die "CEF archive sha256 mismatch for $target"
    mv -f "$download.part" "$download"
  fi
  printf '%s\n' "$entry"
}

find_archive() {
  local -a matches=()
  while IFS= read -r p; do [ -n "$p" ] && matches+=("$p"); done < <(find "$1" -maxdepth 2 -type f -name "$2" | LC_ALL=C sort)
  [ "${#matches[@]}" = 1 ] || die "Expected exactly 1 file named '$2' under $1 (found ${#matches[@]})"
  printf '%s' "${matches[0]}"
}

cmd_publish() {
  local kind=${1:-} in_dir=${2:-} url artifact_name release_ver idx="$work/index.json" status
  local history='[]' revoked='[]' files targets cef_targets metadata r2_prefix t ext f
  [ -n "$in_dir" ] || die "Usage: engine-feed.sh --publish <browser|office> <artifacts-dir>"
  in_dir=$(posix "$in_dir")

  case "$kind" in
    browser)
      url=$BROWSER_INDEX_URL artifact_name=browser-engine release_ver=${BROWSER_RELEASE_VERSION:-}
      [[ "${CEF_VERSION:-}" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ && "${BROWSER_VERSION:-}" =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ && "$release_ver" =~ ^[0-9]+\.[0-9]+\.[0-9]+-[0-9]+$ ]] ||
        die "Invalid browser publish version env vars"
      ;;
    office)
      url=$OFFICE_INDEX_URL artifact_name=office-engine release_ver=${OFFICE_RELEASE_VERSION:-}
      [[ "${OFFICE_VERSION:-}" =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ && "$release_ver" =~ ^[0-9]+\.[0-9]+\.[0-9]+-[0-9]+$ ]] ||
        die "Invalid office publish version env vars"
      ;;
    *) die "Usage: engine-feed.sh --publish <browser|office> <artifacts-dir>" ;;
  esac

  wait_feed_cache "before reading $artifact_name on $ENGINE_CHANNEL"
  assert_channel_not_rolling_out "$url"
  status=$(fetch_index "$url" "$idx")
  if [ "$status" = 200 ]; then
    assert_authoritative_envelope "$artifact_name" "$url" "$idx"
    check_not_revoked "$kind" "$release_ver" "$idx"
    # Skip cleanly if this exact version is already complete on the live feed (never overwrite immutable R2 bytes).
    if { [ "$kind" = browser ] && jq -e --arg want "$release_ver" --arg cef "$CEF_VERSION" "$JQ_VER_LIB browser_complete(\$want; \$cef)" "$idx" > /dev/null; } ||
       { [ "$kind" = office ] && jq -e --arg want "$release_ver" "$JQ_VER_LIB office_complete(\$want)" "$idx" > /dev/null; }; then
      echo "$artifact_name $release_ver is already complete in $url; skipping re-upload." >&2
      return 0
    fi
    # Reject downgrading a newer live active version (guards overlapping serialized dev/latest publishes).
    if jq -e --arg cur "$release_ver" "$JQ_VER_LIB"'(.version | parse_ver) as $lv | ($cur | parse_ver) as $cv | $lv != null and $cv != null and $lv > $cv' "$idx" > /dev/null; then
      die "Live $artifact_name version $(jq -r '.version' "$idx") is newer than $release_ver; refusing to downgrade."
    fi
    history=$(jq -e --arg cur "$release_ver" "$JQ_VER_LIB"'
      ($cur | norm_ver) as $cn
      | reduce entries[] as $e ({seen: [], out: []};
          ($e.version | norm_ver // $e.version) as $k
          | if $e.version == $cur or ($cn != null and $k == $cn) or (.seen | index($k) != null) then .
            else {seen: (.seen + [$k]), out: (.out + [{version: $e.version, targets: $e.targets}])} end)
      | .out[:16]
    ' "$idx") || die "Failed to extract metadata.history from $url"
    revoked=$(jq -e "$JQ_VER_LIB"'
      (if valid_rev_slots then . else error("invalid revoked_versions") end) | [revoked_raw[] | (norm_ver // .)] | unique
    ' "$idx") || die "Failed to extract revoked_versions from $url"
  elif [ "$status" = 404 ]; then
    if ! dry_run && [ "${OPENCODE_ALLOW_INIT_ENGINE_FEED:-false}" != true ]; then
      die "Live $artifact_name feed ($url) returned HTTP 404. Because staged rollouts can also hide an existing row as 404, refusing to initialize empty history/revoked_versions automatically. Verify in https://opencode.ai/update/admin that channel '$ENGINE_CHANNEL' has rollout duration = 0 hours and no existing $artifact_name row, then dispatch release.yml with init_engine_feed=true (OPENCODE_ALLOW_INIT_ENGINE_FEED=true) for an intentional first-time bootstrap."
    fi
  else
    die "Live index $url returned HTTP $status"
  fi

  local -a archives=() map_pairs=()
  for t in "${ARCH_TARGETS[@]}"; do
    case "$t" in macos-*) ext=zip ;; *) ext=tar.zst ;; esac
    if [ "$kind" = browser ]; then
      f=$(find_archive "$in_dir" "OpenCode-Browser-Engine-Wrapper-$BROWSER_VERSION-$t.$ext")
      archives+=("$f"); map_pairs+=("$t-wrapper=$(basename "$f")")
      f=$(find_archive "$in_dir" "OpenCode-Browser-Engine-$BROWSER_VERSION-$t.$ext")
      archives+=("$f"); map_pairs+=("$t=$(basename "$f")")
      if [ "${BUILD_CEF:-false}" = true ]; then
        f=$(find_archive "$in_dir" "OpenCode-Browser-CEF-$CEF_VERSION-$t.$ext")
        archives+=("$f"); map_pairs+=("$t-cef=$(basename "$f")")
      fi
    else
      f=$(find_archive "$in_dir" "OpenCode-Office-Engine-$OFFICE_VERSION-$t.$ext")
      archives+=("$f"); map_pairs+=("$t=$(basename "$f")")
    fi
  done

  # Use a channel- and run-scoped immutable R2 path prefix so channels and re-runs never collide.
  r2_prefix="$ENGINE_CHANNEL-$release_ver${GITHUB_RUN_ID:+-$GITHUB_RUN_ID${GITHUB_RUN_ATTEMPT:+-$GITHUB_RUN_ATTEMPT}}"
  files=$(OPENCODE_VERSION="$r2_prefix" upload_files "${archives[@]}")
  targets=$(printf '%s\n' "${map_pairs[@]}" | jq -Rn --argjson files "$files" '
    [inputs | select(length > 0) | split("=") | {(.[0]): ($files[.[1]] // error("missing uploaded file " + .[1]))}] | add
  ')

  if [ "$kind" = browser ] && [ "${BUILD_CEF:-false}" != true ]; then
    [ "$status" = 200 ] || die "BUILD_CEF=false requires a live HTTP 200 browser-engine index"
    cef_targets=$(jq -e --arg cef "$CEF_VERSION" "$JQ_VER_LIB"'
      select_cef_entry($cef) as $e
      | if $e == null then error("missing non-revoked CEF") else $e.targets end
      | with_entries(select(.key | endswith("-cef")))
      | select(all(.[]; .url | test("^(https://opencode\\.ai/files/|http://127\\.0\\.0\\.1:)")))
    ' "$idx") || die "Could not reuse non-revoked CEF $CEF_VERSION targets from $url"
    targets=$(jq -n --argjson a "$targets" --argjson b "$cef_targets" '$a + $b')
  fi

  if [ "$kind" = browser ]; then
    jq -e --arg cef "$CEF_VERSION" "$JQ_VER_LIB"'
      . as $t | valid_cef_targets($t; $cef) and all(wrapper_keys[]; valid_target($t; .)) and all(arch_keys[]; valid_target($t; .))
    ' <<< "$targets" > /dev/null || die "Assembled browser-engine targets incomplete"
  else
    jq -e "$JQ_VER_LIB"' . as $t | all(arch_keys[]; valid_target($t; .))' <<< "$targets" > /dev/null ||
      die "Assembled office-engine targets incomplete"
  fi

  metadata=$(jq -n --arg notes_url "https://github.com/anomalyco/opencode" \
    --argjson targets "$targets" --argjson history "$history" --argjson revoked "$revoked" \
    '{notes_url: $notes_url, targets: $targets, history: $history, revoked_versions: $revoked}')
  OPENCODE_CHANNEL="$ENGINE_CHANNEL" OPENCODE_VERSION="$release_ver" publish_update "$artifact_name" opencode "$metadata"
  verify_published_feed publish "$artifact_name" "$url" "$release_ver" "$revoked"
}

cmd_revoke() {
  local kind=${1:-} url artifact_name idx="$work/index.json" status raw_ver norm_one rev_json payload target_ver metadata expected_revoked
  shift || true
  [ $# -ge 1 ] || die "Usage: engine-feed.sh --revoke <browser|office> <version> [version...]"
  case "$kind" in
    browser) url=$BROWSER_INDEX_URL artifact_name=browser-engine ;;
    office) url=$OFFICE_INDEX_URL artifact_name=office-engine ;;
    *) die "Usage: engine-feed.sh --revoke <browser|office> <version> [version...]" ;;
  esac

  local -a revoke_vers=()
  for raw_ver in "$@"; do
    norm_one=$(jq -er --arg v "$raw_ver" "$JQ_VER_LIB"'$v | norm_ver | select(. != null)' <<< 'null' | tr -d '\r') ||
      die "Invalid engine version '$raw_ver' for --revoke"
    revoke_vers+=("$norm_one")
  done
  rev_json=$(printf '%s\n' "${revoke_vers[@]}" | jq -R . | jq -cs 'unique')

  wait_feed_cache "before reading $artifact_name on $ENGINE_CHANNEL"
  assert_channel_not_rolling_out "$url"
  status=$(fetch_index "$url" "$idx")
  [ "$status" = 200 ] || die "Could not fetch live $artifact_name feed $url for revoke (HTTP $status)"
  assert_authoritative_envelope "$artifact_name" "$url" "$idx"

  payload=$(jq -e --argjson revs "$rev_json" --arg kind "$kind" "$JQ_VER_LIB"'
    ([revoked_raw[] | (norm_ver // .)] + $revs | unique) as $rraw
    | ([$rraw[] | norm_ver | select(. != null)] | unique) as $rnorm
    | ((.metadata.history // []) | if type == "array" then map(select(type == "object" and (.version | type == "string") and (.targets | type == "object"))) else [] end) as $hist
    | (.metadata.notes_url // "https://github.com/anomalyco/opencode") as $notes_url
    | if is_revoked(.version; $rraw; $rnorm) then
        ([$hist[] | select(
            (.version | parse_ver) != null
            and (is_revoked(.version; $rraw; $rnorm) | not)
            and (if $kind == "browser" then browser_promotable(.) else office_promotable(.) end)
          )]) as $candidates
        | if ($candidates | length) > 0 then
            ($candidates | max_by(.version | parse_ver)) as $next
            | ($next.version | norm_ver // $next.version) as $next_ver
            | {
                version: $next_ver,
                metadata: {
                  notes_url: $notes_url,
                  targets: $next.targets,
                  history: ([$hist[] | select((.version | norm_ver // .version) != $next_ver)][:16]),
                  revoked_versions: $rraw
                }
              }
          else
            {
              version: (.version | norm_ver // .version),
              metadata: {
                notes_url: $notes_url,
                targets: .metadata.targets,
                history: ($hist[:16]),
                revoked_versions: $rraw
              }
            }
          end
      else
        {
          version: (.version | norm_ver // .version),
          metadata: {
            notes_url: $notes_url,
            targets: .metadata.targets,
            history: ($hist[:16]),
            revoked_versions: $rraw
          }
        }
      end
  ' "$idx") || die "Failed to compute revoked manifest for $artifact_name ${revoke_vers[*]}"

  target_ver=$(jq -er '.version' <<< "$payload" | tr -d '\r')
  metadata=$(jq -c '.metadata' <<< "$payload")
  expected_revoked=$(jq -c '.metadata.revoked_versions' <<< "$payload")
  OPENCODE_CHANNEL="$ENGINE_CHANNEL" OPENCODE_VERSION="$target_ver" publish_update "$artifact_name" opencode "$metadata"
  verify_published_feed revoke "$artifact_name" "$url" "$target_ver" "$expected_revoked"
}

case "${1:-}" in
  --plan) shift; cmd_plan "$@" ;;
  --plan-all) shift; cmd_plan_all "$@" ;;
  --resolve-cef) shift; cmd_resolve_cef "$@" ;;
  --publish) shift; cmd_publish "$@" ;;
  --revoke) shift; cmd_revoke "$@" ;;
  *) die "Usage: engine-feed.sh --plan <browser|office> | --plan-all | --resolve-cef <target> --cef-version <X.Y.Z> [--download <path>] | --publish <browser|office> <dir> | --revoke <browser|office> <version> [version...]" ;;
esac