#!/usr/bin/env bash
# generate-desktop-deltas.sh: builds self-verified ocpatch-v1 binary deltas against up to K=3 prior
# non-revoked releases from opencode.ai/update. Runs in an unprivileged job (no secrets / id-token).
. "$(dirname "$0")/lib.sh"

: "${OPENCODE_VERSION:?OPENCODE_VERSION required}"
: "${OPENCODE_CHANNEL:?OPENCODE_CHANNEL required}"
: "${UPDATE_DELTA_BIN:?UPDATE_DELTA_BIN required}"
: "${IN_DIR:?IN_DIR required}"
: "${OUT_DIR:?OUT_DIR required}"

case "$OPENCODE_CHANNEL" in
  latest) wire_channel=latest ;;
  dev|pr) wire_channel=dev ;;
  *) die "Unsupported OPENCODE_CHANNEL '$OPENCODE_CHANNEL'" ;;
esac

feed_url="${OPENCODE_UPDATE_BASE_URL:-https://opencode.ai/update}/api/$wire_channel/desktop/opencode"
history_k=${DELTA_HISTORY_COUNT:-3}
max_percent=${DELTA_MAX_PERCENT:-75}
url_re=${DELTA_ALLOWED_URL_RE:-'^(https://opencode\.ai/files/|http://127\.0\.0\.1:)'}
in_dir=$(posix "$IN_DIR")
out_dir=$(posix "$OUT_DIR")
delta_bin=$(posix "$UPDATE_DELTA_BIN")
js=$(command -v node || command -v bun) || die "node or bun is required"

mkdir -p "$out_dir"
printf '[]\n' > "$out_dir/patches.json"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

fetch_feed() {
  local out=$1 attempt rc status
  for attempt in 1 2 3; do
    rc=0
    status=$(curl -sS --connect-timeout 15 --max-time 30 -w '%{http_code}' "$feed_url" -o "$out") || rc=$?
    if [ "$rc" = 0 ] && { [ "$status" = 200 ] || [ "$status" = 404 ]; }; then
      printf '%s' "$status"; return 0
    fi
    if [ "$rc" = 0 ] && [ "$status" -ge 400 ] && [ "$status" -lt 500 ] && [ "$status" != 429 ]; then
      printf '%s' "$status"; return 0
    fi
    echo "::warning::Desktop feed fetch attempt $attempt failed ($feed_url: rc=$rc status=${status:-none})" >&2
    [ "$attempt" = 3 ] && { [ "$rc" = 0 ] || die "Could not fetch $feed_url"; printf '%s' "$status"; return 0; }
    sleep $((attempt * 2))
  done
}

unpack_zst() {
  local key=$1 arc=$2 dest=$3
  rm -rf "$dest" && mkdir -p "$dest"
  zstd -dc "$arc" | tar -xf - -C "$dest" || return 1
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
status=$(fetch_feed "$feed_json")
if [ "$status" = 404 ] || ! jq -e 'type == "object" and (.metadata | type == "object") and (.metadata.targets | type == "object")' "$feed_json" > /dev/null 2>&1; then
  echo "deltas: no prior Rune targets on $feed_url (status=$status); skipping delta generation" >&2
  exit 0
fi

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
  "windows-x64-zst=$in_dir/sign-desktop-windows-app/opencode-desktop-win-x64.tar.zst"
  "windows-arm64-zst=$in_dir/sign-desktop-windows-app/opencode-desktop-win-arm64.tar.zst"
  "linux-x64-zst=$in_dir/build-desktop-linux-x64/opencode-desktop-linux-x86_64.tar.zst"
  "linux-arm64-zst=$in_dir/build-desktop-linux-arm64/opencode-desktop-linux-arm64.tar.zst"
)

for spec in "${target_specs[@]}"; do
  key=${spec%%=*} arc=${spec#*=}
  [ -s "$arc" ] || { echo "deltas: missing $arc for $key; skipping" >&2; continue; }
  to_sha=$(sha256 "$arc" | cut -c1-64)
  to_size=$(size "$arc")
  new_root=$(unpack_zst "$key" "$arc" "$work/new-$key") || { echo "deltas: could not unpack $arc; skipping" >&2; continue; }
  seen_shas=" $to_sha "

  while IFS=$'\t' read -r from_ver from_url from_size from_sha; do
    [ -n "$from_ver" ] || continue
    [[ "$from_sha" =~ ^[0-9a-f]{64}$ && "$from_size" =~ ^[1-9][0-9]*$ && "$from_url" =~ $url_re ]] || continue
    case "$seen_shas" in *" $from_sha "*) continue ;; esac
    seen_shas+="$from_sha "

    old_arc="$work/old.tar.zst"
    if ! curl -fsSL --retry 3 --connect-timeout 15 --max-time 300 -o "$old_arc" "$from_url"; then
      echo "::warning::deltas: failed to download $key base $from_ver ($from_url); skipping" >&2; continue
    fi
    if [ "$(size "$old_arc")" != "$from_size" ] || [ "$(sha256 "$old_arc" | cut -c1-64)" != "$from_sha" ]; then
      echo "::warning::deltas: checksum/size mismatch for $key base $from_ver; skipping" >&2; rm -f "$old_arc"; continue
    fi
    old_root=$(unpack_zst "$key" "$old_arc" "$work/old-$key") || { rm -f "$old_arc"; continue; }
    rm -f "$old_arc"

    patch="$work/patch.ocpatch"
    verify_dir="$work/verify-$key"
    rm -rf "$patch" "$verify_dir"
    if ! RAYON_NUM_THREADS=2 "$delta_bin" diff "$old_root" "$new_root" "$patch" \
        --format ocpatch-v1 --from-sha256 "$from_sha" --to-sha256 "$to_sha" --level 19 --zstd-threads 2 --partitions 1; then
      echo "::warning::deltas: diff failed for $key ($from_ver -> $OPENCODE_VERSION); skipping" >&2; continue
    fi
    psize=$(size "$patch")
    psha=$(sha256 "$patch" | cut -c1-64)
    if [ "$psize" -le 0 ] || [ $((psize * 100)) -ge $((to_size * max_percent)) ] || [ "$psha" = "$to_sha" ] || [ "$psha" = "$from_sha" ]; then
      echo "deltas: discarding $key ($from_ver -> $OPENCODE_VERSION): size=$psize/$to_size" >&2; rm -f "$patch"; continue
    fi
    if ! "$delta_bin" apply "$old_root" "$patch" "$verify_dir" --expect-from-sha256 "$from_sha" --expect-to-sha256 "$to_sha" \
        || ! verify_tree "$new_root" "$verify_dir"; then
      echo "::warning::deltas: self-verify failed for $key ($from_ver -> $OPENCODE_VERSION); discarding" >&2; rm -rf "$patch" "$verify_dir"; continue
    fi
    rm -rf "$verify_dir" "$work/old-$key"

    fname="opencode-desktop-${key%-zst}-${from_sha:0:12}-to-${to_sha:0:12}.ocpatch"
    mv -f "$patch" "$out_dir/$fname"
    jq --arg target_key "$key" --arg file "$fname" --arg from_version "$from_ver" \
      --arg from_sha256 "$from_sha" --arg to_sha256 "$to_sha" --argjson size "$psize" --arg sha256 "$psha" \
      '. + [{target_key: $target_key, file: $file, from_version: $from_version, from_sha256: $from_sha256, to_sha256: $to_sha256, size: $size, sha256: $sha256}]' \
      "$out_dir/patches.json" > "$work/patches.tmp"
    mv -f "$work/patches.tmp" "$out_dir/patches.json"
    echo "deltas: verified $fname ($psize B, $((psize * 100 / to_size))% of $to_size B)" >&2
  done < <(jq -r --arg k "$key" '.[] | select(.targets[$k] | type == "object") | [.version, (.targets[$k].url // ""), (.targets[$k].size // 0 | tostring), (.targets[$k].sha256 // "")] | @tsv' <<< "$priors" | tr -d '\r')

  rm -rf "$work/new-$key"
done
