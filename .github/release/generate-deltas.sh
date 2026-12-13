#!/usr/bin/env bash
# Generates signed-to-signed binary delta patches (ocpatch-v1) from up to the last K=4 distinct
# published Rune releases in https://opencode.ai/update/api/$OPENCODE_CHANNEL/desktop/opencode
# ([live, ...live.metadata.history]) across macOS (arm64, x64), Windows (x64, arm64), and Linux
# (x64, arm64 for both -zst and -appimage).
#
# Runs in an unprivileged job (no release environment, secrets, or id-token). On the first Rune
# release (HTTP 404 or prior Electron record lacking metadata.targets), exits 0 with an empty
# patches-manifest.json so releases are never blocked.
set -euo pipefail

CHANNEL=${OPENCODE_CHANNEL:-${CHANNEL:-}}
VERSION=${OPENCODE_VERSION:-${VERSION:-}}
: "${CHANNEL:?OPENCODE_CHANNEL required}"
: "${VERSION:?OPENCODE_VERSION required}"
: "${UPDATE_DELTA_BIN:?path to update-delta binary required}"
: "${OUT_DIR:?output directory required}"

UPDATE_BASE_URL=${OPENCODE_UPDATE_BASE_URL:-https://opencode.ai/update}
UPDATE_BASE_URL=${UPDATE_BASE_URL%/}
TARGETS=${DELTA_TARGETS:-"macos-arm64 macos-x64 windows-x64 windows-arm64 linux-x64 linux-arm64"}
HISTORY_COUNT=${DELTA_HISTORY_COUNT:-4}
MAX_PERCENT=${DELTA_MAX_PERCENT:-75}
ZSTD_LEVEL=${DELTA_ZSTD_LEVEL:-19}
PARTITIONS=${DELTA_PARTITIONS:-1}
JOBS=${DELTA_JOBS:-4}
ZSTD_THREADS=${DELTA_ZSTD_THREADS:-2}
RAYON_THREADS=${DELTA_RAYON_THREADS:-2}
DEADLINE_SECS=${DELTA_DEADLINE_SECS:-720}
SEMVER_RE='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-(((0|[1-9][0-9]*)|[0-9]*[a-zA-Z-][0-9a-zA-Z-]*)(\.((0|[1-9][0-9]*)|[0-9]*[a-zA-Z-][0-9a-zA-Z-]*))*))?$'

log() { echo "deltas: $*" >&2; }

for num_var in HISTORY_COUNT MAX_PERCENT ZSTD_LEVEL PARTITIONS JOBS ZSTD_THREADS RAYON_THREADS; do
  val=${!num_var}
  if ! [[ "$val" =~ ^[1-9][0-9]*$ ]]; then
    log "$num_var must be a positive integer (got '$val')"
    exit 1
  fi
done
if [ "$ZSTD_LEVEL" -lt 1 ] || [ "$ZSTD_LEVEL" -gt 22 ]; then
  log "DELTA_ZSTD_LEVEL must be between 1 and 22 (got '$ZSTD_LEVEL')"
  exit 1
fi
if [ "$ZSTD_THREADS" -gt 64 ]; then
  log "DELTA_ZSTD_THREADS must be <= 64 (got '$ZSTD_THREADS')"
  exit 1
fi
if ! [[ "$DEADLINE_SECS" =~ ^[0-9]+$ ]]; then
  log "DELTA_DEADLINE_SECS must be a non-negative integer (got '$DEADLINE_SECS')"
  exit 1
fi

need_macos=0
need_windows=0
need_linux=0
seen_targets=" "
read -r -a target_list <<< "$TARGETS"
if [ "${#target_list[@]}" -eq 0 ]; then
  log "DELTA_TARGETS must specify at least one target"
  exit 1
fi
for t in "${target_list[@]}"; do
  case "$seen_targets" in
    *" $t "*) log "duplicate target '$t' in DELTA_TARGETS"; exit 1 ;;
  esac
  seen_targets="$seen_targets$t "
  case "$t" in
    macos-arm64 | macos-x64) need_macos=1 ;;
    windows-x64 | windows-arm64) need_windows=1 ;;
    linux-x64 | linux-arm64) need_linux=1 ;;
    *) log "unsupported target '$t' in DELTA_TARGETS"; exit 1 ;;
  esac
done
if [ "$need_macos" = 1 ]; then
  : "${MACOS_DIR:?path to downloaded signed macos artifacts required}"
fi
if [ "$need_windows" = 1 ]; then
  : "${WINDOWS_DIR:?path to downloaded signed windows artifacts required}"
fi
if [ "$need_linux" = 1 ]; then
  : "${LINUX_DIR:?path to downloaded linux artifacts required}"
fi

if command -v sha256sum > /dev/null; then
  sha256_of() { sha256sum < "$1" | cut -d' ' -f1; }
elif command -v shasum > /dev/null; then
  sha256_of() { shasum -a 256 < "$1" | cut -d' ' -f1; }
else
  log "needs sha256sum or shasum"; exit 1
fi
size_of() { wc -c < "$1" | tr -d ' '; }

mkdir -p "$OUT_DIR"
manifest_out="$OUT_DIR/patches-manifest.json"
printf '{}\n' > "$manifest_out"

work=$(mktemp -d)
active_pids=()
cleanup() {
  local pid
  for pid in "${active_pids[@]}"; do
    kill "$pid" 2>/dev/null || true
  done
  for pid in "${active_pids[@]}"; do
    wait "$pid" 2>/dev/null || true
  done
  rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 143' TERM
trap 'exit 130' INT

live_url="$UPDATE_BASE_URL/api/$CHANNEL/desktop/opencode"
current_json="$work/current.json"
live_status=$(curl -sS --connect-timeout 15 --max-time 30 --retry 3 -w '%{http_code}' "$live_url" -o "$current_json" || echo "000")
if [ "$live_status" != 200 ]; then
  log "no live $CHANNEL manifest at $live_url (HTTP $live_status); skipping delta generation"
  exit 0
fi

if ! jq -e '(.version | type == "string") and (.metadata | type == "object") and (.metadata.targets | type == "object")' "$current_json" > /dev/null 2>&1; then
  log "live $CHANNEL manifest at $live_url has no metadata.targets (pre-Rune release); skipping delta generation"
  exit 0
fi

# Flatten [live, ...live.metadata.history] into per-release JSON files ({version, targets}).
candidates_json="$work/candidates.json"
jq --arg cur "$VERSION" '
  ([{version: .version, targets: .metadata.targets}] + (.metadata.history // []))
  | map(select((.version | type == "string") and .version != $cur and (.targets | type == "object")))
  | reduce .[] as $item ([]; if any(.[]; .version == $item.version) then . else . + [$item] end)
' "$current_json" > "$candidates_json"

cand_count=$(jq 'length' "$candidates_json")
if [ "$cand_count" -eq 0 ]; then
  log "no prior Rune releases found in $live_url for delta generation"
  exit 0
fi

history_files=()
for ((idx = 0; idx < cand_count; idx++)); do
  hfile="$work/history-$idx.json"
  jq ".[$idx]" "$candidates_json" > "$hfile"
  history_files+=("$hfile")
done

log "loaded ${#history_files[@]} prior release(s) from $live_url; selecting up to $HISTORY_COUNT distinct base release(s) per platform (jobs=$JOBS zstd_level=$ZSTD_LEVEL partitions=$PARTITIONS deadline=${DEADLINE_SECS}s)"

resolve_download_url() {
  local raw=$1
  case "$raw" in
    https://* | http://127.0.0.1:*) printf '%s\n' "$raw" ;;
    *) return 1 ;;
  esac
}

zip_has_appledouble() {
  local zip_path=$1 list_file=$2
  if unzip -Z1 "$zip_path" > "$list_file" 2>/dev/null && grep -q '^__MACOSX/' "$list_file"; then
    rm -f "$list_file"
    return 0
  fi
  rm -f "$list_file"
  return 1
}

unpack_bundle_root() {
  local base_target=$1 archive_path=$2 dest=$3
  mkdir -p "$dest"
  case "$archive_path" in
    *.tar.zst)
      tar --zstd -xf "$archive_path" -C "$dest" || return 1
      ;;
    *.zip)
      if [[ "$base_target" == macos-* ]] && zip_has_appledouble "$archive_path" "$dest.ziplist"; then
        log "$base_target: $archive_path contains __MACOSX AppleDouble entries; skipping to preserve xattrs"
        return 1
      fi
      unzip -q "$archive_path" -d "$dest" || return 1
      ;;
    *)
      log "$base_target: unsupported archive extension $archive_path"
      return 1
      ;;
  esac
  case "$base_target" in
    macos-*)
      local apps=()
      while IFS= read -r -d '' app; do apps+=("$app"); done < <(find "$dest" -maxdepth 1 -type d -name '*.app' -print0)
      if [ "${#apps[@]}" -ne 1 ]; then
        log "$base_target: expected 1 .app in $archive_path, found ${#apps[@]}"
        return 1
      fi
      printf '%s\n' "${apps[0]}"
      ;;
    windows-*)
      if [ ! -f "$dest/opencode-desktop.exe" ]; then
        log "$base_target: unpacked archive $archive_path lacks opencode-desktop.exe"
        return 1
      fi
      printf '%s\n' "$dest"
      ;;
    linux-*)
      if [ ! -d "$dest/bin" ]; then
        log "$base_target: unpacked archive $archive_path lacks bin/"
        return 1
      fi
      printf '%s\n' "$dest"
      ;;
    *)
      return 1
      ;;
  esac
}

stage_appimage_root() {
  local appimage_path=$1 dest=$2
  mkdir -p "$dest"
  cp "$appimage_path" "$dest/update.AppImage"
  chmod 0755 "$dest/update.AppImage"
  printf '%s\n' "$dest"
}

verify_trees_match() {
  local expected_dir=$1 actual_dir=$2
  python3 - "$expected_dir" "$actual_dir" <<'PY'
import hashlib, os, stat, sys

def snapshot(root):
    out = {}
    for cur, dirs, files in os.walk(root):
        dirs.sort()
        files.sort()
        for name in dirs:
            full = os.path.join(cur, name)
            rel = os.path.relpath(full, root).replace(os.sep, "/")
            if os.path.islink(full):
                out[rel] = ("symlink", os.readlink(full))
        for name in files:
            full = os.path.join(cur, name)
            rel = os.path.relpath(full, root).replace(os.sep, "/")
            st = os.lstat(full)
            if stat.S_ISLNK(st.st_mode):
                out[rel] = ("symlink", os.readlink(full))
            else:
                h = hashlib.sha256()
                with open(full, "rb") as f:
                    for chunk in iter(lambda: f.read(65536), b""):
                        h.update(chunk)
                exec_bit = bool(st.st_mode & 0o111)
                out[rel] = ("file", st.st_size, h.hexdigest(), exec_bit)
    return out

exp = snapshot(sys.argv[1])
act = snapshot(sys.argv[2])
if exp != act:
    print(f"tree mismatch: expected {len(exp)} entries, got {len(act)}", file=sys.stderr)
    sys.exit(1)
PY
}

append_patch() {
  local target=$1 from_sha=$2 from_ver=$3 filename=$4 patch_size=$5 patch_sha=$6
  local tmp="$work/manifest.tmp.json"
  jq \
    --arg target "$target" \
    --arg from_sha256 "$from_sha" \
    --arg from_version "$from_ver" \
    --arg format "ocpatch-v1" \
    --arg file "$filename" \
    --argjson size "$patch_size" \
    --arg sha256 "$patch_sha" \
    '.[$target] = ((.[$target] // []) + [{
      from_sha256: $from_sha256,
      from_version: $from_version,
      format: $format,
      file: $file,
      size: $size,
      sha256: $sha256
    }])' "$manifest_out" > "$tmp"
  mv "$tmp" "$manifest_out"
}

# Runs in a background subshell for macOS/Windows (-zst + optional .zip reheader) or Linux -zst.
process_bundle_candidate() {
  local slot=$1 base_target=$2 zst_target=$3 new_root=$4
  local new_zst_sha=$5 new_zst_size=$6 new_zip_sha=$7 new_zip_size=$8
  local from_ver=$9 dl_sha=${10} download_url=${11} dl_ext=${12}
  local zst_from_sha=${13} old_zip_sha=${14} want_zst=${15} want_zip=${16}
  local slot_dir=${17} result_file=${18}

  mkdir -p "$slot_dir/staged"
  local staged_dir="$slot_dir/staged"
  local slot_records="$slot_dir/records.json"
  printf '[]\n' > "$slot_records"

  local old_archive="$slot_dir/old.$dl_ext"
  if ! curl -fsS --connect-timeout 15 --max-time 300 --retry 3 "$download_url" -o "$old_archive"; then
    log "[slot=$slot] $base_target: failed to download prior release $from_ver ($download_url); skipping"
    return 0
  fi
  local actual_old_sha
  actual_old_sha=$(sha256_of "$old_archive")
  if [ "$actual_old_sha" != "$dl_sha" ]; then
    log "[slot=$slot] $base_target: prior release $from_ver SHA-256 mismatch ($actual_old_sha != $dl_sha); skipping"
    return 0
  fi

  local old_extract="$slot_dir/old_extract"
  local old_root
  if ! old_root=$(unpack_bundle_root "$base_target" "$old_archive" "$old_extract"); then
    return 0
  fi
  rm -f "$old_archive"

  local primary_from="" primary_to=""
  if [ "$want_zst" = 1 ]; then
    primary_from="$zst_from_sha"; primary_to="$new_zst_sha"
  else
    primary_from="$old_zip_sha"; primary_to="$new_zip_sha"
  fi
  local base_patch="$slot_dir/base.ocpatch"
  local verify_dir="$slot_dir/verify"

  if RAYON_NUM_THREADS="$RAYON_THREADS" "$UPDATE_DELTA_BIN" diff "$old_root" "$new_root" "$base_patch" \
      --from-sha256 "$primary_from" \
      --to-sha256 "$primary_to" \
      --level "$ZSTD_LEVEL" \
      --zstd-threads "$ZSTD_THREADS" \
      --partitions "$PARTITIONS" \
      --chunk-mb 4; then
    if "$UPDATE_DELTA_BIN" apply "$old_root" "$base_patch" "$verify_dir" --expect-from-sha256 "$primary_from" --expect-to-sha256 "$primary_to" \
        && verify_trees_match "$new_root" "$verify_dir"; then

      if [ "$want_zst" = 1 ]; then
        local zst_name="opencode-desktop-$from_ver-to-$VERSION-$zst_target.ocpatch"
        local zst_path="$staged_dir/$zst_name"
        if cp "$base_patch" "$zst_path"; then
          local zst_psize zst_psha
          zst_psize=$(size_of "$zst_path")
          zst_psha=$(sha256_of "$zst_path")
          if [ $((zst_psize * 100)) -ge $((new_zst_size * MAX_PERCENT)) ]; then
            log "[slot=$slot] $zst_target ($from_ver -> $VERSION): patch ($zst_psize B) >= ${MAX_PERCENT}% of tar.zst ($new_zst_size B); skipping"
            rm -f "$zst_path"
          elif [ "$zst_psha" = "$new_zst_sha" ] || [ "$zst_psha" = "$zst_from_sha" ]; then
            log "[slot=$slot] $zst_target ($from_ver -> $VERSION): degenerate patch digest; skipping"
            rm -f "$zst_path"
          else
            local pct=$((zst_psize * 100 / new_zst_size))
            log "[slot=$slot] $zst_target ($from_ver -> $VERSION): $zst_name ($zst_psize B, ${pct}% of tar.zst $new_zst_size B) verified"
            jq \
              --arg kind "zst" \
              --arg target "$zst_target" \
              --arg from_sha256 "$zst_from_sha" \
              --arg from_version "$from_ver" \
              --arg file "$zst_name" \
              --argjson size "$zst_psize" \
              --arg sha256 "$zst_psha" \
              '. + [{kind: $kind, target: $target, from_sha256: $from_sha256, from_version: $from_version, file: $file, size: $size, sha256: $sha256}]' \
              "$slot_records" > "$slot_records.tmp"
            mv "$slot_records.tmp" "$slot_records"
          fi
        else
          log "[slot=$slot] $zst_target ($from_ver -> $VERSION): staging copy failed; skipping"
          rm -f "$zst_path"
        fi
      fi

      if [ "$want_zip" = 1 ]; then
        local zip_name="opencode-desktop-$from_ver-to-$VERSION-$base_target.ocpatch"
        local zip_path="$staged_dir/$zip_name"
        local zip_ok=1
        if [ "$want_zst" = 1 ]; then
          if ! "$UPDATE_DELTA_BIN" reheader "$base_patch" "$zip_path" --from-sha256 "$old_zip_sha" --to-sha256 "$new_zip_sha" || ! "$UPDATE_DELTA_BIN" inspect "$zip_path" >/dev/null; then
            log "[slot=$slot] $base_target ($from_ver -> $VERSION): reheader failed; skipping zip patch"
            rm -f "$zip_path"
            zip_ok=0
          fi
        else
          if ! cp "$base_patch" "$zip_path"; then
            log "[slot=$slot] $base_target ($from_ver -> $VERSION): staging copy failed; skipping zip patch"
            rm -f "$zip_path"
            zip_ok=0
          fi
        fi
        if [ "$zip_ok" = 1 ]; then
          local zip_psize zip_psha
          zip_psize=$(size_of "$zip_path")
          zip_psha=$(sha256_of "$zip_path")
          if [ $((zip_psize * 100)) -ge $((new_zip_size * MAX_PERCENT)) ]; then
            log "[slot=$slot] $base_target ($from_ver -> $VERSION): patch ($zip_psize B) >= ${MAX_PERCENT}% of zip ($new_zip_size B); skipping"
            rm -f "$zip_path"
          elif [ "$zip_psha" = "$new_zip_sha" ] || [ "$zip_psha" = "$old_zip_sha" ]; then
            log "[slot=$slot] $base_target ($from_ver -> $VERSION): degenerate patch digest; skipping"
            rm -f "$zip_path"
          else
            local pct=$((zip_psize * 100 / new_zip_size))
            log "[slot=$slot] $base_target ($from_ver -> $VERSION): $zip_name ($zip_psize B, ${pct}% of zip $new_zip_size B) verified"
            jq \
              --arg kind "zip" \
              --arg target "$base_target" \
              --arg from_sha256 "$old_zip_sha" \
              --arg from_version "$from_ver" \
              --arg file "$zip_name" \
              --argjson size "$zip_psize" \
              --arg sha256 "$zip_psha" \
              '. + [{kind: $kind, target: $target, from_sha256: $from_sha256, from_version: $from_version, file: $file, size: $size, sha256: $sha256}]' \
              "$slot_records" > "$slot_records.tmp"
            mv "$slot_records.tmp" "$slot_records"
          fi
        fi
      fi
    else
      log "[slot=$slot] $base_target ($from_ver -> $VERSION): apply or tree verification failed; discarding patch"
    fi
  else
    log "[slot=$slot] $base_target ($from_ver -> $VERSION): diff failed; skipping"
  fi

  mv "$slot_records" "$result_file"
}

# Runs in a background subshell for Linux AppImage single-file deltas (entry: update.AppImage).
process_appimage_candidate() {
  local slot=$1 appimage_target=$2 new_root=$3 new_sha=$4 new_size=$5
  local from_ver=$6 from_sha=$7 download_url=$8 slot_dir=$9 result_file=${10}

  mkdir -p "$slot_dir/staged"
  local staged_dir="$slot_dir/staged"
  local slot_records="$slot_dir/records.json"
  printf '[]\n' > "$slot_records"

  local old_file="$slot_dir/old.AppImage"
  if ! curl -fsS --connect-timeout 15 --max-time 300 --retry 3 "$download_url" -o "$old_file"; then
    log "[slot=$slot] $appimage_target: failed to download prior release $from_ver ($download_url); skipping"
    return 0
  fi
  local actual_old_sha
  actual_old_sha=$(sha256_of "$old_file")
  if [ "$actual_old_sha" != "$from_sha" ]; then
    log "[slot=$slot] $appimage_target: prior release $from_ver SHA-256 mismatch ($actual_old_sha != $from_sha); skipping"
    return 0
  fi

  local old_root
  old_root=$(stage_appimage_root "$old_file" "$slot_dir/old_stage")
  rm -f "$old_file"

  local patch_name="opencode-desktop-$from_ver-to-$VERSION-$appimage_target.ocpatch"
  local patch_path="$staged_dir/$patch_name"
  local verify_dir="$slot_dir/verify"

  if RAYON_NUM_THREADS="$RAYON_THREADS" "$UPDATE_DELTA_BIN" diff "$old_root" "$new_root" "$patch_path" \
      --from-sha256 "$from_sha" \
      --to-sha256 "$new_sha" \
      --level "$ZSTD_LEVEL" \
      --zstd-threads "$ZSTD_THREADS" \
      --partitions "$PARTITIONS" \
      --chunk-mb 4; then
    if "$UPDATE_DELTA_BIN" apply "$old_root" "$patch_path" "$verify_dir" --expect-from-sha256 "$from_sha" --expect-to-sha256 "$new_sha" \
        && verify_trees_match "$new_root" "$verify_dir"; then
      local psize psha
      psize=$(size_of "$patch_path")
      psha=$(sha256_of "$patch_path")
      if [ $((psize * 100)) -ge $((new_size * MAX_PERCENT)) ]; then
        log "[slot=$slot] $appimage_target ($from_ver -> $VERSION): patch ($psize B) >= ${MAX_PERCENT}% of AppImage ($new_size B); skipping"
        rm -f "$patch_path"
      elif [ "$psha" = "$new_sha" ] || [ "$psha" = "$from_sha" ]; then
        log "[slot=$slot] $appimage_target ($from_ver -> $VERSION): degenerate patch digest; skipping"
        rm -f "$patch_path"
      else
        local pct=$((psize * 100 / new_size))
        log "[slot=$slot] $appimage_target ($from_ver -> $VERSION): $patch_name ($psize B, ${pct}% of AppImage $new_size B) verified"
        jq \
          --arg kind "appimage" \
          --arg target "$appimage_target" \
          --arg from_sha256 "$from_sha" \
          --arg from_version "$from_ver" \
          --arg file "$patch_name" \
          --argjson size "$psize" \
          --arg sha256 "$psha" \
          '. + [{kind: $kind, target: $target, from_sha256: $from_sha256, from_version: $from_version, file: $file, size: $size, sha256: $sha256}]' \
          "$slot_records" > "$slot_records.tmp"
        mv "$slot_records.tmp" "$slot_records"
      fi
    else
      log "[slot=$slot] $appimage_target ($from_ver -> $VERSION): apply or tree verification failed; discarding patch"
      rm -f "$patch_path"
    fi
  else
    log "[slot=$slot] $appimage_target ($from_ver -> $VERSION): diff failed; skipping"
  fi

  mv "$slot_records" "$result_file"
}

run_bundle_target() {
  local base_target=$1 new_zst=$2 new_zip=$3
  local zst_target="${base_target}-zst"

  if [ ! -f "$new_zst" ] && { [ -z "$new_zip" ] || [ ! -f "$new_zip" ]; }; then
    log "$base_target: missing archives ($new_zst / ${new_zip:-none}); skipping"
    return 0
  fi

  local has_new_zst=0 new_zst_sha="" new_zst_size=0
  if [ -f "$new_zst" ]; then
    has_new_zst=1
    new_zst_sha=$(sha256_of "$new_zst")
    new_zst_size=$(size_of "$new_zst")
  fi

  local has_new_zip=0 new_zip_sha="" new_zip_size=0
  if [ -n "$new_zip" ] && [ -f "$new_zip" ]; then
    if [[ "$base_target" == macos-* ]] && zip_has_appledouble "$new_zip" "$work/new-$base_target.ziplist"; then
      log "$base_target: $new_zip contains __MACOSX AppleDouble entries; skipping zip-target patches"
    else
      has_new_zip=1
      new_zip_sha=$(sha256_of "$new_zip")
      new_zip_size=$(size_of "$new_zip")
    fi
  fi

  local new_root
  if [ "$has_new_zst" = 1 ]; then
    new_root=$(unpack_bundle_root "$base_target" "$new_zst" "$work/new/$base_target") || return 0
  elif [ "$has_new_zip" = 1 ]; then
    new_root=$(unpack_bundle_root "$base_target" "$new_zip" "$work/new/$base_target") || return 0
  else
    return 0
  fi

  local seen_vers=" $VERSION "
  local seen_zst_shas=" $new_zst_sha "
  local seen_zip_shas=" $new_zip_sha "
  local generated=0 hist_idx=0 slot_counter=0
  local hist_total=${#history_files[@]}

  while [ "$generated" -lt "$HISTORY_COUNT" ] && [ "$hist_idx" -lt "$hist_total" ]; do
    if [ "$DEADLINE_SECS" -gt 0 ] && [ "$SECONDS" -ge "$DEADLINE_SECS" ]; then
      log "$base_target: reached soft deadline (${SECONDS}s >= ${DEADLINE_SECS}s) with $generated/$HISTORY_COUNT patch(es); stopping"
      break
    fi

    local need=$((HISTORY_COUNT - generated))
    local batch_limit=$((need < JOBS ? need : JOBS))
    local batch_zst_shas="$seen_zst_shas"
    local batch_zip_shas="$seen_zip_shas"
    local wave_pids=() wave_slots=() wave_slot_dirs=() wave_results=()

    while [ "${#wave_pids[@]}" -lt "$batch_limit" ] && [ "$hist_idx" -lt "$hist_total" ]; do
      local hist="${history_files[$hist_idx]}"
      hist_idx=$((hist_idx + 1))

      local from_ver
      from_ver=$(jq -r '.version // empty' "$hist" 2>/dev/null) || continue
      [[ "$from_ver" =~ $SEMVER_RE ]] && [ "${#from_ver}" -le 128 ] || continue
      case "$seen_vers" in *" $from_ver "*) continue ;; esac

      local old_zst_sha old_zst_url old_zip_sha old_zip_url
      old_zst_sha=$(jq -r --arg t "$zst_target" '.targets[$t].sha256 // empty' "$hist" 2>/dev/null) || old_zst_sha=""
      old_zst_url=$(jq -r --arg t "$zst_target" '.targets[$t].url // empty' "$hist" 2>/dev/null) || old_zst_url=""
      old_zip_sha=""
      old_zip_url=""
      if [ "$has_new_zip" = 1 ]; then
        old_zip_sha=$(jq -r --arg t "$base_target" '.targets[$t].sha256 // empty' "$hist" 2>/dev/null) || old_zip_sha=""
        old_zip_url=$(jq -r --arg t "$base_target" '.targets[$t].url // empty' "$hist" 2>/dev/null) || old_zip_url=""
      fi
      [[ "$old_zst_sha" =~ ^[0-9a-f]{64}$ ]] || { old_zst_sha=""; old_zst_url=""; }
      [[ "$old_zip_sha" =~ ^[0-9a-f]{64}$ ]] || { old_zip_sha=""; old_zip_url=""; }

      local dl_sha="" dl_url="" dl_ext=""
      if [ -n "$old_zst_sha" ] && [ -n "$old_zst_url" ]; then
        dl_sha="$old_zst_sha"; dl_url="$old_zst_url"; dl_ext="tar.zst"
      elif [ -n "$old_zip_sha" ] && [ -n "$old_zip_url" ]; then
        dl_sha="$old_zip_sha"; dl_url="$old_zip_url"; dl_ext="zip"
      else
        continue
      fi

      local zst_from_sha="${old_zst_sha:-$old_zip_sha}"
      local want_zst=0
      if [ "$has_new_zst" = 1 ] && [ -n "$zst_from_sha" ]; then
        case "$batch_zst_shas" in *" $zst_from_sha "*) ;; *) want_zst=1 ;; esac
      fi
      local want_zip=0
      if [ "$has_new_zip" = 1 ] && [ -n "$old_zip_sha" ]; then
        case "$batch_zip_shas" in *" $old_zip_sha "*) ;; *) want_zip=1 ;; esac
      fi
      if [ "$want_zst" = 0 ] && [ "$want_zip" = 0 ]; then
        continue
      fi

      local download_url
      download_url=$(resolve_download_url "$dl_url") || {
        log "$base_target: unsupported URL $dl_url for $from_ver; skipping"
        continue
      }
      seen_vers="$seen_vers$from_ver "
      [ "$want_zst" != 1 ] || batch_zst_shas="$batch_zst_shas$zst_from_sha "
      [ "$want_zip" != 1 ] || batch_zip_shas="$batch_zip_shas$old_zip_sha "

      slot_counter=$((slot_counter + 1))
      local slot_dir="$work/slot-$base_target-$slot_counter"
      local res_file="$work/result-$base_target-$slot_counter.json"
      process_bundle_candidate \
        "$slot_counter" "$base_target" "$zst_target" "$new_root" \
        "$new_zst_sha" "$new_zst_size" "$new_zip_sha" "$new_zip_size" \
        "$from_ver" "$dl_sha" "$download_url" "$dl_ext" \
        "$zst_from_sha" "$old_zip_sha" "$want_zst" "$want_zip" \
        "$slot_dir" "$res_file" &
      wave_pids+=("$!")
      wave_slots+=("$slot_counter")
      wave_slot_dirs+=("$slot_dir")
      wave_results+=("$res_file")
    done

    [ "${#wave_pids[@]}" -gt 0 ] || break

    active_pids=("${wave_pids[@]}")
    local i rc
    for i in "${!wave_pids[@]}"; do
      rc=0
      wait "${wave_pids[$i]}" || rc=$?
      if [ "$rc" -ne 0 ]; then
        log "[slot=${wave_slots[$i]}] $base_target: worker exited abnormally (rc=$rc); discarding slot"
      fi
    done
    active_pids=()

    for i in "${!wave_results[@]}"; do
      local res_file="${wave_results[$i]}"
      local slot_dir="${wave_slot_dirs[$i]}"
      if [ -s "$res_file" ]; then
        local added_any=0 rec_kind rec_target rec_from_sha rec_from_ver rec_file rec_size rec_sha
        while IFS=$'\t' read -r rec_kind rec_target rec_from_sha rec_from_ver rec_file rec_size rec_sha; do
          [ -n "$rec_target" ] || continue
          local staged_path="$slot_dir/staged/$rec_file"
          if [ ! -f "$staged_path" ]; then
            log "[slot=${wave_slots[$i]}] $rec_target: staged patch $rec_file missing; skipping"
            continue
          fi
          mv "$staged_path" "$OUT_DIR/$rec_file"
          append_patch "$rec_target" "$rec_from_sha" "$rec_from_ver" "$rec_file" "$rec_size" "$rec_sha"
          if [ "$rec_kind" = zst ]; then
            seen_zst_shas="$seen_zst_shas$rec_from_sha "
          else
            seen_zip_shas="$seen_zip_shas$rec_from_sha "
          fi
          added_any=1
        done < <(jq -r '.[] | [.kind, .target, .from_sha256, .from_version, .file, (.size | tostring), .sha256] | @tsv' "$res_file")
        if [ "$added_any" = 1 ]; then
          generated=$((generated + 1))
        fi
      fi
      rm -rf "$slot_dir" "$res_file"
    done
  done

  rm -rf "$work/new/$base_target"
}

run_appimage_target() {
  local appimage_target=$1 new_appimage=$2
  if [ ! -f "$new_appimage" ]; then
    log "$appimage_target: missing AppImage ($new_appimage); skipping"
    return 0
  fi

  local new_sha new_size new_root
  new_sha=$(sha256_of "$new_appimage")
  new_size=$(size_of "$new_appimage")
  new_root=$(stage_appimage_root "$new_appimage" "$work/new/$appimage_target")

  local seen_vers=" $VERSION "
  local seen_shas=" $new_sha "
  local generated=0 hist_idx=0 slot_counter=0
  local hist_total=${#history_files[@]}

  while [ "$generated" -lt "$HISTORY_COUNT" ] && [ "$hist_idx" -lt "$hist_total" ]; do
    if [ "$DEADLINE_SECS" -gt 0 ] && [ "$SECONDS" -ge "$DEADLINE_SECS" ]; then
      log "$appimage_target: reached soft deadline (${SECONDS}s >= ${DEADLINE_SECS}s) with $generated/$HISTORY_COUNT patch(es); stopping"
      break
    fi

    local need=$((HISTORY_COUNT - generated))
    local batch_limit=$((need < JOBS ? need : JOBS))
    local batch_shas="$seen_shas"
    local wave_pids=() wave_slots=() wave_slot_dirs=() wave_results=()

    while [ "${#wave_pids[@]}" -lt "$batch_limit" ] && [ "$hist_idx" -lt "$hist_total" ]; do
      local hist="${history_files[$hist_idx]}"
      hist_idx=$((hist_idx + 1))

      local from_ver
      from_ver=$(jq -r '.version // empty' "$hist" 2>/dev/null) || continue
      [[ "$from_ver" =~ $SEMVER_RE ]] && [ "${#from_ver}" -le 128 ] || continue
      case "$seen_vers" in *" $from_ver "*) continue ;; esac

      local old_sha old_url
      old_sha=$(jq -r --arg t "$appimage_target" '.targets[$t].sha256 // empty' "$hist" 2>/dev/null) || old_sha=""
      old_url=$(jq -r --arg t "$appimage_target" '.targets[$t].url // empty' "$hist" 2>/dev/null) || old_url=""
      [[ "$old_sha" =~ ^[0-9a-f]{64}$ ]] && [ -n "$old_url" ] || continue
      case "$batch_shas" in *" $old_sha "*) continue ;; esac

      local download_url
      download_url=$(resolve_download_url "$old_url") || {
        log "$appimage_target: unsupported URL $old_url for $from_ver; skipping"
        continue
      }
      seen_vers="$seen_vers$from_ver "
      batch_shas="$batch_shas$old_sha "

      slot_counter=$((slot_counter + 1))
      local slot_dir="$work/slot-$appimage_target-$slot_counter"
      local res_file="$work/result-$appimage_target-$slot_counter.json"
      process_appimage_candidate \
        "$slot_counter" "$appimage_target" "$new_root" "$new_sha" "$new_size" \
        "$from_ver" "$old_sha" "$download_url" "$slot_dir" "$res_file" &
      wave_pids+=("$!")
      wave_slots+=("$slot_counter")
      wave_slot_dirs+=("$slot_dir")
      wave_results+=("$res_file")
    done

    [ "${#wave_pids[@]}" -gt 0 ] || break

    active_pids=("${wave_pids[@]}")
    local i rc
    for i in "${!wave_pids[@]}"; do
      rc=0
      wait "${wave_pids[$i]}" || rc=$?
      if [ "$rc" -ne 0 ]; then
        log "[slot=${wave_slots[$i]}] $appimage_target: worker exited abnormally (rc=$rc); discarding slot"
      fi
    done
    active_pids=()

    for i in "${!wave_results[@]}"; do
      local res_file="${wave_results[$i]}"
      local slot_dir="${wave_slot_dirs[$i]}"
      if [ -s "$res_file" ]; then
        local added_any=0 rec_kind rec_target rec_from_sha rec_from_ver rec_file rec_size rec_sha
        while IFS=$'\t' read -r rec_kind rec_target rec_from_sha rec_from_ver rec_file rec_size rec_sha; do
          [ -n "$rec_target" ] || continue
          local staged_path="$slot_dir/staged/$rec_file"
          if [ ! -f "$staged_path" ]; then
            log "[slot=${wave_slots[$i]}] $rec_target: staged patch $rec_file missing; skipping"
            continue
          fi
          mv "$staged_path" "$OUT_DIR/$rec_file"
          append_patch "$rec_target" "$rec_from_sha" "$rec_from_ver" "$rec_file" "$rec_size" "$rec_sha"
          seen_shas="$seen_shas$rec_from_sha "
          added_any=1
        done < <(jq -r '.[] | [.kind, .target, .from_sha256, .from_version, .file, (.size | tostring), .sha256] | @tsv' "$res_file")
        if [ "$added_any" = 1 ]; then
          generated=$((generated + 1))
        fi
      fi
      rm -rf "$slot_dir" "$res_file"
    done
  done

  rm -rf "$work/new/$appimage_target"
}

for base_target in "${target_list[@]}"; do
  if [ "$DEADLINE_SECS" -gt 0 ] && [ "$SECONDS" -ge "$DEADLINE_SECS" ]; then
    log "$base_target: reached soft deadline (${SECONDS}s >= ${DEADLINE_SECS}s); keeping verified patches"
    break
  fi
  case "$base_target" in
    macos-*)
      arch=${base_target#macos-}
      stem="$MACOS_DIR/sign-desktop-macos-$arch/opencode-desktop-mac-$arch"
      run_bundle_target "$base_target" "$stem.tar.zst" "$stem.zip"
      ;;
    windows-*)
      arch=${base_target#windows-}
      app_stem="$WINDOWS_DIR/sign-desktop-windows-app/opencode-desktop-win-$arch"
      if [ -f "$app_stem.tar.zst" ] || [ -f "$app_stem.zip" ]; then
        stem="$app_stem"
      else
        stem="$WINDOWS_DIR/sign-desktop-windows/opencode-desktop-win-$arch"
      fi
      run_bundle_target "$base_target" "$stem.tar.zst" "$stem.zip"
      ;;
    linux-*)
      arch=${base_target#linux-}
      file_arch=$([ "$arch" = x64 ] && echo x86_64 || echo arm64)
      stem="$LINUX_DIR/build-desktop-linux-$arch/opencode-desktop-linux-$file_arch"
      run_bundle_target "$base_target" "$stem.tar.zst" ""
      run_appimage_target "${base_target}-appimage" "$stem.AppImage"
      ;;
  esac
done

log "delta manifest written to $manifest_out"
