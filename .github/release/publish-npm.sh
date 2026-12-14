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

is_transient_npm_error() {
  printf '%s\n' "$1" | grep -Eiq     'ECONNRESET|ETIMEDOUT|ESOCKETTIMEDOUT|EAI_AGAIN|ENOTFOUND|ECONNREFUSED|EPIPE|ERR_SOCKET_TIMEOUT|FetchError|socket hang up|network timeout|E429|429 Too Many Requests|status code:? 429|HTTP 429|E5[0-9]{2}|50[0234] |status code:? 5[0-9]{2}|HTTP 5[0-9]{2}|Internal Server Error|Bad Gateway|Service Unavailable|Gateway Timeout'
}

# Verifies an already-published version on npm against the local tarball.
# Returns: 0 = exact dist.integrity + provenance match; 1 = not published (404/empty);
# 2 = published but integrity or provenance mismatch/missing (fail closed); 3 = transient view error.
verify_published() {
  local name=$1 file=$2 work=$3 want_sri rc=0 err_msg=""
  want_sri=$(tarball_integrity "$file") || return 2
  npm view --prefer-online "$name@$OPENCODE_VERSION" --json > "$work/view.out" 2> "$work/view.err" || rc=$?
  if [ "$rc" -ne 0 ]; then
    err_msg=$(cat "$work/view.err" "$work/view.out" 2>/dev/null || true)
    if [[ "$err_msg" == *E404* || "$err_msg" == *"404 Not Found"* || "$err_msg" == *"is not in this registry"* || "$err_msg" == *"No match found for version"* ]]; then
      return 1
    fi
    return 3
  fi
  if [ ! -s "$work/view.out" ]; then
    return 1
  fi
  if jq -e --arg v "$OPENCODE_VERSION" --arg sri "$want_sri"     '(type == "object") and (.version == $v) and (.dist.integrity == $sri) and
     ((.dist.attestations | type == "object") and
      ((.dist.attestations.url // "") | type == "string" and length > 0) and
      ((.dist.attestations.provenance.predicateType // "") | type == "string" and length > 0))'     "$work/view.out" > /dev/null 2>&1; then
    return 0
  fi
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
        echo "already published $name@$OPENCODE_VERSION (integrity and provenance verified)"
        exit 0
      fi
      if [ "$pre_rc" -eq 2 ]; then
        echo "::error::$name@$OPENCODE_VERSION already exists on npm but failed integrity/provenance verification" >&2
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
      echo "published $name@$OPENCODE_VERSION (integrity and provenance verified after transient error)"
      exit 0
    fi
    if [ "$check_rc" -eq 2 ]; then
      echo "::error::$name@$OPENCODE_VERSION failed integrity/provenance verification after transient error" >&2
      exit 1
    fi
    local retry_err="" retry_rc=0
    retry_err=$(npm publish "$file" --cache "$work/cache-retry" ${flags[@]+"${flags[@]}"} 2>&1) || retry_rc=$?
    if [ -n "$retry_err" ]; then printf '%s\n' "$retry_err" >&2; fi
    if [ "$retry_rc" -eq 0 ]; then exit 0; fi
    local post_rc=0
    verify_published "$name" "$file" "$work" || post_rc=$?
    if [ "$post_rc" -eq 0 ]; then
      echo "published $name@$OPENCODE_VERSION (integrity and provenance verified after retry)"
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
        if [[ "$err_msg" == *E404* || "$err_msg" == *"404 Not Found"* || "$err_msg" == *"is not in this registry"* || "$err_msg" == *"No match found for version"* ]] || is_transient_npm_error "$err_msg"; then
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
