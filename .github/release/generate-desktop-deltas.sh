#!/usr/bin/env bash
# generate-desktop-deltas.sh: builds self-verified ocpatch-v1 binary deltas against up to K=3 prior
# non-revoked releases from opencode.ai/update. Runs in an unprivileged job (no secrets / id-token).
. "$(dirname "$0")/lib.sh"

: "${OPENCODE_VERSION:?OPENCODE_VERSION required}"
: "${OPENCODE_CHANNEL:?OPENCODE_CHANNEL required}"

case "$OPENCODE_CHANNEL" in
  latest) wire_channel=latest ;;
  dev|pr) wire_channel=dev ;;
  *) die "Unsupported OPENCODE_CHANNEL '$OPENCODE_CHANNEL'" ;;
esac

update_base="https://opencode.ai/update"
if dry_run && [[ "${OPENCODE_UPDATE_BASE_URL:-}" =~ ^http://127\.0\.0\.1:[0-9]+$ ]]; then
  update_base="$OPENCODE_UPDATE_BASE_URL"
fi
feed_url="$update_base/api/$wire_channel/desktop/opencode"
work=$(mktemp -d)
entries_dir="" out_dir=""
pids=()
# Each worker starts in its own process group (PGID == worker PID via `set -m`), and `run_bounded`
# uses `timeout --foreground` so `update-delta` stays inside that group. Signaling `-$pid` reaches
# surviving descendants even if the worker shell has already exited.
cleanup_workers() {
  [ "${#pids[@]}" -gt 0 ] || return 0
  local pid alive _
  for pid in "${pids[@]}"; do
    kill -s TERM -- "-$pid" 2> /dev/null || kill -s TERM "$pid" 2> /dev/null || true
  done
  for _ in 1 2 3 4 5; do
    alive=0
    for pid in "${pids[@]}"; do
      if kill -0 -- "-$pid" 2> /dev/null || kill -0 "$pid" 2> /dev/null; then alive=1; break; fi
    done
    if [ "$alive" -eq 0 ]; then break; fi
    sleep 1
  done
  for pid in "${pids[@]}"; do
    if kill -0 -- "-$pid" 2> /dev/null || kill -0 "$pid" 2> /dev/null; then
      kill -s KILL -- "-$pid" 2> /dev/null || kill -s KILL "$pid" 2> /dev/null || true
    fi
  done
  for pid in "${pids[@]}"; do wait "$pid" 2> /dev/null || true; done
  pids=()
}
merge_entries() {
  if [ -n "$entries_dir" ] && [ -d "$entries_dir" ] && [ -n "$out_dir" ]; then
    shopt -s nullglob
    local -a files=("$entries_dir"/*.json)
    [ "${#files[@]}" -eq 0 ] || { jq -s 'add // []' "${files[@]}" > "$out_dir/patches.json.tmp" && mv -f "$out_dir/patches.json.tmp" "$out_dir/patches.json"; }
  fi
  rm -rf "$work"
}
on_signal() {
  local code=$1
  trap - TERM INT
  cleanup_workers
  exit "$code"
}
trap merge_entries EXIT
trap 'on_signal 143' TERM
trap 'on_signal 130' INT

if [ "${1:-}" = --preflight ]; then
  feed_kind=$(read_desktop_feed "$feed_url" "$work/feed.json" "$wire_channel" "$OPENCODE_VERSION")
  echo "ok - pre-publish desktop feed verified (kind=$feed_kind)" >&2
  exit 0
fi

: "${UPDATE_DELTA_BIN:?UPDATE_DELTA_BIN required}"
: "${IN_DIR:?IN_DIR required}"
: "${OUT_DIR:?OUT_DIR required}"

history_k=${DELTA_HISTORY_COUNT:-3}
max_percent=${DELTA_MAX_PERCENT:-75}
max_conc=${DELTA_CONCURRENCY:-3}
delta_threads=${DELTA_THREADS:-5}
zstd_level=${DELTA_ZSTD_LEVEL:-19}
[[ "$max_conc" =~ ^[1-9][0-9]*$ ]] || die "DELTA_CONCURRENCY must be a positive integer (got '$max_conc')"
{ [[ "$delta_threads" =~ ^[1-9][0-9]*$ ]] && [ "$delta_threads" -le 64 ]; } || die "DELTA_THREADS must be an integer in 1..=64 (got '$delta_threads')"
{ [[ "$zstd_level" =~ ^[1-9][0-9]*$ ]] && [ "$zstd_level" -le 22 ]; } || die "DELTA_ZSTD_LEVEL must be an integer in 1..=22 (got '$zstd_level')"
url_re=${DELTA_ALLOWED_URL_RE:-'^(https://opencode\.ai/files/|http://127\.0\.0\.1:)'}
in_dir=$(posix "$IN_DIR")
out_dir=$(posix "$OUT_DIR")
delta_bin=$(posix "$UPDATE_DELTA_BIN")
js=$(command -v node || command -v bun) || die "node or bun is required"

mkdir -p "$out_dir"
printf '[]\n' > "$out_dir/patches.json.tmp"
mv -f "$out_dir/patches.json.tmp" "$out_dir/patches.json"

unpack_zst() {
  local key=$1 arc=$2 dest=$3
  rm -rf "$dest" && mkdir -p "$dest"
  local tmp_tar="$dest.tar"
  zstd -dc "$arc" > "$tmp_tar" || { rm -f "$tmp_tar"; return 1; }
  tar -xf "$tmp_tar" -C "$dest" || { rm -f "$tmp_tar"; return 1; }
  rm -f "$tmp_tar"
  if [[ "$key" == macos-* ]]; then
    local -a apps=()
    while IFS= read -r -d '' app; do apps+=("$app"); done < <(find "$dest" -maxdepth 1 -type d -name '*.app' -print0)
    [ "${#apps[@]}" -eq 1 ] || return 1
    printf '%s' "${apps[0]}"
  else
    printf '%s' "$dest"
  fi
}

verify_tree() {
  "$js" -e '
    const { createHash } = require("node:crypto"), fs = require("node:fs"), path = require("node:path");
    const snap = (root) => {
      const out = {};
      const walk = (dir) => {
        for (const n of fs.readdirSync(dir).sort()) {
          const p = path.join(dir, n), rel = path.relative(root, p).split(path.sep).join("/");
          const st = fs.lstatSync(p);
          if (st.isSymbolicLink()) out[rel] = ["l", fs.readlinkSync(p)];
          else if (st.isDirectory()) walk(p);
          else if (st.isFile()) out[rel] = ["f", st.size, createHash("sha256").update(fs.readFileSync(p)).digest("hex"), (st.mode & 0o111) !== 0];
          else process.exit(1);
        }
      };
      walk(root);
      return JSON.stringify(out);
    };
    process.exit(snap(process.argv[1]) === snap(process.argv[2]) ? 0 : 1);
  ' "$1" "$2"
}

feed_json="$work/feed.json"
feed_kind=$(read_desktop_feed "$feed_url" "$feed_json" "$wire_channel" "$OPENCODE_VERSION")
if [ "$feed_kind" != rune ]; then
  echo "deltas: no prior Rune targets on $feed_url (feed=$feed_kind); skipping delta generation" >&2
  exit 0
fi

total_budget=${DELTA_DEADLINE_SECS:-840}
deadline=$(($(date +%s) + total_budget))
run_bounded() {
  local sec=$1; shift
  if command -v timeout > /dev/null 2>&1; then timeout --foreground --kill-after=15s "$sec" "$@"; else "$@"; fi
}

priors=$(jq -c --arg cur "$OPENCODE_VERSION" --argjson k "$history_k" '
  ([(.metadata.revoked_versions // []), (.metadata.revokedVersions // []), (.revoked_versions // []), (.revokedVersions // [])] | add) as $rev
  | ([{version: .version, targets: .metadata.targets}]
     + ((.metadata.history // []) | if type == "array" then map(select(type == "object" and (.version | type == "string") and (.targets | type == "object"))) else [] end))
  | reduce .[] as $e ({seen: [$cur], out: []};
      if (.seen | index($e.version) != null) or ($rev | index($e.version) != null) then .
      else {seen: (.seen + [$e.version]), out: (.out + [$e])} end)
  | .out[:$k]
' "$feed_json")

[ "$(jq 'length' <<< "$priors")" -gt 0 ] || { echo "deltas: no eligible prior releases; skipping" >&2; exit 0; }

target_specs=(
  "macos-arm64-zst=$in_dir/sign-desktop-macos-arm64/opencode-desktop-mac-arm64.tar.zst"
  "macos-x64-zst=$in_dir/sign-desktop-macos-x64/opencode-desktop-mac-x64.tar.zst"
  "windows-x64-zst=$in_dir/sign-desktop-windows-zst-x64/opencode-desktop-win-x64.tar.zst"
  "windows-arm64-zst=$in_dir/sign-desktop-windows-zst-arm64/opencode-desktop-win-arm64.tar.zst"
  "linux-x64-zst=$in_dir/build-desktop-linux-x64/opencode-desktop-linux-x86_64.tar.zst"
  "linux-arm64-zst=$in_dir/build-desktop-linux-arm64/opencode-desktop-linux-arm64.tar.zst"
)

entries_dir="$work/entries"
mkdir -p "$entries_dir"

process_target() {
  local idx=$1 key=$2 arc=$3
  local entry_file="$entries_dir/$idx-$key.json"
  printf '[]\n' > "$entry_file"
  [ -s "$arc" ] || { echo "deltas: missing $arc for $key; skipping" >&2; return 0; }
  local tdir="$work/t-$key" to_sha to_size new_root seen_shas
  mkdir -p "$tdir"
  to_sha=$(sha256 "$arc" | cut -c1-64)
  to_size=$(size "$arc")
  new_root=$(unpack_zst "$key" "$arc" "$tdir/new") || { echo "deltas: could not unpack $arc; skipping" >&2; rm -rf "$tdir"; return 0; }
  seen_shas=" $to_sha "

  local from_ver from_url from_size from_sha rem dl_cap old_arc old_root step_cap patch verify_dir psize psha fname t0 rc elapsed reason
  while IFS=$'\t' read -r from_ver from_url from_size from_sha; do
    rem=$((deadline - $(date +%s)))
    if [ "$rem" -le 15 ]; then
      echo "::warning::deltas: reached total time budget (${total_budget}s) on $key; keeping verified patches" >&2
      break
    fi
    [ -n "$from_ver" ] || continue
    [[ "$from_sha" =~ ^[0-9a-f]{64}$ && "$from_size" =~ ^[1-9][0-9]*$ && "$from_url" =~ $url_re ]] || continue
    case "$seen_shas" in *" $from_sha "*) continue ;; esac
    seen_shas+="$from_sha "

    dl_cap=$((rem < 90 ? rem : 90))
    old_arc="$tdir/old.tar.zst"
    if ! curl -fsSL --retry 1 --connect-timeout 15 --max-time "$dl_cap" -o "$old_arc" "$from_url"; then
      echo "::warning::deltas: failed/timed out downloading $key base $from_ver ($from_url); skipping" >&2; rm -f "$old_arc"; continue
    fi
    if [ "$(size "$old_arc")" != "$from_size" ] || [ "$(sha256 "$old_arc" | cut -c1-64)" != "$from_sha" ]; then
      echo "::warning::deltas: checksum/size mismatch for $key base $from_ver; skipping" >&2; rm -f "$old_arc"; continue
    fi
    old_root=$(unpack_zst "$key" "$old_arc" "$tdir/old") || { rm -f "$old_arc"; continue; }
    rm -f "$old_arc"

    rem=$((deadline - $(date +%s)))
    if [ "$rem" -le 15 ]; then
      echo "::warning::deltas: reached total time budget (${total_budget}s) before diff on $key; keeping verified patches" >&2
      rm -rf "$tdir/old"; break
    fi
    step_cap=$((rem < 180 ? rem : 180))
    patch="$tdir/patch.ocpatch"
    verify_dir="$tdir/verify"
    rm -rf "$patch" "$verify_dir"
    t0=$(date +%s)
    rc=0
    RAYON_NUM_THREADS=$delta_threads run_bounded "$step_cap" "$delta_bin" diff "$old_root" "$new_root" "$patch" \
      --format ocpatch-v1 --from-sha256 "$from_sha" --to-sha256 "$to_sha" --level "$zstd_level" --zstd-threads "$delta_threads" --partitions 1 || rc=$?
    elapsed=$(($(date +%s) - t0))
    if [ "$rc" -ne 0 ]; then
      case "$rc" in
        124) reason="timeout after ${step_cap}s" ;;
        137) reason="SIGKILL (timeout or OOM)" ;;
        *) reason="error" ;;
      esac
      echo "::warning::deltas: diff failed for $key ($from_ver -> $OPENCODE_VERSION): rc=$rc ($reason, elapsed=${elapsed}s); skipping" >&2; rm -rf "$patch" "$tdir/old"; continue
    fi
    psize=$(size "$patch")
    psha=$(sha256 "$patch" | cut -c1-64)
    if [ "$psize" -le 0 ] || [ $((psize * 100)) -ge $((to_size * max_percent)) ] || [ "$psha" = "$to_sha" ] || [ "$psha" = "$from_sha" ]; then
      echo "deltas: discarding $key ($from_ver -> $OPENCODE_VERSION): size=$psize/$to_size (diff=${elapsed}s)" >&2; rm -rf "$patch" "$tdir/old"; continue
    fi
    rem=$((deadline - $(date +%s)))
    step_cap=$((rem < 120 ? (rem > 10 ? rem : 10) : 120))
    if ! run_bounded "$step_cap" "$delta_bin" apply "$old_root" "$patch" "$verify_dir" --expect-from-sha256 "$from_sha" --expect-to-sha256 "$to_sha" \
        || ! verify_tree "$new_root" "$verify_dir"; then
      echo "::warning::deltas: self-verify failed for $key ($from_ver -> $OPENCODE_VERSION, diff=${elapsed}s); discarding" >&2; rm -rf "$patch" "$verify_dir" "$tdir/old"; continue
    fi
    rm -rf "$verify_dir" "$tdir/old"

    fname="opencode-desktop-${key%-zst}-${from_sha:0:12}-to-${to_sha:0:12}.ocpatch"
    cp -f "$patch" "$out_dir/$fname.tmp"
    mv -f "$out_dir/$fname.tmp" "$out_dir/$fname"
    rm -f "$patch"
    jq --arg target_key "$key" --arg file "$fname" --arg from_version "$from_ver" \
      --arg from_sha256 "$from_sha" --arg to_sha256 "$to_sha" --argjson size "$psize" --arg sha256 "$psha" \
      '. + [{target_key: $target_key, file: $file, from_version: $from_version, from_sha256: $from_sha256, to_sha256: $to_sha256, size: $size, sha256: $sha256}]' \
      "$entry_file" > "$entry_file.tmp"
    mv -f "$entry_file.tmp" "$entry_file"
    echo "deltas: verified $fname ($psize B, $((psize * 100 / to_size))% of $to_size B, diff=${elapsed}s)" >&2
  done < <(jq -r --arg k "$key" '.[] | select(.targets[$k] | type == "object") | [.version, (.targets[$k].url // ""), (.targets[$k].size // 0 | tostring), (.targets[$k].sha256 // "")] | @tsv' <<< "$priors" | tr -d '\r')

  rm -rf "$tdir"
}

reap_one() {
  local done_pid rc=0 p
  local -a next_pids=()
  wait -n -p done_pid || rc=$?
  if [ -n "${done_pid:-}" ]; then
    if [ "$rc" -ne 0 ]; then worker_rc=$rc; fi
    running=$((running - 1))
    for p in "${pids[@]}"; do
      if [ "$p" != "$done_pid" ]; then next_pids+=("$p"); fi
    done
    pids=("${next_pids[@]}")
  elif [ "$rc" -eq 127 ]; then
    running=0
    pids=()
  else
    sleep 1
  fi
}

pids=() idx=0 running=0 worker_rc=0
for spec in "${target_specs[@]}"; do
  while [ "$running" -ge "$max_conc" ]; do reap_one; done
  set -m
  process_target "$idx" "${spec%%=*}" "${spec#*=}" &
  pid=$!
  set +m
  pids+=("$pid"); idx=$((idx + 1)); running=$((running + 1))
done
while [ "$running" -gt 0 ]; do reap_one; done
[ "$worker_rc" -eq 0 ] || echo "::warning::One or more delta workers exited non-zero ($worker_rc); keeping verified patches" >&2
