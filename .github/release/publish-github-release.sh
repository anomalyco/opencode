#!/usr/bin/env bash
# publish-github-release.sh [<dir>...]: attaches the CLI archives and desktop builds in the given
# artifact dirs, plus a verified SHA256SUMS (computed outside the asset directory so SHA256SUMS
# never hashes itself), to the v<version> GitHub release with OPENCODE_RELEASE_NOTES.
# Immutable releases lock assets once published, so assets go to a draft first:
# - OPENCODE_LEAVE_DRAFT=true: uploads the 12 CLI archives + SHA256SUMS and leaves v<version> in
#   draft so a follow-up mode=desktop-recovery run can attach missing desktop assets before finalizing.
# - OPENCODE_RECOVERY_ATTACH=true: attaches desktop assets to an existing draft v<version> (or
#   creates the draft if 404, never mutating an already-finalized release), backfills & SHA-256-verifies
#   any missing CLI archives from latest/cli/opencode, rebuilds & validates combined SHA256SUMS across
#   all 12 CLI + 20 desktop assets, and finalizes the release (--draft=false --latest=true).
# - OPENCODE_FETCH_PUBLISHED_DESKTOP=true (with OPENCODE_RECOVERY_ATTACH=true): attach-only recovery
#   that downloads and SHA-256-verifies all 20 published desktop archives (+ optional .AppImage.zsync)
#   directly from latest/desktop/opencode metadata.files without rebuilding or re-POSTing.
. "$(dirname "$0")/lib.sh"

readonly EXPECTED_CLI_ASSETS=(
  opencode-linux-arm64.tar.gz
  opencode-linux-x64.tar.gz
  opencode-linux-x64-baseline.tar.gz
  opencode-linux-arm64-musl.tar.gz
  opencode-linux-x64-musl.tar.gz
  opencode-linux-x64-baseline-musl.tar.gz
  opencode-darwin-arm64.zip
  opencode-darwin-x64.zip
  opencode-darwin-x64-baseline.zip
  opencode-windows-arm64.zip
  opencode-windows-x64.zip
  opencode-windows-x64-baseline.zip
)

readonly EXPECTED_DESKTOP_ASSETS=(
  opencode-desktop-mac-arm64.zip
  opencode-desktop-mac-arm64.tar.zst
  opencode-desktop-mac-arm64.dmg
  opencode-desktop-mac-x64.zip
  opencode-desktop-mac-x64.tar.zst
  opencode-desktop-mac-x64.dmg
  opencode-desktop-win-x64.zip
  opencode-desktop-win-x64.tar.zst
  opencode-desktop-win-x64.exe
  opencode-desktop-win-arm64.zip
  opencode-desktop-win-arm64.tar.zst
  opencode-desktop-win-arm64.exe
  opencode-desktop-linux-x86_64.tar.zst
  opencode-desktop-linux-x86_64.AppImage
  opencode-desktop-linux-amd64.deb
  opencode-desktop-linux-x86_64.rpm
  opencode-desktop-linux-arm64.tar.zst
  opencode-desktop-linux-arm64.AppImage
  opencode-desktop-linux-arm64.deb
  opencode-desktop-linux-aarch64.rpm
)

readonly OPTIONAL_ZSYNC_ASSETS=(
  opencode-desktop-linux-x86_64.AppImage.zsync
  opencode-desktop-linux-arm64.AppImage.zsync
)

UPDATE_BASE_URL=${OPENCODE_UPDATE_BASE_URL:-https://opencode.ai/update}
UPDATE_BASE_URL=${UPDATE_BASE_URL%/}
case "$UPDATE_BASE_URL" in
  https://opencode.ai/update | http://127.0.0.1:*) ;;
  *) die "Unsupported OPENCODE_UPDATE_BASE_URL: $UPDATE_BASE_URL" ;;
esac

work=$(mktemp -d)
assets="$work/assets"
mkdir -p "$assets"
trap 'rm -rf "$work"' EXIT

for dir in "$@"; do
  [ -n "$dir" ] || continue
  find "$dir" -maxdepth 1 -type f \( -name 'opencode-*.zip' -o -name 'opencode-*.tar.gz' -o -name 'opencode-desktop-*' \) \
    ! -name '*.tgz' ! -name '*.app.tar' -exec cp {} "$assets/" \;
done

printf '%s\n' "${OPENCODE_RELEASE_NOTES:-}" > "$work/notes.md"
tag="v$OPENCODE_VERSION"

check_file_url_allowlist() {
  local name=$1 url=$2 hash=$3 kind=$4 origin
  if [ "$kind" = desktop ]; then
    if [ "$url" = "https://opencode.ai/files/bin/$OPENCODE_VERSION/$hash/$name" ] ||
       [ "$url" = "https://opencode.ai/files/bin/$OPENCODE_VERSION/$name" ]; then
      return 0
    fi
  else
    if [ "$url" = "https://opencode.ai/files/bin/$OPENCODE_VERSION/$name" ] ||
       [ "$url" = "https://opencode.ai/files/bin/$OPENCODE_VERSION/$hash/$name" ]; then
      return 0
    fi
  fi
  if [[ "$UPDATE_BASE_URL" == http://127.0.0.1:* ]]; then
    origin=$(printf '%s' "$UPDATE_BASE_URL" | sed -E 's|^(http://127\.0\.0\.1:[0-9]+).*|\1|')
    if [ "$url" = "$origin/files/bin/$OPENCODE_VERSION/$hash/$name" ] ||
       [ "$url" = "$origin/files/bin/$OPENCODE_VERSION/$name" ]; then
      return 0
    fi
  fi
  die "Unexpected published $kind URL '$url' for $name."
}

download_verified_from_metadata() {
  local meta_file=$1 name=$2 kind=$3 entry url expected_sha expected_size tmp_dl actual_size actual_sha
  entry=$(jq -c --arg n "$name" '.metadata.files[$n] // empty' "$meta_file")
  [ -n "$entry" ] || die "Published $kind metadata for $OPENCODE_VERSION lacks '$name'."
  url=$(jq -er '.url' <<< "$entry")
  expected_sha=$(jq -er '.sha256' <<< "$entry")
  expected_size=$(jq -er '.size' <<< "$entry")
  [[ "$expected_sha" =~ ^[0-9a-f]{64}$ ]] || die "Invalid $kind sha256 '$expected_sha' for $name."
  [[ "$expected_size" =~ ^[1-9][0-9]*$ ]] || die "Invalid $kind size '$expected_size' for $name."
  check_file_url_allowlist "$name" "$url" "$expected_sha" "$kind"
  tmp_dl="$work/dl-$name"
  curl -fsSL --retry 3 --connect-timeout 15 --max-time 600 -o "$tmp_dl" "$url" ||
    die "Could not download published $kind asset $name from $url."
  actual_size=$(size "$tmp_dl")
  [ "$actual_size" = "$expected_size" ] ||
    die "Downloaded $kind asset $name size $actual_size != expected $expected_size."
  actual_sha=$(sha256 "$tmp_dl" | cut -c1-64)
  [ "$actual_sha" = "$expected_sha" ] ||
    die "Downloaded $kind asset $name sha256 '$actual_sha' != expected '$expected_sha'."
  mv -f "$tmp_dl" "$assets/$name"
}

validate_sums_file() {
  local sums_file=$1 expect_desktop=$2 dupes name
  [ -s "$sums_file" ] || die "Generated SHA256SUMS is empty."
  # Every line must be `<64-hex>  <basename>` with no self-entry for SHA256SUMS.
  while IFS= read -r line; do
    [[ "$line" =~ ^[0-9a-f]{64}\ \ [^/[:space:]]+$ ]] || die "Malformed SHA256SUMS line: '$line'"
    name=${line:66}
    [ "$name" != SHA256SUMS ] || die "SHA256SUMS must never hash itself."
  done < "$sums_file"
  dupes=$(awk '{print $2}' "$sums_file" | LC_ALL=C sort | uniq -d)
  [ -z "$dupes" ] || die "Duplicate entries in SHA256SUMS: $dupes"
  for name in "${EXPECTED_CLI_ASSETS[@]}"; do
    grep -Fq "  $name" "$sums_file" || die "SHA256SUMS is missing expected CLI archive '$name'."
  done
  if [ "$expect_desktop" = true ]; then
    for name in "${EXPECTED_DESKTOP_ASSETS[@]}"; do
      grep -Fq "  $name" "$sums_file" || die "SHA256SUMS is missing expected desktop archive '$name'."
    done
  fi
}

preserved_cli_sums="$work/preserved-cli.sums"
: > "$preserved_cli_sums"
release_exists=false
expect_desktop=${OPENCODE_EXPECT_DESKTOP:-false}

if [ "${OPENCODE_RECOVERY_ATTACH:-false}" = true ]; then
  expect_desktop=true

  # Attach-only recovery: download and SHA-256-verify all 20 published desktop archives (+ optional .zsync).
  if [ "${OPENCODE_FETCH_PUBLISHED_DESKTOP:-false}" = true ]; then
    desktop_meta="$work/desktop-live.json"
    d_status=$(curl -sS --retry 3 --connect-timeout 15 --max-time 30 -w '%{http_code}' \
      "$UPDATE_BASE_URL/api/latest/desktop/opencode" -o "$desktop_meta") ||
      die "Could not fetch published desktop metadata from $UPDATE_BASE_URL."
    [ "$d_status" = 200 ] || die "Published desktop metadata answered HTTP $d_status."
    live_desktop_ver=$(jq -r '.version // ""' "$desktop_meta")
    [ "$live_desktop_ver" = "$OPENCODE_VERSION" ] ||
      die "Published latest desktop version '$live_desktop_ver' != expected '$OPENCODE_VERSION'."
    for name in "${EXPECTED_DESKTOP_ASSETS[@]}"; do
      download_verified_from_metadata "$desktop_meta" "$name" desktop
    done
    for name in "${OPTIONAL_ZSYNC_ASSETS[@]}"; do
      if jq -e --arg n "$name" '.metadata.files[$n] | type == "object"' "$desktop_meta" > /dev/null; then
        download_verified_from_metadata "$desktop_meta" "$name" desktop
      fi
    done
  fi

  existing_names=""
  if ! dry_run; then
    rel_json="$work/release.json"
    rel_err="$work/release.err"
    if gh release view "$tag" --json isDraft,assets > "$rel_json" 2> "$rel_err"; then
      is_draft=$(jq -r '.isDraft // ""' "$rel_json")
      [ "$is_draft" = true ] ||
        die "GitHub release $tag is not a draft (isDraft='$is_draft'); cannot attach recovery desktop assets to an already-finalized immutable release."
      release_exists=true
      existing_names=$(jq -r '.assets[].name' "$rel_json")
    elif grep -qi 'release not found' "$rel_err"; then
      release_exists=false
    else
      die "Could not inspect GitHub release $tag: $(cat "$rel_err")"
    fi
  fi

  existing_cli_sums="$work/existing-cli.sums"
  : > "$existing_cli_sums"
  if [ "$release_exists" = true ] && grep -Fxq 'SHA256SUMS' <<< "$existing_names"; then
    mkdir -p "$work/existing"
    gh release download "$tag" --pattern 'SHA256SUMS' --dir "$work/existing" ||
      die "Failed to download existing SHA256SUMS from draft release $tag."
    [ -s "$work/existing/SHA256SUMS" ] || die "Downloaded SHA256SUMS from draft release $tag is empty."
    grep -Ev '  (opencode-desktop-|SHA256SUMS$)' "$work/existing/SHA256SUMS" > "$existing_cli_sums" || true
  fi

  missing_cli=()
  for name in "${EXPECTED_CLI_ASSETS[@]}"; do
    if [ -f "$assets/$name" ]; then
      continue
    fi
    if [ "$release_exists" = true ] && grep -Fxq "$name" <<< "$existing_names" &&
       grep -Eq "^[0-9a-f]{64}  ${name//./\\.}$" "$existing_cli_sums"; then
      grep -E "^[0-9a-f]{64}  ${name//./\\.}$" "$existing_cli_sums" | head -n1 >> "$preserved_cli_sums"
    else
      missing_cli+=("$name")
    fi
  done

  if [ "${#missing_cli[@]}" -gt 0 ]; then
    cli_meta="$work/cli-live.json"
    c_status=$(curl -sS --retry 3 --connect-timeout 15 --max-time 30 -w '%{http_code}' \
      "$UPDATE_BASE_URL/api/latest/cli/opencode" -o "$cli_meta") ||
      die "Could not fetch published CLI metadata from $UPDATE_BASE_URL to backfill missing CLI assets."
    [ "$c_status" = 200 ] || die "Published CLI metadata answered HTTP $c_status."
    live_cli_ver=$(jq -r '.version // ""' "$cli_meta")
    [ "$live_cli_ver" = "$OPENCODE_VERSION" ] ||
      die "Published latest CLI version '$live_cli_ver' != expected '$OPENCODE_VERSION'; refusing to backfill mismatched CLI archives."
    for name in "${missing_cli[@]}"; do
      echo "Backfilling missing CLI asset $name from published $OPENCODE_VERSION metadata..." >&2
      download_verified_from_metadata "$cli_meta" "$name" cli
    done
  fi
else
  if ls "$assets"/opencode-desktop-* > /dev/null 2>&1; then
    expect_desktop=true
  fi
fi

# Always write SHA256SUMS outside $assets first so `sha256 -- *` never hashes SHA256SUMS itself.
sums_tmp="$work/SHA256SUMS"
{
  if [ -s "$preserved_cli_sums" ]; then
    cat "$preserved_cli_sums"
  fi
  (
    cd "$assets"
    shopt -s nullglob
    files=(*)
    [ "${#files[@]}" -gt 0 ] || die "No release assets staged in $assets."
    sha256 -- "${files[@]}" | sed 's/^\([0-9a-f]\{64\}\) \*/\1  /'
  )
} | LC_ALL=C sort -k2,2 > "$sums_tmp"

validate_sums_file "$sums_tmp" "$expect_desktop"
mv "$sums_tmp" "$assets/SHA256SUMS"
cat "$assets/SHA256SUMS"

if dry_run; then exit 0; fi

# Stable releases become GitHub's Latest release; pr builds never do.
latest=false
if [ "$OPENCODE_CHANNEL" = latest ]; then latest=true; fi

if [ "${OPENCODE_RECOVERY_ATTACH:-false}" = true ]; then
  if [ "$release_exists" != true ]; then
    gh release create "$tag" --draft --verify-tag --latest=false --title "$tag" --notes-file "$work/notes.md"
  fi
else
  gh release view "$tag" > /dev/null 2>&1 ||
    gh release create "$tag" --draft --verify-tag --latest=false --title "$tag" --notes-file "$work/notes.md"
fi

gh release upload "$tag" "$assets"/* --clobber

if [ "${OPENCODE_LEAVE_DRAFT:-false}" = true ]; then
  echo "::warning::Left GitHub release $tag as a draft (CLI assets uploaded) because desktop assets were not complete; run mode=desktop-recovery to attach desktop assets and finalize." >&2
  exit 0
fi

gh release edit "$tag" --draft=false --latest="$latest"
