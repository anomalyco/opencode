#!/usr/bin/env bash
# publish-npm.sh <build-npm dir> <signed dir>...: publishes every release tarball to npm with OPENCODE_NPM_TAG.
# Names, the version and the package set come from this script, never from the tarballs: each tarball's
# package.json is read as data and must match. macOS and Windows CLI packages must come from a signed dir.
. "$(dirname "$0")/lib.sh"

npm_dir=$1
shift
targets="linux-arm64 linux-x64 linux-x64-baseline linux-arm64-musl linux-x64-musl linux-x64-baseline-musl darwin-arm64 darwin-x64 darwin-x64-baseline windows-arm64 windows-x64 windows-x64-baseline"
expected="@opencode/cli"
for target in $targets; do expected="$expected @opencode/cli-$target"; done
for lib in schema codemode theme ai util protocol client plugin plugin-browser core simulation server sdk ui; do expected="$expected @opencode/$lib"; done
if [ "$OPENCODE_CHANNEL" != latest ]; then
  expected="$expected @opencode/cli-node"
  for target in linux-arm64 linux-x64 darwin-arm64 windows-arm64 windows-x64; do expected="$expected @opencode/cli-node-$target"; done
fi

if ! dry_run; then
  pids=()
  for file in "$npm_dir"/*.tgz; do
    gh attestation verify "$file" --repo anomalyco/opencode --signer-workflow anomalyco/opencode/.github/workflows/release.yml > /dev/null &
    pids+=("$!")
    if [ "${#pids[@]}" -ge 8 ]; then
      for pid in ${pids[@]+"${pids[@]}"}; do wait "$pid" || die "Attestation verification failed"; done
      pids=()
    fi
  done
  for pid in ${pids[@]+"${pids[@]}"}; do wait "$pid" || die "Attestation verification failed"; done
fi

shopt -s nullglob
files=()
for dir in "$@"; do files+=("$dir"/*.tgz); done
files+=("$npm_dir"/*.tgz)
list=$(mktemp) || die "Failed to create temporary file"
for file in ${files[@]+"${files[@]}"}; do
  IFS=$'\t' read -r name version config install < <(tar -xzOf "$file" package/package.json |
    jq -r '[.name, .version, ((.publishConfig // {}) | keys - ["access"] | length > 0),
      ((.scripts // {}) | (has("preinstall") or has("install") or has("postinstall")))] | @tsv')
  # shellcheck disable=SC2086 # $expected is a word list
  printf '%s\n' $expected | grep -qxF -- "$name" || die "Unexpected package $name in $file"
  # The signed copy of a macOS or Windows CLI package replaces the unsigned one from the build.
  if cut -f1 "$list" | grep -qxF -- "$name"; then continue; fi
  case "$name:$file" in
    @opencode/cli-darwin-*:"$npm_dir"/* | @opencode/cli-windows-*:"$npm_dir"/*) die "$name is not signed" ;;
  esac
  [ "$version" = "$OPENCODE_VERSION" ] || die "$name has version $version, expected $OPENCODE_VERSION"
  [ "$config" = false ] || die "$name sets publishConfig beyond access"
  [ "$install" = false ] || [ "$name" = @opencode/cli ] || [ "$name" = @opencode/cli-node ] || die "$name has an install script"
  printf '%s\t%s\n' "$name" "$file" >> "$list"
done
for name in $expected; do cut -f1 "$list" | grep -qxF -- "$name" || die "Missing package $name"; done

# The CLI wrappers resolve their platform packages from postinstall, so they publish last.
packages=$(mktemp) || die "Failed to create temporary file"
wrappers=$(mktemp) || die "Failed to create temporary file"
grep -vP '^@opencode/cli(-node)?\t' "$list" > "$packages" || true
grep -P '^@opencode/cli(-node)?\t' "$list" > "$wrappers" || true
expected_non_wrappers=0
for name in $expected; do
  case "$name" in
    @opencode/cli|@opencode/cli-node) ;;
    *) expected_non_wrappers=$((expected_non_wrappers + 1)) ;;
  esac
done
[ "$expected_non_wrappers" -gt 0 ] || die "Expected at least one non-wrapper package"
while IFS=$'\t' read -r name file; do
  printf '%s\t%s\t%s\n' "$(size "$file")" "$name" "$file"
done < "$packages" | LC_ALL=C sort -rn -k1,1 | cut -f2- > "$packages.sorted"
mv "$packages.sorted" "$packages"
cat "$packages" "$wrappers"

# A clean directory and config, so nothing from an artifact can redirect the registry.
printf 'registry=https://registry.npmjs.org/\n' > "$RUNNER_TEMP/npmrc"
export NPM_CONFIG_USERCONFIG="$RUNNER_TEMP/npmrc"
cd "$(mktemp -d)"
flags=(--tag "$OPENCODE_NPM_TAG" --access public --ignore-scripts)
if dry_run; then flags+=(--dry-run); else flags+=(--provenance); fi

tarball_integrity() {
  local b64
  if command -v openssl > /dev/null 2>&1; then
    b64=$(openssl dgst -sha512 -binary "$1" | openssl base64 -A) || die "Failed to compute sha512 integrity for $1"
  else
    b64=$(node -e 'const fs=require("fs"),c=require("crypto");process.stdout.write(c.createHash("sha512").update(fs.readFileSync(process.argv[1])).digest("base64"))' "$1") || die "Failed to compute sha512 integrity for $1"
  fi
  [ -n "$b64" ] || die "Empty sha512 integrity for $1"
  printf 'sha512-%s\n' "$b64"
}

tarball_sha512_hex() {
  local hex
  if command -v openssl > /dev/null 2>&1; then
    hex=$(openssl dgst -sha512 -r "$1" | awk '{print tolower($1)}') || die "Failed to compute sha512 hex for $1"
  elif command -v sha512sum > /dev/null 2>&1; then
    hex=$(sha512sum "$1" | awk '{print tolower($1)}') || die "Failed to compute sha512 hex for $1"
  else
    hex=$(node -e 'const fs=require("fs"),c=require("crypto");process.stdout.write(c.createHash("sha512").update(fs.readFileSync(process.argv[1])).digest("hex"))' "$1") || die "Failed to compute sha512 hex for $1"
  fi
  case "$hex" in
    ''|*[!0123456789abcdef]*) die "Invalid sha512 hex for $1: $hex" ;;
  esac
  [ "${#hex}" -eq 128 ] || die "Invalid sha512 hex length for $1: $hex"
  printf '%s\n' "$hex"
}

# Extracts only `npm error` / `npm ERR!` lines so `npm notice` lines (e.g., shasum hex containing `e501`)
# are never inspected as error codes.
npm_error_lines() {
  printf '%s\n' "$1" | grep -E '^[[:space:]]*npm[[:space:]]+(error|ERR!)([[:space:]]|$)' || true
}

# Returns 0 if npm output indicates the package/version does not exist in the registry (HTTP 404 / E404).
is_not_found_npm_error() {
  local err_lines non_notice
  err_lines=$(npm_error_lines "$1")
  if [ -n "$err_lines" ] && printf '%s\n' "$err_lines" | grep -Eq \
    '^[[:space:]]*npm[[:space:]]+(error|ERR!)[[:space:]]+code[[:space:]]+E404([[:space:]]|$)|^[[:space:]]*npm[[:space:]]+(error|ERR!)[[:space:]]+404([[:space:]]|$)|is not in this registry|No match found for version'; then
    return 0
  fi
  non_notice=$(printf '%s\n' "$1" | grep -Ev '^[[:space:]]*npm[[:space:]]+notice([[:space:]]|$)' || true)
  printf '%s\n' "$non_notice" | grep -Eq \
    '"code"[[:space:]]*:[[:space:]]*"E404"|is not in this registry|No match found for version'
}

# Returns 0 if npm output contains an explicit permanent client/auth/conflict error code.
# Always takes precedence over transient patterns so permanent errors are never retried.
is_permanent_npm_error() {
  local err_lines non_notice
  err_lines=$(npm_error_lines "$1")
  if [ -n "$err_lines" ] && printf '%s\n' "$err_lines" | grep -Eq \
    '^[[:space:]]*npm[[:space:]]+(error|ERR!)[[:space:]]+code[[:space:]]+(E400|E401|E402|E403|E404|E409|E413|E422|ENEEDAUTH|EPUBLISHCONFLICT)([[:space:]]|$)|^[[:space:]]*npm[[:space:]]+(error|ERR!)[[:space:]]+(400|401|402|403|404|409|413|422)([[:space:]]|$)'; then
    return 0
  fi
  non_notice=$(printf '%s\n' "$1" | grep -Ev '^[[:space:]]*npm[[:space:]]+notice([[:space:]]|$)' || true)
  printf '%s\n' "$non_notice" | grep -Eq \
    '"code"[[:space:]]*:[[:space:]]*"(E400|E401|E402|E403|E404|E409|E413|E422|ENEEDAUTH|EPUBLISHCONFLICT)"'
}

# Returns 0 only when `npm error` / `npm ERR!` lines (excluding `npm notice`) indicate a transient
# network, 429, or 5xx error. Explicit permanent error codes always take precedence and return 1.
is_transient_npm_error() {
  if is_permanent_npm_error "$1"; then
    return 1
  fi
  local err_lines non_notice
  err_lines=$(npm_error_lines "$1")
  if [ -n "$err_lines" ]; then
    printf '%s\n' "$err_lines" | grep -Eq \
      '^[[:space:]]*npm[[:space:]]+(error|ERR!)[[:space:]]+code[[:space:]]+(ECONNRESET|ETIMEDOUT|ESOCKETTIMEDOUT|EAI_AGAIN|ENOTFOUND|ECONNREFUSED|EPIPE|ERR_SOCKET_TIMEOUT|E429|E5[0-9]{2})([[:space:]]|$)|^[[:space:]]*npm[[:space:]]+(error|ERR!)[[:space:]]+(429|5[0-9]{2})([[:space:]]|$)|^[[:space:]]*npm[[:space:]]+(error|ERR!)[[:space:]]+(network[[:space:]]|FetchError|request to .* failed|.*(ECONNRESET|ETIMEDOUT|ESOCKETTIMEDOUT|EAI_AGAIN|ENOTFOUND|ECONNREFUSED|EPIPE|ERR_SOCKET_TIMEOUT|socket hang up|network timeout|429 Too Many Requests|status code:? (429|5[0-9]{2})|HTTP (429|5[0-9]{2})))'
    return $?
  fi
  non_notice=$(printf '%s\n' "$1" | grep -Ev '^[[:space:]]*npm[[:space:]]+notice([[:space:]]|$)' || true)
  printf '%s\n' "$non_notice" | grep -Eq \
    '"code"[[:space:]]*:[[:space:]]*"(ECONNRESET|ETIMEDOUT|ESOCKETTIMEDOUT|EAI_AGAIN|ENOTFOUND|ECONNREFUSED|EPIPE|ERR_SOCKET_TIMEOUT|E429|E5[0-9]{2})"'
}

# Verifies an already-published version on npm against the local tarball's sha512 integrity and the registry's
# SLSA v1 provenance attestation payload (predicateType, subject sha512 digest, workflow repository, and path).
# Note: verifies exact tarball integrity and the fetched registry DSSE provenance payload claims rather than
# performing full local Sigstore/Rekor cryptographic chain verification.
# Returns: 0 = dist.integrity + provenance attestation payload match; 1 = not published (E404/empty);
# 2 = permanent auth/client error OR published with integrity/provenance mismatch/missing (fail closed);
# 3 = transient lookup error (retryable / caller may proceed with warning).
verify_published() {
  local name=$1 file=$2 work=$3 want_sri want_sha512 rc=0 err_msg="" att_url="" att_status="" att_rc=0
  want_sri=$(tarball_integrity "$file") || return 2
  want_sha512=$(tarball_sha512_hex "$file") || return 2
  npm view --prefer-online "$name@$OPENCODE_VERSION" --json > "$work/view.out" 2> "$work/view.err" || rc=$?
  if [ "$rc" -ne 0 ]; then
    err_msg=$(cat "$work/view.err" "$work/view.out" 2>/dev/null || true)
    if is_not_found_npm_error "$err_msg"; then
      return 1
    fi
    if is_permanent_npm_error "$err_msg"; then
      echo "::error::Permanent npm view error for $name@$OPENCODE_VERSION: $err_msg" >&2
      return 2
    fi
    if is_transient_npm_error "$err_msg"; then
      echo "::warning::Transient npm view error for $name@$OPENCODE_VERSION (exit $rc)" >&2
      return 3
    fi
    echo "::error::Unexpected npm view error for $name@$OPENCODE_VERSION (exit $rc): $err_msg" >&2
    return 2
  fi
  if [ ! -s "$work/view.out" ]; then
    return 1
  fi
  att_url=$(jq -er --arg v "$OPENCODE_VERSION" --arg sri "$want_sri" \
    'select((type == "object") and (.version == $v) and (.dist.integrity == $sri) and
      ((.dist.attestations | type == "object") and
       ((.dist.attestations.provenance.predicateType // "") == "https://slsa.dev/provenance/v1") and
       ((.dist.attestations.url // "") | type == "string" and startswith("https://registry.npmjs.org/-/npm/v1/attestations/"))))
     | .dist.attestations.url' "$work/view.out" 2>/dev/null) || {
    echo "::error::$name@$OPENCODE_VERSION already exists on npm but failed dist.integrity or provenance metadata check" >&2
    return 2
  }
  att_status=$(curl -sS --connect-timeout 15 --max-time 30 -w '%{http_code}' "$att_url" -o "$work/attestations.json") || att_rc=$?
  if [ "$att_rc" -ne 0 ]; then
    echo "::warning::Transient error fetching npm attestation bundle for $name@$OPENCODE_VERSION (curl exit $att_rc)" >&2
    return 3
  fi
  case "$att_status" in
    429|5[0-9][0-9])
      echo "::warning::Transient HTTP $att_status fetching npm attestation bundle for $name@$OPENCODE_VERSION" >&2
      return 3
      ;;
    200) ;;
    *)
      echo "::error::Failed to fetch npm attestation bundle for $name@$OPENCODE_VERSION (HTTP $att_status)" >&2
      return 2
      ;;
  esac
  if jq -e --arg sha512 "$want_sha512" \
    '(.attestations | type == "array") and
     ([.attestations[] | select(.predicateType == "https://slsa.dev/provenance/v1") |
       (.bundle.dsseEnvelope.signatures | type == "array" and length > 0) and
       ((.bundle.dsseEnvelope.payload // "") | type == "string" and length > 0) and
       ((.bundle.dsseEnvelope.payload | @base64d | fromjson) |
         (.predicateType == "https://slsa.dev/provenance/v1") and
         (.subject | type == "array" and length > 0) and
         (.subject[0].digest.sha512 == $sha512) and
         (.predicate.buildDefinition.externalParameters.workflow.repository == "https://github.com/anomalyco/opencode") and
         (.predicate.buildDefinition.externalParameters.workflow.path == ".github/workflows/release.yml"))] | any)' \
    "$work/attestations.json" > /dev/null 2>&1; then
    return 0
  fi
  echo "::error::$name@$OPENCODE_VERSION already exists on npm but attestation payload failed subject/workflow verification" >&2
  return 2
}

publish_one() {
  local name=$1 file=$2 work
  work=$(mktemp -d) || die "Failed to create temporary directory for $name"
  (
    trap 'rm -rf "$work"' EXIT
    cd "$work"
    if ! dry_run; then
      local pre_rc=0
      verify_published "$name" "$file" "$work" || pre_rc=$?
      if [ "$pre_rc" -eq 0 ]; then
        echo "already published $name@$OPENCODE_VERSION (integrity and provenance attestation verified)"
        exit 0
      fi
      if [ "$pre_rc" -eq 2 ]; then
        exit 1
      fi
    fi
    local err="" rc=0
    err=$(npm publish "$file" --cache "$work/cache" ${flags[@]+"${flags[@]}"} 2>&1) || rc=$?
    if [ -n "$err" ]; then printf '%s\n' "$err" >&2; fi
    if [ "$rc" -eq 0 ]; then exit 0; fi
    if dry_run; then exit 1; fi
    if ! is_transient_npm_error "$err"; then
      echo "::error::Non-transient npm publish failure for $name@$OPENCODE_VERSION (not retrying)" >&2
      exit 1
    fi
    sleep 3
    local check_rc=0
    verify_published "$name" "$file" "$work" || check_rc=$?
    if [ "$check_rc" -eq 0 ]; then
      echo "published $name@$OPENCODE_VERSION (integrity and provenance attestation verified after transient error)"
      exit 0
    fi
    if [ "$check_rc" -eq 2 ]; then
      exit 1
    fi
    local retry_err="" retry_rc=0
    retry_err=$(npm publish "$file" --cache "$work/cache-retry" ${flags[@]+"${flags[@]}"} 2>&1) || retry_rc=$?
    if [ -n "$retry_err" ]; then printf '%s\n' "$retry_err" >&2; fi
    if [ "$retry_rc" -eq 0 ]; then exit 0; fi
    local post_rc=0
    verify_published "$name" "$file" "$work" || post_rc=$?
    if [ "$post_rc" -eq 0 ]; then
      echo "published $name@$OPENCODE_VERSION (integrity and provenance attestation verified after retry)"
      exit 0
    fi
    exit 1
  )
}

publish() {
  local -a pids=()
  local failed=false name file pid
  while IFS=$'\t' read -r name file; do
    [ -n "$name" ] || continue
    publish_one "$name" "$file" &
    pids+=("$!")
    if [ "${#pids[@]}" -ge 5 ]; then
      for pid in ${pids[@]+"${pids[@]}"}; do wait "$pid" || failed=true; done
      pids=()
      [ "$failed" = false ] || die "npm publish failed"
    fi
  done < "$1"
  for pid in ${pids[@]+"${pids[@]}"}; do wait "$pid" || failed=true; done
  [ "$failed" = false ] || die "npm publish failed"
}

# npm publish returns while the registry is still processing the version: a large platform tarball can take ten
# minutes to become available, and versions appear out of publish order. A wrapper published in that window makes
# its postinstall fail with ETARGET, and rolling the dist-tag back does not repair an install that already failed,
# so wait for every other package to resolve at this version before publishing the wrappers.
wait_for_registry() {
  if dry_run; then return; fi
  local -a pending=() next_pending=() pids=()
  local name _file attempt idx pid ok_dir worker_failed
  while IFS=$'\t' read -r name _file; do
    [ -n "$name" ] && pending+=("$name")
  done < "$1"
  [ "${#pending[@]}" -gt 0 ] || die "Expected at least one non-wrapper package in $1"
  [ "${#pending[@]}" -eq "$expected_non_wrappers" ] || die "Expected $expected_non_wrappers non-wrapper package(s) in $1, found ${#pending[@]}"
  ok_dir=$(mktemp -d) || die "Failed to create temporary directory for registry polling"
  for attempt in $(seq 1 180); do
    rm -f "$ok_dir"/*
    pids=()
    worker_failed=false
    for idx in "${!pending[@]}"; do
      name=${pending[$idx]}
      (
        out_file="$ok_dir/$idx.out"
        err_file="$ok_dir/$idx.err"
        rc=0
        npm view --prefer-online "$name@$OPENCODE_VERSION" version > "$out_file" 2> "$err_file" || rc=$?
        if [ "$rc" -eq 0 ]; then
          got_ver=$(tr -d ' \t\r\n' < "$out_file")
          if [ "$got_ver" = "$OPENCODE_VERSION" ]; then
            : > "$ok_dir/$idx" || exit 1
          fi
          exit 0
        fi
        err_msg=$(cat "$err_file" "$out_file" 2>/dev/null || true)
        if is_not_found_npm_error "$err_msg" || is_transient_npm_error "$err_msg"; then
          exit 0
        fi
        printf '::error::Unexpected npm view error for %s@%s (exit %d): %s\n' "$name" "$OPENCODE_VERSION" "$rc" "$err_msg" >&2
        exit 1
      ) &
      pids+=("$!")
      if [ "${#pids[@]}" -ge 8 ]; then
        for pid in ${pids[@]+"${pids[@]}"}; do wait "$pid" || worker_failed=true; done
        pids=()
      fi
    done
    for pid in ${pids[@]+"${pids[@]}"}; do wait "$pid" || worker_failed=true; done
    if [ "$worker_failed" != false ]; then
      rm -rf "$ok_dir"
      die "Unexpected error while polling npm registry"
    fi
    next_pending=()
    for idx in "${!pending[@]}"; do
      if [ ! -f "$ok_dir/$idx" ]; then
        next_pending+=("${pending[$idx]}")
      fi
    done
    pending=(${next_pending[@]+"${next_pending[@]}"})
    if [ "${#pending[@]}" -eq 0 ]; then
      rm -rf "$ok_dir"
      return 0
    fi
    if [ "$attempt" = 180 ]; then
      rm -rf "$ok_dir"
      die "${pending[0]}@$OPENCODE_VERSION did not appear in the registry (${#pending[@]} remaining)"
    fi
    echo "waiting for ${#pending[@]} package(s): ${pending[0]}@$OPENCODE_VERSION"
    sleep 10
  done
}

publish "$packages"
wait_for_registry "$packages"
publish "$wrappers"
