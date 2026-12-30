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
for lib in schema codemode theme util protocol client plugin plugin-browser core simulation server sdk ui; do expected="$expected @opencode/$lib"; done
if [ "$OPENCODE_CHANNEL" != latest ]; then
  # Preview channels still publish @opencode/ai at 0.0.0-<channel>-<run>; stable releases use release-ai.yml.
  expected="$expected @opencode/ai @opencode/cli-node"
  for target in linux-arm64 linux-x64 darwin-arm64 windows-arm64 windows-x64; do expected="$expected @opencode/cli-node-$target"; done
fi

shopt -s nullglob
if ! dry_run; then
  # Fetch the Sigstore trusted root once before fanning out: parallel `gh attestation verify`
  # processes on a cold runner otherwise race on gh's shared local TUF cache and fail with
  # "public good verifier is not available (initialization may have failed)".
  trusted_root=$(mktemp) || die "Failed to create temporary file"
  for attempt in 1 2 3; do
    if gh attestation trusted-root > "$trusted_root" && [ -s "$trusted_root" ]; then break; fi
    [ "$attempt" -lt 3 ] || die "Failed to fetch Sigstore trusted root"
    sleep "$attempt"
  done
  verify_attestation() {
    local file=$1 attempt
    for attempt in 1 2 3; do
      if gh attestation verify "$file" --repo anomalyco/opencode --signer-workflow anomalyco/opencode/.github/workflows/release.yml --custom-trusted-root "$trusted_root" > /dev/null; then
        return 0
      fi
      [ "$attempt" -lt 3 ] || return 1
      sleep "$attempt"
    done
  }
  pids=()
  for dir in "$npm_dir" "$@"; do
    for file in "$dir"/*.tgz; do
      verify_attestation "$file" &
      pids+=("$!")
      if [ "${#pids[@]}" -ge 8 ]; then
        for pid in ${pids[@]+"${pids[@]}"}; do wait "$pid" || die "Attestation verification failed"; done
        pids=()
      fi
    done
  done
  for pid in ${pids[@]+"${pids[@]}"}; do wait "$pid" || die "Attestation verification failed"; done
  rm -f "$trusted_root"
fi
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

publish_one() {
  local name=$1 file=$2 work local_integrity remote_integrity attempt
  work=$(mktemp -d) || die "Failed to create temporary directory for $name"
  local_integrity="sha512-$(openssl dgst -sha512 -binary "$file" | base64 | tr -d '\r\n')"
  (
    trap 'rm -rf "$work"' EXIT
    cd "$work"
    for attempt in 1 2 3; do
      if ! dry_run && npm view --prefer-online "$name@$OPENCODE_VERSION" version > /dev/null 2>&1; then
        remote_integrity=$(npm view --prefer-online "$name@$OPENCODE_VERSION" dist.integrity 2>/dev/null | tr -d ' \t\r\n')
        [ "$remote_integrity" = "$local_integrity" ] ||
          die "$name@$OPENCODE_VERSION already published with mismatched integrity (remote=${remote_integrity:-missing}, local=$local_integrity)"
        echo "already published $name@$OPENCODE_VERSION (integrity verified)"
        exit 0
      fi
      if npm publish "$file" --cache "$work/cache" ${flags[@]+"${flags[@]}"}; then
        exit 0
      fi
      [ "$attempt" -lt 3 ] || exit 1
      echo "::warning::npm publish attempt $attempt failed for $name@$OPENCODE_VERSION; retrying" >&2
      sleep $((attempt * 5))
    done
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
  local name _file attempt idx pid ok_dir
  while IFS=$'\t' read -r name _file; do
    [ -n "$name" ] && pending+=("$name")
  done < "$1"
  [ "${#pending[@]}" -gt 0 ] || die "Expected at least one non-wrapper package in $1"
  [ "${#pending[@]}" -eq "$expected_non_wrappers" ] || die "Expected $expected_non_wrappers non-wrapper package(s) in $1, found ${#pending[@]}"
  ok_dir=$(mktemp -d) || die "Failed to create temporary directory for registry polling"
  trap 'rm -rf "$ok_dir"' RETURN
  for attempt in $(seq 1 240); do
    rm -f "$ok_dir"/*
    pids=()
    for idx in "${!pending[@]}"; do
      name=${pending[$idx]}
      (
        if [ "$(npm view --prefer-online "$name@$OPENCODE_VERSION" version 2>/dev/null | tr -d ' \t\r\n')" = "$OPENCODE_VERSION" ]; then
          : > "$ok_dir/$idx"
        fi
      ) &
      pids+=("$!")
      if [ "${#pids[@]}" -ge 8 ]; then
        for pid in ${pids[@]+"${pids[@]}"}; do wait "$pid" || true; done
        pids=()
      fi
    done
    for pid in ${pids[@]+"${pids[@]}"}; do wait "$pid" || true; done
    next_pending=()
    for idx in "${!pending[@]}"; do
      if [ ! -f "$ok_dir/$idx" ]; then
        next_pending+=("${pending[$idx]}")
      fi
    done
    pending=(${next_pending[@]+"${next_pending[@]}"})
    if [ "${#pending[@]}" -eq 0 ]; then
      return 0
    fi
    if [ "$attempt" = 240 ]; then
      die "${pending[0]}@$OPENCODE_VERSION did not appear in the registry (${#pending[@]} remaining)"
    fi
    echo "waiting for ${#pending[@]} package(s): ${pending[0]}@$OPENCODE_VERSION"
    sleep 15
  done
}

publish "$packages"
wait_for_registry "$packages"
publish "$wrappers"
