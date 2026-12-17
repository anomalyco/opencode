# Shared helpers for the release scripts. Sourced, never executed.
#
# These scripts run in sign and publish jobs that hold secrets. They must never execute repository code
# or artifact contents: artifacts are data, and every value that names a destination comes from the
# environment the workflow sets (OPENCODE_VERSION, OPENCODE_CHANNEL, OPENCODE_DRY_RUN, ...).

set -euo pipefail
# Without this, set -e does not apply inside $(...), so a failing command in a function called as
# files=$(upload_files ...) is ignored. macOS /bin/bash is 3.2, which lacks the option.
if [ "${BASH_VERSINFO[0]}" -gt 4 ] || { [ "${BASH_VERSINFO[0]}" = 4 ] && [ "${BASH_VERSINFO[1]}" -ge 4 ]; }; then
  shopt -s inherit_errexit
fi

# shellcheck disable=SC2034 # used by the scripts that source this file
release_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

die() {
  echo "::error::$*" >&2
  exit 1
}

dry_run() {
  [ "${OPENCODE_DRY_RUN:-false}" = true ]
}

stage_account() {
  case "$1" in
    dev) echo d8e944f537ceef3f06a5bd3aec1d7a53 ;;
    production) echo 15d29c8639fd3733b1b5486a2acfd968 ;;
    *) die "Unknown Cloudflare stage: $1" ;;
  esac
}

sha256() {
  if [ "$(uname -s)" = Darwin ] && [ -x /usr/bin/shasum ]; then
    /usr/bin/shasum -a 256 "$@"
  elif command -v sha256sum > /dev/null; then
    sha256sum "$@"
  else
    shasum -a 256 "$@"
  fi
}

# Fetches a URL to a file and prints the HTTP status code, retrying transient network, 429, and 5xx errors.
fetch_url() {
  local url=$1 out=$2 attempt rc status delay
  for attempt in 1 2 3; do
    rc=0
    status=$(curl -sS --connect-timeout 15 --max-time 30 -w '%{http_code}' "$url" -o "$out") || rc=$?
    if [ "$rc" = 0 ] && { [ "$status" = 200 ] || [ "$status" = 404 ] || { [ "$status" -ge 400 ] && [ "$status" -lt 500 ] && [ "$status" != 429 ]; }; }; then
      printf '%s' "$status"; return 0
    fi
    echo "::warning::Fetch attempt $attempt failed ($url: rc=$rc status=${status:-none})" >&2
    if [ "$attempt" = 3 ]; then
      [ "$rc" = 0 ] || die "Could not fetch $url"
      printf '%s' "$status"; return 0
    fi
    delay=${OPENCODE_FEED_RETRY_DELAY:-$((attempt * 2))}
    [ "$delay" = 0 ] || sleep "$delay"
  done
}

# Validates the live desktop feed at <url> for <channel> and <target-version>, writes the body to <out>,
# and prints 'empty', 'electron', or 'rune'. Fails closed on rollout-hidden 404 (unless explicitly opted in
# for first-ever channel bootstrap), non-200 status, malformed JSON, wrong row identity, inactive rollout
# fallback (.active == false), malformed revoked_versions, revoked target version, or malformed targets/history.
read_desktop_feed() {
  local url=$1 out=$2 expected_ch=$3 target_ver=$4 status
  status=$(fetch_url "$url" "$out")
  if [ "$status" = 404 ]; then
    if [ "${OPENCODE_ALLOW_EMPTY_DESKTOP_FEED:-false}" = true ] || dry_run; then
      printf 'empty'; return 0
    fi
    die "Live desktop feed $url returned HTTP 404 (may be rollout-hidden; set OPENCODE_ALLOW_EMPTY_DESKTOP_FEED=true only for first-ever channel bootstrap)"
  fi
  [ "$status" = 200 ] || die "Live desktop feed $url returned HTTP $status"
  jq -e --arg ch "$expected_ch" '
    type == "object" and (.version | type == "string") and (.metadata | type == "object")
    and .channel == $ch and .name == "desktop" and .distribution == "opencode"
  ' "$out" > /dev/null 2>&1 || die "Malformed or mismatched HTTP 200 JSON from live desktop feed $url (expected channel=$expected_ch, name=desktop, distribution=opencode)"
  if jq -e '.active == false' "$out" > /dev/null 2>&1; then
    die "Live desktop feed $url returned an inactive rollout fallback (.active == false, version=$(jq -r '.version // "unknown"' "$out")) on channel '$expected_ch'. Set the '$expected_ch' rollout duration to 0 hours (duration_hours=0) in https://opencode.ai/update/admin and retry."
  fi
  jq -e '.active == true' "$out" > /dev/null 2>&1 ||
    die "Live desktop feed $url is missing authoritative .active == true state; refusing to proceed"
  jq -e '
    def slot_ok($o; $k): ($o | has($k) | not) or (($o[$k] | type == "array") and ($o[$k] | all(type == "string")));
    slot_ok(.metadata; "revoked_versions") and slot_ok(.metadata; "revokedVersions") and slot_ok(.; "revoked_versions") and slot_ok(.; "revokedVersions")
  ' "$out" > /dev/null || die "Malformed revoked_versions in live desktop feed $url"
  if jq -e --arg v "$target_ver" '[(.metadata.revoked_versions // []), (.metadata.revokedVersions // []), (.revoked_versions // []), (.revokedVersions // [])] | add | index($v) != null' "$out" > /dev/null; then
    die "Refusing to build/publish revoked desktop version $target_ver"
  fi
  if jq -e '.metadata | has("targets")' "$out" > /dev/null; then
    jq -e '
      def obj_map: type == "object" and all(.[]; type == "object");
      (.metadata.targets | obj_map)
      and ((.metadata | has("history") | not)
           or ((.metadata.history | type == "array")
               and all(.metadata.history[]; type == "object" and (.version | type == "string") and (.targets | obj_map))))
    ' "$out" > /dev/null || die "Malformed metadata.targets or metadata.history in live desktop feed $url"
    printf 'rune'
  else
    jq -e '(.metadata.files | type == "object") and (.metadata.manifests | type == "object")' "$out" > /dev/null ||
      die "Unexpected HTTP 200 envelope from live desktop feed $url (missing metadata.targets and not a valid legacy Electron feed)"
    printf 'electron'
  fi
}

# Windows runners pass D:\a\_temp style paths; Git Bash tools want /d/a/_temp.
posix() {
  if command -v cygpath > /dev/null; then cygpath -u "$1"; else printf '%s' "$1"; fi
}

size() {
  wc -c < "$1" | tr -d ' '
}

# Uploads files to opencode.ai/files/bin/<version>/ and prints the update-server file map.
upload_files() {
  if [ "$#" -eq 0 ]; then
    printf '{}\n'
    return 0
  fi
  local file
  for file in "$@"; do
    test -s "$file" || die "Missing release file: $file"
  done
  if ! dry_run; then
    r2_credentials
  fi
  local tmp_dir idx=0 failed=false pid jq_rc=0
  local -a pids=() out_files=()
  tmp_dir=$(mktemp -d) || die "Failed to create temporary directory for R2 uploads"
  [ -n "$tmp_dir" ] && [ -d "$tmp_dir" ] || die "Failed to create temporary directory for R2 uploads"
  for file in "$@"; do
    out_files+=("$tmp_dir/$idx.json")
    (
      local name type sha_out file_sha file_size
      name=$(basename "$file")
      case "$name" in
        *.tar.gz) type=application/gzip ;;
        *.tar.zst) type=application/zstd ;;
        *.zip) type=application/zip ;;
        *) type=application/octet-stream ;;
      esac
      sha_out=$(sha256 "$file") || die "Failed to compute sha256 for $name"
      file_sha=$(printf '%s\n' "$sha_out" | awk '{print tolower($1)}')
      case "$file_sha" in
        ''|*[!0123456789abcdef]*) die "Invalid sha256 for $name: $file_sha" ;;
      esac
      [ "${#file_sha}" -eq 64 ] || die "Invalid sha256 length for $name: $file_sha"
      file_size=$(size "$file") || die "Failed to compute size for $name"
      case "$file_size" in
        ''|*[!0123456789]*) die "Invalid file size for $name: $file_size" ;;
      esac
      [ "$file_size" -gt 0 ] || die "Empty release file: $name"
      if dry_run; then
        echo "dry-run upload: bin/$OPENCODE_VERSION/$name" >&2
      else
        upload_file "$file" "$name" "$type" "$file_size" "$file_sha" || die "Upload failed: $name"
      fi
      jq -n --arg name "$name" --arg url "https://opencode.ai/files/bin/$OPENCODE_VERSION/$name" \
        --arg sha256 "$file_sha" --argjson size "$file_size" \
        '{($name): {url: $url, sha256: $sha256, size: $size}}' > "$tmp_dir/$idx.json" || die "Failed to write manifest entry for $name"
    ) &
    pids+=("$!")
    idx=$((idx + 1))
    if [ "${#pids[@]}" -ge 6 ]; then
      for pid in ${pids[@]+"${pids[@]}"}; do wait "$pid" || failed=true; done
      pids=()
    fi
  done
  for pid in ${pids[@]+"${pids[@]}"}; do wait "$pid" || failed=true; done
  if [ "$failed" != false ]; then
    rm -rf "$tmp_dir"
    die "One or more R2 uploads failed"
  fi
  jq -s 'add' ${out_files[@]+"${out_files[@]}"} || jq_rc=$?
  rm -rf "$tmp_dir"
  [ "$jq_rc" -eq 0 ] || die "Failed to merge R2 upload manifest (jq exit $jq_rc)"
}

# Verifies an existing R2 object's ContentLength and Metadata.sha256 against the local file.
# Returns 0 on exact match, 1 on mismatch or missing sha256 metadata, or 2 on transient head-object failure.
check_uploaded_object() {
  local key=$1 endpoint=$2 want_size=$3 want_sha=$4 head_out got_size="" got_sha=""
  head_out=$(aws s3api head-object --bucket opencode-production-files --key "$key" --endpoint-url "$endpoint" \
    --query '[ContentLength, Metadata.sha256]' --output text 2>/dev/null | tr -d '\r') || return 2
  read -r got_size got_sha <<< "$head_out" || true
  [ "$got_size" = "$want_size" ] && [ "$got_sha" = "$want_sha" ]
}

# Uploads one file to R2 with If-None-Match: * (never overwriting an existing key) and verifies the stored object's
# ContentLength and Metadata.sha256: upload_file <file> <name> <type> [want_size] [want_sha].
# PUT retries are separated from HEAD verification so a transient HEAD blip never re-runs PUT into a 412.
# HTTP 412 / PreconditionFailed succeeds idempotently only when HEAD proves both ContentLength and Metadata.sha256
# match the local file; any content mismatch or missing sha256 metadata fails immediately without retrying.
upload_file() {
  local key="bin/$OPENCODE_VERSION/$2" endpoint="https://$CLOUDFLARE_ACCOUNT_ID.r2.cloudflarestorage.com"
  local want_size=${4:-} want_sha=${5:-} sha_out attempt head_attempt err rc head_rc uploaded=false
  if [ -z "$want_size" ]; then
    want_size=$(size "$1") || return 1
  fi
  if [ -z "$want_sha" ]; then
    sha_out=$(sha256 "$1") || return 1
    want_sha=$(printf '%s\n' "$sha_out" | awk '{print tolower($1)}')
  fi
  case "$want_size" in
    ''|*[!0123456789]*) echo "::error::Invalid file size for $2: $want_size" >&2; return 1 ;;
  esac
  [ "$want_size" -gt 0 ] || { echo "::error::Empty release file for $2" >&2; return 1; }
  case "$want_sha" in
    ''|*[!0123456789abcdef]*) echo "::error::Invalid sha256 for $2: $want_sha" >&2; return 1 ;;
  esac
  [ "${#want_sha}" -eq 64 ] || { echo "::error::Invalid sha256 length for $2: $want_sha" >&2; return 1; }

  for attempt in 1 2 3; do
    err=""
    rc=0
    err=$(aws s3api put-object --bucket opencode-production-files --key "$key" --body "$1" \
      --endpoint-url "$endpoint" --content-type "$3" \
      --content-disposition "attachment; filename=\"$2\"" \
      --cache-control "public, max-age=31536000, immutable" \
      --metadata "sha256=$want_sha" \
      --if-none-match '*' 2>&1 > /dev/null) || rc=$?
    if [ "$rc" = 0 ]; then
      uploaded=true
      break
    fi
    if [ -n "$err" ]; then
      printf '%s\n' "$err" >&2
    fi
    if [[ "$err" == *PreconditionFailed* || "$err" == *"(412)"* || "$err" == *"HTTP 412"* || "$err" == *"status code: 412"* ]]; then
      for head_attempt in 1 2 3; do
        head_rc=0
        check_uploaded_object "$key" "$endpoint" "$want_size" "$want_sha" || head_rc=$?
        if [ "$head_rc" = 0 ]; then
          echo "R2 object already exists with matching size and sha256: $key" >&2
          return 0
        fi
        if [ "$head_rc" = 1 ]; then
          echo "::error::Refusing to overwrite existing R2 object: $key" >&2
          return 1
        fi
        echo "::warning::HEAD verification after 412 attempt $head_attempt failed: $2" >&2
        [ "$head_attempt" = 3 ] || sleep $((head_attempt * 5))
      done
      echo "::error::Could not verify existing R2 object after 412: $key" >&2
      return 1
    fi
    echo "::warning::Upload attempt $attempt failed: $2" >&2
    [ "$attempt" = 3 ] || sleep $((attempt * 5))
  done
  [ "$uploaded" = true ] || return 1

  for attempt in 1 2 3; do
    head_rc=0
    check_uploaded_object "$key" "$endpoint" "$want_size" "$want_sha" || head_rc=$?
    if [ "$head_rc" = 0 ]; then
      return 0
    fi
    if [ "$head_rc" = 1 ]; then
      echo "::error::Uploaded R2 object size/sha256 mismatch: $key" >&2
      return 1
    fi
    echo "::warning::Upload verification attempt $attempt failed: $2" >&2
    [ "$attempt" = 3 ] || sleep $((attempt * 5))
  done
  return 1
}

# R2 accepts the API token ID as the access key and SHA-256(token) as the secret.
r2_credentials() {
  local id
  id=$(curl -fsS -H "Authorization: Bearer $CLOUDFLARE_API_TOKEN" \
    "https://api.cloudflare.com/client/v4/accounts/$CLOUDFLARE_ACCOUNT_ID/tokens/verify" | jq -er .result.id) ||
    die "Could not resolve R2 credentials"
  export AWS_ACCESS_KEY_ID="$id"
  AWS_SECRET_ACCESS_KEY=$(printf '%s' "$CLOUDFLARE_API_TOKEN" | sha256 | cut -c1-64)
  export AWS_SECRET_ACCESS_KEY
  # These are R2's own credentials, so drop the role credentials the job assumed to read Secrets Manager.
  unset AWS_SESSION_TOKEN AWS_PROFILE AWS_REGION
  export AWS_DEFAULT_REGION=auto AWS_REQUEST_CHECKSUM_CALCULATION=when_required AWS_RESPONSE_CHECKSUM_VALIDATION=when_required
}

# Registers one artifact with the update server: publish_update <name> <distribution> <metadata json | @metadata-file>.
# Uses temp files + curl --data-binary @file so large desktop manifests (>128 KiB with history) never hit Linux MAX_ARG_STRLEN.
publish_update() {
  local body_file status token attempt
  body_file=$(mktemp)
  if [[ "$3" == @* ]]; then
    jq -n --arg channel "$OPENCODE_CHANNEL" --arg version "$OPENCODE_VERSION" --arg name "$1" --arg distribution "$2" \
      --slurpfile metadata "${3#@}" '{channel: $channel, name: $name, distribution: $distribution, version: $version, metadata: $metadata[0]}' > "$body_file"
  else
    printf '%s' "$3" | jq --arg channel "$OPENCODE_CHANNEL" --arg version "$OPENCODE_VERSION" --arg name "$1" --arg distribution "$2" \
      '{channel: $channel, name: $name, distribution: $distribution, version: $version, metadata: .}' > "$body_file"
  fi
  jq . "$body_file"
  if dry_run; then rm -f "$body_file"; return; fi
  token=$(curl -fsS -H "Authorization: Bearer $ACTIONS_ID_TOKEN_REQUEST_TOKEN" \
    "$ACTIONS_ID_TOKEN_REQUEST_URL&audience=https://update.opencode.ai" | jq -er .value)
  for attempt in 1 2 3; do
    status=$(curl -sS -o "$RUNNER_TEMP/update-response" -w '%{http_code}' -X POST https://opencode.ai/update/api/publish \
      -H "Authorization: Bearer $token" -H "Content-Type: application/json" --data-binary "@$body_file")
    if [ "$status" -lt 300 ]; then rm -f "$body_file"; return; fi
    cat "$RUNNER_TEMP/update-response"
    # D1 can commit the upsert and still time out. Replaying the same artifact is safe.
    if [ "$status" -lt 500 ] || [ "$attempt" = 3 ]; then rm -f "$body_file"; die "Update server returned $status"; fi
    sleep "$attempt"
  done
}

# Clones a repository, lets a render script fill it, then commits and pushes any change:
# push_git <clone url> <commit message> <render script> [args...]. Dry runs render into an empty directory.
push_git() {
  local url=$1 message=$2 dir
  shift 2
  dir=$(mktemp -d)
  if ! dry_run; then git clone -q "$url" "$dir"; fi
  "$@" "$dir"
  if dry_run; then return; fi
  git -C "$dir" add -A
  if git -C "$dir" diff --cached --quiet; then return; fi
  git -C "$dir" -c user.name="github-actions[bot]" -c user.email="41898282+github-actions[bot]@users.noreply.github.com" \
    commit -q -m "$message"
  git -C "$dir" push -q origin HEAD:master
}

# expect_json <artifact-file> <pinned-target> <label>: the artifact's resolved
# config must equal the pinned target exactly before anything is deployed.
# Deploy scripts use this with targets/; release scripts do not.
expect_json() {
  jq -e --slurp '.[0] == .[1]' "$1" "$2" > /dev/null ||
    die "$3 in the artifact is not the pinned target ($2)"
}
