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
  if command -v sha256sum > /dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi
}

# Windows runners pass D:\a\_temp style paths; Git Bash tools want /d/a/_temp.
posix() {
  if command -v cygpath > /dev/null; then cygpath -u "$1"; else printf '%s' "$1"; fi
}

size() {
  wc -c < "$1" | tr -d ' '
}

# Uploads files to opencode.ai/files/<prefix>/<name> and prints the update-server file map:
# upload_files_at <r2 prefix> <file>...
upload_files_at() {
  local prefix=$1
  shift
  prefix=${prefix#/}
  prefix=${prefix%/}
  [ -n "$prefix" ] || die "Missing R2 upload prefix"
  if [ "$#" -eq 0 ]; then
    printf '{}\n'
    return 0
  fi
  local credentials=false
  for file in "$@"; do
    test -s "$file" || die "Missing release file: $file"
    local name type
    name=$(basename "$file")
    case "$name" in
      *.tar.gz) type=application/gzip ;;
      *.tar.zst) type=application/zstd ;;
      *.zip) type=application/zip ;;
      *) type=application/octet-stream ;;
    esac
    if dry_run; then
      echo "dry-run upload: $prefix/$name" >&2
    else
      if [ "$credentials" = false ]; then
        r2_credentials
        credentials=true
      fi
      upload_file_at "$file" "$prefix/$name" "$type" "$name" || die "Upload failed: $prefix/$name"
    fi
    jq -n --arg name "$name" --arg url "https://opencode.ai/files/$prefix/$name" \
      --arg sha256 "$(sha256 "$file" | cut -c1-64)" --argjson size "$(size "$file")" \
      '{($name): {url: $url, sha256: $sha256, size: $size}}'
  done | jq -s 'add'
}

# Uploads files to write-once digest-qualified R2 keys opencode.ai/files/<prefix>/<sha256>/<name>
# and prints the update-server file map keyed by <name>. Reuses an existing identical object
# without overwriting, and fails hard if an existing object differs in size or stored sha256.
upload_files_content_addressed() {
  local prefix=$1
  shift
  prefix=${prefix#/}
  prefix=${prefix%/}
  [ -n "$prefix" ] || die "Missing R2 upload prefix"
  if [ "$#" -eq 0 ]; then
    printf '{}\n'
    return 0
  fi
  local credentials=false
  for file in "$@"; do
    test -s "$file" || die "Missing release file: $file"
    local name type file_sha file_size key
    name=$(basename "$file")
    file_sha=$(sha256 "$file" | cut -c1-64)
    file_size=$(size "$file")
    key="$prefix/$file_sha/$name"
    case "$name" in
      *.tar.gz) type=application/gzip ;;
      *.tar.zst) type=application/zstd ;;
      *.zip) type=application/zip ;;
      *) type=application/octet-stream ;;
    esac
    if dry_run; then
      echo "dry-run write-once upload: $key" >&2
    else
      if [ "$credentials" = false ]; then
        r2_credentials
        credentials=true
      fi
      upload_file_write_once "$file" "$key" "$type" "$name" "$file_sha" "$file_size" || die "Write-once upload failed: $key"
    fi
    jq -n --arg name "$name" --arg url "https://opencode.ai/files/$key" \
      --arg sha256 "$file_sha" --argjson size "$file_size" \
      '{($name): {url: $url, sha256: $sha256, size: $size}}'
  done | jq -s 'add'
}

# Write-once upload to R2: reuses an existing object only when ContentLength (and sha256 metadata
# if present) match exactly; refuses to overwrite conflicting bytes.
upload_file_write_once() {
  local file=$1 key=$2 type=$3 download_name=$4 expected_sha=$5 expected_size=$6
  local endpoint="https://$CLOUDFLARE_ACCOUNT_ID.r2.cloudflarestorage.com" existing_json existing_size existing_sha attempt
  if existing_json=$(aws s3api head-object --bucket opencode-production-files --key "$key" --endpoint-url "$endpoint" --output json 2>/dev/null); then
    existing_size=$(jq -r '.ContentLength // ""' <<< "$existing_json")
    existing_sha=$(jq -r '.Metadata.sha256 // ""' <<< "$existing_json")
    if [ "$existing_size" != "$expected_size" ]; then
      die "Refusing to overwrite immutable R2 object $key (existing size $existing_size != $expected_size)"
    fi
    if [ -n "$existing_sha" ] && [ "$existing_sha" != "$expected_sha" ]; then
      die "Refusing to overwrite immutable R2 object $key (existing sha256 $existing_sha != $expected_sha)"
    fi
    echo "reusing existing immutable R2 object: $key ($expected_size bytes)" >&2
    return 0
  fi
  for attempt in 1 2 3; do
    if aws s3 cp "$file" "s3://opencode-production-files/$key" --only-show-errors --endpoint-url "$endpoint" \
      --content-type "$type" --content-disposition "attachment; filename=\"$download_name\"" \
      --cache-control "public, max-age=31536000, immutable" \
      --metadata "sha256=$expected_sha" >&2 &&
      [ "$(aws s3api head-object --bucket opencode-production-files --key "$key" --endpoint-url "$endpoint" \
        --query ContentLength --output text)" = "$expected_size" ]; then
      return 0
    fi
    echo "::warning::Upload attempt $attempt failed: $key" >&2
    sleep $((attempt * 5))
  done
  return 1
}

# Uploads files to opencode.ai/files/bin/<version>/ and prints the update-server file map.
upload_files() {
  upload_files_at "bin/$OPENCODE_VERSION" "$@"
}

# Uploads one file to R2 at an explicit key and confirms the stored object has the local size:
# upload_file_at <file> <r2 key> <type> <download name>.
# R2 intermittently rejects CompleteMultipartUpload with InvalidPart, so failed uploads are retried.
upload_file_at() {
  local key=$2 endpoint="https://$CLOUDFLARE_ACCOUNT_ID.r2.cloudflarestorage.com" attempt
  for attempt in 1 2 3; do
    if aws s3 cp "$1" "s3://opencode-production-files/$key" --only-show-errors --endpoint-url "$endpoint" \
      --content-type "$3" --content-disposition "attachment; filename=\"$4\"" \
      --cache-control "public, max-age=31536000, immutable" >&2 &&
      [ "$(aws s3api head-object --bucket opencode-production-files --key "$key" --endpoint-url "$endpoint" \
        --query ContentLength --output text)" = "$(size "$1")" ]; then
      return
    fi
    echo "::warning::Upload attempt $attempt failed: $key" >&2
    sleep $((attempt * 5))
  done
  return 1
}

# Backwards-compatible wrapper for bin/$OPENCODE_VERSION/<name>: upload_file <file> <name> <type>.
upload_file() {
  upload_file_at "$1" "bin/$OPENCODE_VERSION/$2" "$3" "$2"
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
  # Larger parts mean fewer CompleteMultipartUpload parts for the 200-350 MB desktop builds.
  AWS_CONFIG_FILE=$(mktemp)
  export AWS_CONFIG_FILE
  printf '[default]\ns3 =\n  multipart_threshold = 64MB\n  multipart_chunksize = 64MB\n' > "$AWS_CONFIG_FILE"
}

# Registers one artifact with the update server: publish_update <name> <distribution> <metadata json>.
publish_update() {
  local body status token attempt base_url resp_file
  base_url=${OPENCODE_UPDATE_BASE_URL:-https://opencode.ai/update}
  base_url=${base_url%/}
  case "$base_url" in
    https://opencode.ai/update | http://127.0.0.1:*) ;;
    *) die "Unsupported OPENCODE_UPDATE_BASE_URL: $base_url" ;;
  esac
  body=$(jq -n --arg channel "$OPENCODE_CHANNEL" --arg version "$OPENCODE_VERSION" --arg name "$1" --arg distribution "$2" \
    --argjson metadata "$3" '{channel: $channel, name: $name, distribution: $distribution, version: $version, metadata: $metadata}')
  echo "$body" | jq .
  if dry_run; then return; fi
  if [[ "$base_url" == http://127.0.0.1:* ]] && [ -z "${ACTIONS_ID_TOKEN_REQUEST_TOKEN:-}" ]; then
    token=${OPENCODE_TEST_OIDC_TOKEN:-local-test-token}
  else
    token=$(curl -fsS -H "Authorization: Bearer $ACTIONS_ID_TOKEN_REQUEST_TOKEN" \
      "$ACTIONS_ID_TOKEN_REQUEST_URL&audience=https://update.opencode.ai" | jq -er .value)
  fi
  resp_file="${RUNNER_TEMP:-/tmp}/update-response.$$"
  for attempt in 1 2 3; do
    status=$(curl -sS -o "$resp_file" -w '%{http_code}' -X POST "$base_url/api/publish" \
      -H "Authorization: Bearer $token" -H "Content-Type: application/json" --data "$body")
    if [ "$status" -lt 300 ]; then
      rm -f "$resp_file"
      return
    fi
    cat "$resp_file" >&2
    rm -f "$resp_file"
    # D1 can commit the upsert and still time out. Replaying the same artifact is safe.
    if [ "$status" -lt 500 ] || [ "$attempt" = 3 ]; then die "Update server returned $status"; fi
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
