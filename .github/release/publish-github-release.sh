#!/usr/bin/env bash
# publish-github-release.sh [<dir>...]: attaches the CLI archives and desktop builds in the given
# artifact dirs, plus a verified SHA256SUMS (computed outside the asset directory so SHA256SUMS
# never hashes itself), to the v<version> GitHub release with OPENCODE_RELEASE_NOTES.
# Immutable releases lock assets once published, so assets go to a draft first:
# - OPENCODE_LEAVE_DRAFT=true: uploads the 12 CLI archives + SHA256SUMS and leaves v<version> in
#   draft so a follow-up mode=desktop-recovery run can attach missing desktop assets before finalizing.
# - OPENCODE_RECOVERY_ATTACH=true: inspects v<version> with contents: write (refusing if already
#   finalized isDraft=false, or attaching/creating a draft if draft or 404), verifies all 12 draft
#   CLI archives against live latest/cli/opencode metadata.files (state=="uploaded", exact size, and
#   matching sha256; downloading/hashing any asset lacking API digest and backfilling any missing,
#   corrupt, or mismatched CLI archive), rebuilds & validates combined SHA256SUMS strictly from
#   verified digests across all 12 CLI + 20 desktop assets, and finalizes (--draft=false --latest=true).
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
  local sums_file=$1 expect_desktop=$2 names dupes name
  [ -s "$sums_file" ] || die "Generated SHA256SUMS is empty."
  # Every line must be `<64-hex>  <basename>` with no self-entry for SHA256SUMS.
  while IFS= read -r line; do
    [[ "$line" =~ ^[0-9a-f]{64}\ \ [^/[:space:]]+$ ]] || die "Malformed SHA256SUMS line: '$line'"
    name=${line:66}
    [ "$name" != SHA256SUMS ] || die "SHA256SUMS must never hash itself."
  done < "$sums_file"
  names=$(awk '{print $2}' "$sums_file")
  dupes=$(printf '%s\n' "$names" | LC_ALL=C sort | uniq -d)
  [ -z "$dupes" ] || die "Duplicate entries in SHA256SUMS: $dupes"
  for name in "${EXPECTED_CLI_ASSETS[@]}"; do
    grep -Fxq "$name" <<< "$names" || die "SHA256SUMS is missing expected CLI archive '$name'."
  done
  if [ "$expect_desktop" = true ]; then
    for name in "${EXPECTED_DESKTOP_ASSETS[@]}"; do
      grep -Fxq "$name" <<< "$names" || die "SHA256SUMS is missing expected desktop archive '$name'."
    done
  fi
}

preserved_cli_sums="$work/preserved-cli.sums"
: > "$preserved_cli_sums"
release_exists=false
expect_desktop=${OPENCODE_EXPECT_DESKTOP:-false}

if [ "${OPENCODE_RECOVERY_ATTACH:-false}" = true ]; then
  expect_desktop=true

  # Inspect v<version> FIRST (with contents: write) so an already-finalized release fails fast
  # before downloading any desktop or CLI recovery assets.
  rel_json="$work/release.json"
  if ! dry_run; then
    rel_err="$work/release.err"
    if gh release view "$tag" --json isDraft,assets > "$rel_json" 2> "$rel_err"; then
      is_draft=$(jq -r '.isDraft // ""' "$rel_json")
      [ "$is_draft" = true ] ||
        die "GitHub release $tag is not a draft (isDraft='$is_draft'); cannot attach recovery desktop assets to an already-finalized immutable release."
      release_exists=true
    elif grep -qi 'release not found' "$rel_err"; then
      release_exists=false
    else
      die "Could not inspect GitHub release $tag: $(cat "$rel_err")"
    fi
  fi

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

  # Always verify all 12 CLI assets against authoritative live latest/cli/opencode metadata.files.
  # Never trust an unverified draft SHA256SUMS file: require state == "uploaded", exact byte size,
  # and matching sha256 (downloading & hashing any draft asset lacking an API digest), or backfill
  # missing/corrupt/mismatched assets from latest/cli/opencode.
  cli_meta="$work/cli-live.json"
  c_status=$(curl -sS --retry 3 --connect-timeout 15 --max-time 30 -w '%{http_code}' \
    "$UPDATE_BASE_URL/api/latest/cli/opencode" -o "$cli_meta") ||
    die "Could not fetch published CLI metadata from $UPDATE_BASE_URL to verify draft CLI assets."
  [ "$c_status" = 200 ] || die "Published CLI metadata answered HTTP $c_status."
  live_cli_ver=$(jq -r '.version // ""' "$cli_meta")
  [ "$live_cli_ver" = "$OPENCODE_VERSION" ] ||
    die "Published latest CLI version '$live_cli_ver' != expected '$OPENCODE_VERSION'; refusing to verify/backfill mismatched CLI archives."

  for name in "${EXPECTED_CLI_ASSETS[@]}"; do
    cli_entry=$(jq -c --arg n "$name" '.metadata.files[$n] // empty' "$cli_meta")
    [ -n "$cli_entry" ] || die "Published cli metadata for $OPENCODE_VERSION lacks '$name'."
    expected_sha=$(jq -er '.sha256' <<< "$cli_entry")
    expected_size=$(jq -er '.size' <<< "$cli_entry")
    [[ "$expected_sha" =~ ^[0-9a-f]{64}$ ]] || die "Invalid cli sha256 '$expected_sha' for $name."
    [[ "$expected_size" =~ ^[1-9][0-9]*$ ]] || die "Invalid cli size '$expected_size' for $name."

    if [ -f "$assets/$name" ]; then
      local_size=$(size "$assets/$name")
      [ "$local_size" = "$expected_size" ] ||
        die "Staged CLI asset $name size $local_size != published $expected_size."
      local_sha=$(sha256 "$assets/$name" | cut -c1-64)
      [ "$local_sha" = "$expected_sha" ] ||
        die "Staged CLI asset $name sha256 '$local_sha' != published '$expected_sha'."
      continue
    fi

    verified=false
    if [ "$release_exists" = true ]; then
      asset_json=$(jq -c --arg n "$name" '
        [(.assets // [])[] | select(.name == $n)]
        | if length == 1 then .[0] else empty end
      ' "$rel_json")
      if [ -n "$asset_json" ]; then
        asset_state=$(jq -r '.state // ""' <<< "$asset_json")
        asset_size=$(jq -r '.size // ""' <<< "$asset_json")
        asset_digest=$(jq -r '.digest // ""' <<< "$asset_json")
        if [ "$asset_state" = uploaded ] && [ "$asset_size" = "$expected_size" ]; then
          if [[ "$asset_digest" =~ ^sha256:([0-9a-fA-F]{64})$ ]]; then
            digest_hex=$(printf '%s' "${BASH_REMATCH[1]}" | tr A-F a-f)
            if [ "$digest_hex" = "$expected_sha" ]; then
              verified=true
            fi
          else
            verify_dir="$work/verify-draft"
            rm -rf "$verify_dir"
            mkdir -p "$verify_dir"
            if gh release download "$tag" --pattern "$name" --dir "$verify_dir" --clobber 2>/dev/null &&
               [ -f "$verify_dir/$name" ]; then
              dl_size=$(size "$verify_dir/$name")
              dl_sha=$(sha256 "$verify_dir/$name" | cut -c1-64)
              if [ "$dl_size" = "$expected_size" ] && [ "$dl_sha" = "$expected_sha" ]; then
                verified=true
              fi
            fi
            rm -rf "$verify_dir"
          fi
        fi
      fi
    fi

    if [ "$verified" = true ]; then
      printf '%s  %s\n' "$expected_sha" "$name" >> "$preserved_cli_sums"
    else
      echo "Backfilling missing or unverified CLI asset $name from published $OPENCODE_VERSION metadata..." >&2
      download_verified_from_metadata "$cli_meta" "$name" cli
    fi
  done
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
