#!/usr/bin/env bash
# publish-desktop.sh: publishes Rune desktop binaries, verified ocpatch-v1 deltas, AnomalyFeed targets,
# external download slug aliases, and electron-updater compatibility manifests to opencode.ai/update,
# or adjusts staging/rollout percentage on the live latest release (--set-staging).
. "$(dirname "$0")/lib.sh"

case "${OPENCODE_CHANNEL:-}" in
  latest) wire_channel=latest ;;
  dev|pr) wire_channel=dev ;;
  *) die "Unsupported OPENCODE_CHANNEL '${OPENCODE_CHANNEL:-}'" ;;
esac

feed_url="${OPENCODE_UPDATE_BASE_URL:-https://opencode.ai/update}/api/$wire_channel/desktop/opencode"
rollout_percent=${OPENCODE_STAGING_PERCENTAGE:-100}
[[ "$rollout_percent" =~ ^([0-9]|[1-9][0-9]|100)$ ]] ||
  die "Invalid OPENCODE_STAGING_PERCENTAGE '$rollout_percent' (expected integer 0..100)"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cmd_set_staging() {
  [ "$OPENCODE_CHANNEL" = latest ] || die "--set-staging is only allowed on OPENCODE_CHANNEL=latest"
  local npm_registry=${OPENCODE_NPM_REGISTRY_URL:-https://registry.npmjs.org}
  local npm_latest
  npm_latest=$(curl -fsS "$npm_registry/-/package/@opencode%2fcli/dist-tags" | jq -r '.latest // empty' | tr -d '\r')
  [ "$npm_latest" = "$OPENCODE_VERSION" ] ||
    die "Authoritative npm latest is '${npm_latest:-<missing>}', not '$OPENCODE_VERSION'; refusing set-staging"
  if [ -n "${GH_TOKEN:-}" ] && [ -n "${GH_REPO:-}" ]; then
    local gh_latest
    gh_latest=$(curl -fsS -H "Authorization: Bearer $GH_TOKEN" -H "Accept: application/vnd.github+json" \
      "${OPENCODE_GH_API_URL:-https://api.github.com}/repos/$GH_REPO/releases/latest" | jq -r '.tag_name // empty' | tr -d '\r')
    [ -z "$gh_latest" ] || [ "$gh_latest" = "v$OPENCODE_VERSION" ] ||
      die "Authoritative GitHub latest release is '$gh_latest', not 'v$OPENCODE_VERSION'; refusing set-staging"
  fi
  local live="$work/live.json" status live_ver updated deadline=$(($(date +%s) + ${OPENCODE_STAGING_WAIT_SECONDS:-70}))
  while :; do
    status=$(fetch_url "$feed_url" "$live")
    [ "$status" = 200 ] || die "Could not fetch live latest desktop feed (HTTP $status)"
    live_ver=$(jq -r '.version // empty' "$live" | tr -d '\r')
    if [ "$live_ver" = "$OPENCODE_VERSION" ] && jq -e '.active == true' "$live" > /dev/null; then
      break
    fi
    if [ "$(date +%s)" -ge "$deadline" ]; then
      die "Live latest desktop row is not active for '$OPENCODE_VERSION' (got version='${live_ver:-<missing>}' active=$(jq -r '.active' "$live" 2>/dev/null)); refusing set-staging"
    fi
    sleep "${OPENCODE_STAGING_POLL_INTERVAL:-5}"
  done
  jq -e '.metadata | type == "object" and (.targets | type == "object") and (.files | type == "object") and (.manifests | type == "object")' "$live" > /dev/null ||
    die "Live latest desktop metadata is missing targets/files/manifests"
  updated=$(jq -c --argjson pct "$rollout_percent" '
    .metadata
    | del(.github)
    | .rollout_percent = $pct
    | .manifests |= with_entries(.value |= (if $pct < 100 then .stagingPercentage = $pct else del(.stagingPercentage) end))
  ' "$live")
  publish_update desktop opencode "$updated"
}

feed_manifest() {
  local pct=$1 date_str=$2
  shift 2
  for file in "$@"; do
    jq -n --arg url "https://opencode.ai/files/bin/$OPENCODE_VERSION/$(basename "$file")" \
      --arg sha512 "$(openssl dgst -sha512 -binary "$file" | base64 | tr -d '\r\n')" \
      --argjson size "$(size "$file")" '{url: $url, sha512: $sha512, size: $size}'
  done | jq -s --arg date "$date_str" --argjson pct "$pct" \
    'if $pct < 100 then {files: ., releaseDate: $date, stagingPercentage: $pct} else {files: ., releaseDate: $date} end'
}

cmd_publish() {
  local in_dir=${1:?Usage: publish-desktop.sh --publish <in-dir>}
  in_dir=$(posix "$in_dir")

  local mac_arm64_zst="$in_dir/sign-desktop-macos-arm64/opencode-desktop-mac-arm64.tar.zst"
  local mac_arm64_zip="$in_dir/sign-desktop-macos-arm64/opencode-desktop-mac-arm64.zip"
  local mac_arm64_dmg="$in_dir/sign-desktop-macos-arm64/opencode-desktop-mac-arm64.dmg"
  local mac_x64_zst="$in_dir/sign-desktop-macos-x64/opencode-desktop-mac-x64.tar.zst"
  local mac_x64_zip="$in_dir/sign-desktop-macos-x64/opencode-desktop-mac-x64.zip"
  local mac_x64_dmg="$in_dir/sign-desktop-macos-x64/opencode-desktop-mac-x64.dmg"
  local win_x64_zst="$in_dir/sign-desktop-windows-app/opencode-desktop-win-x64.tar.zst"
  local win_x64_zip="$in_dir/sign-desktop-windows-app/opencode-desktop-win-x64.zip"
  local win_x64_setup="$in_dir/sign-desktop-windows/opencode-desktop-win-x64.exe"
  local win_arm64_zst="$in_dir/sign-desktop-windows-app/opencode-desktop-win-arm64.tar.zst"
  local win_arm64_zip="$in_dir/sign-desktop-windows-app/opencode-desktop-win-arm64.zip"
  local win_arm64_setup="$in_dir/sign-desktop-windows/opencode-desktop-win-arm64.exe"
  local lin_x64_zst="$in_dir/build-desktop-linux-x64/opencode-desktop-linux-x86_64.tar.zst"
  local lin_x64_app="$in_dir/build-desktop-linux-x64/opencode-desktop-linux-x86_64.AppImage"
  local lin_x64_deb="$in_dir/build-desktop-linux-x64/opencode-desktop-linux-amd64.deb"
  local lin_x64_rpm="$in_dir/build-desktop-linux-x64/opencode-desktop-linux-x86_64.rpm"
  local lin_arm64_zst="$in_dir/build-desktop-linux-arm64/opencode-desktop-linux-arm64.tar.zst"
  local lin_arm64_app="$in_dir/build-desktop-linux-arm64/opencode-desktop-linux-arm64.AppImage"
  local lin_arm64_deb="$in_dir/build-desktop-linux-arm64/opencode-desktop-linux-arm64.deb"
  local lin_arm64_rpm="$in_dir/build-desktop-linux-arm64/opencode-desktop-linux-aarch64.rpm"

  local -a all_files=(
    "$mac_arm64_zst" "$mac_arm64_zip" "$mac_arm64_dmg"
    "$mac_x64_zst" "$mac_x64_zip" "$mac_x64_dmg"
    "$win_x64_zst" "$win_x64_zip" "$win_x64_setup"
    "$win_arm64_zst" "$win_arm64_zip" "$win_arm64_setup"
    "$lin_x64_zst" "$lin_x64_app" "$lin_x64_deb" "$lin_x64_rpm"
    "$lin_arm64_zst" "$lin_arm64_app" "$lin_arm64_deb" "$lin_arm64_rpm"
  )
  local f
  for f in "${all_files[@]}"; do test -s "$f" || die "Missing desktop release file: $f"; done

  # Fetch prior feed for history + revoked_versions; fail closed on malformed HTTP 200 so history/revocations never silently reset.
  local live="$work/live.json" status history='[]' revoked='[]'
  status=$(fetch_url "$feed_url" "$live")
  if [ "$status" = 200 ]; then
    jq -e 'type == "object" and (.version | type == "string") and (.metadata | type == "object")' "$live" > /dev/null 2>&1 ||
      die "Malformed HTTP 200 JSON from live desktop feed $feed_url"
    jq -e '
      def slot_ok($o; $k): ($o | has($k) | not) or (($o[$k] | type == "array") and ($o[$k] | all(type == "string")));
      slot_ok(.metadata; "revoked_versions") and slot_ok(.metadata; "revokedVersions") and slot_ok(.; "revoked_versions") and slot_ok(.; "revokedVersions")
    ' "$live" > /dev/null || die "Malformed revoked_versions in live desktop feed $feed_url"
    revoked=$(jq -c '[(.metadata.revoked_versions // []), (.metadata.revokedVersions // []), (.revoked_versions // []), (.revokedVersions // [])] | add | unique' "$live")
    if jq -e --arg v "$OPENCODE_VERSION" 'index($v) != null' <<< "$revoked" > /dev/null; then
      die "Refusing to publish revoked desktop version $OPENCODE_VERSION"
    fi
    if jq -e '.metadata | has("targets")' "$live" > /dev/null; then
      jq -e '.metadata.targets | type == "object"' "$live" > /dev/null ||
        die "Malformed metadata.targets in live desktop feed $feed_url"
      history=$(jq -c --arg cur "$OPENCODE_VERSION" '
        ([{version: .version, targets: .metadata.targets}]
         + ((.metadata.history // []) | if type == "array" then map(select(type == "object" and (.version | type == "string") and (.targets | type == "object"))) else [] end))
        | reduce .[] as $e ({seen: [$cur], out: []};
            if (.seen | index($e.version) != null) then .
            else {seen: (.seen + [$e.version]), out: (.out + [{version: $e.version, targets: ($e.targets | with_entries(.value |= del(.patches)))}])} end)
        | .out[:8]
      ' "$live")
    else
      jq -e '(.metadata.files | type == "object") and (.metadata.manifests | type == "object")' "$live" > /dev/null ||
        die "Unexpected HTTP 200 envelope from live desktop feed $feed_url (missing metadata.targets and not a valid legacy Electron feed)"
    fi
  elif [ "$status" != 404 ]; then
    die "Live desktop feed $feed_url returned HTTP $status"
  fi

  # Verify ocpatch-v1 headers (data-only) before uploading patches.
  local patches_map='{}'
  local -a patch_files=()
  local patches_json="$in_dir/desktop-deltas/patches.json"
  if [ -s "$patches_json" ] && [ "$(jq 'length' "$patches_json")" -gt 0 ]; then
    local js verified_json="$work/verified-patches.json"
    js=$(command -v node || command -v bun) || die "node or bun is required to verify delta patches"
    "$js" -e '
      const { createHash } = require("node:crypto"), fs = require("node:fs"), path = require("node:path");
      const die = (m) => { console.error(m); process.exit(1); };
      const [pjson, pdir, ver, outPath, ...specs] = process.argv.slice(1);
      const zstInfo = {};
      for (const s of specs) {
        const i = s.indexOf("="), k = s.slice(0, i), p = s.slice(i + 1), b = fs.readFileSync(p);
        zstInfo[k] = [b.length, createHash("sha256").update(b).digest("hex")];
      }
      const entries = JSON.parse(fs.readFileSync(pjson, "utf8"));
      if (!Array.isArray(entries)) die("patches.json must be a JSON array");
      const out = {}, files = [], seen = new Set();
      for (const e of entries) {
        const { target_key: k, file: fn, from_version: fver, from_sha256: fsha, to_sha256: tsha, size: sz, sha256: psha } = e;
        if (!zstInfo[k] || !/^[A-Za-z0-9._-]+\.ocpatch$/.test(fn)) die("bad patch entry " + k + "/" + fn);
        const [zsize, zsha] = zstInfo[k];
        if (tsha !== zsha || fsha === zsha || !/^[0-9a-f]{64}$/.test(fsha) || !/^[0-9a-f]{64}$/.test(psha)) die("digest mismatch " + fn);
        if (seen.has(k + ":" + fsha)) die("duplicate patch " + k + "/" + fsha);
        seen.add(k + ":" + fsha);
        const pp = pdir.replace(/\\/g, "/").replace(/\/+$/, "") + "/" + fn, st = fs.lstatSync(pp);
        if (!st.isFile() || st.isSymbolicLink()) die("missing patch " + pp);
        const buf = fs.readFileSync(pp);
        if (buf.length !== sz || buf.length <= 0 || buf.length * 100 >= zsize * 75) die("invalid patch size " + fn);
        if (buf.subarray(0, 8).toString("ascii") !== "OCPTCH01") die("bad magic " + fn);
        const hlen = buf.readUInt32LE(8);
        if (hlen === 0 || hlen > 4 * 1024 * 1024 || 12 + hlen > buf.length) die("bad header len " + fn);
        const hdr = JSON.parse(buf.subarray(12, 12 + hlen).toString("utf8"));
        if (hdr.format !== "ocpatch-v1" || hdr.from_sha256 !== fsha || hdr.to_sha256 !== zsha) die("header mismatch " + fn);
        if (createHash("sha256").update(buf).digest("hex") !== psha) die("sha256 mismatch " + fn);
        (out[k] ||= []).push({ format: "ocpatch-v1", from_version: fver, from_sha256: fsha, url: "https://opencode.ai/files/bin/" + ver + "/" + fn, size: sz, sha256: psha });
        files.push(pp);
      }
      fs.writeFileSync(outPath, JSON.stringify({ map: out, files }));
    ' "$patches_json" "$in_dir/desktop-deltas" "$OPENCODE_VERSION" "$verified_json" \
      "macos-arm64-zst=$mac_arm64_zst" "macos-x64-zst=$mac_x64_zst" \
      "windows-x64-zst=$win_x64_zst" "windows-arm64-zst=$win_arm64_zst" \
      "linux-x64-zst=$lin_x64_zst" "linux-arm64-zst=$lin_arm64_zst" || die "Delta patch verification failed"
    patches_map=$(jq -c '.map' "$verified_json")
    while IFS= read -r pf; do [ -n "$pf" ] && patch_files+=("$pf"); done < <(jq -r '.files[]' "$verified_json" | tr -d '\r')
  fi

  local uploaded files targets manifests metadata notes_url date_str
  uploaded=$(upload_files "${all_files[@]}" "${patch_files[@]}")
  targets=$(jq -n --argjson f "$uploaded" --argjson p "$patches_map" '
    def t($name): $f[$name] // error("missing uploaded file " + $name);
    def tz($key; $name): t($name) + (if ($p[$key] // [] | length) > 0 then {patches: $p[$key]} else {} end);
    {
      "macos-arm64-zst": tz("macos-arm64-zst"; "opencode-desktop-mac-arm64.tar.zst"),
      "macos-arm64": t("opencode-desktop-mac-arm64.zip"),
      "macos-arm64-dmg": t("opencode-desktop-mac-arm64.dmg"),
      "macos-x64-zst": tz("macos-x64-zst"; "opencode-desktop-mac-x64.tar.zst"),
      "macos-x64": t("opencode-desktop-mac-x64.zip"),
      "macos-x64-dmg": t("opencode-desktop-mac-x64.dmg"),
      "windows-x64-zst": tz("windows-x64-zst"; "opencode-desktop-win-x64.tar.zst"),
      "windows-x64": t("opencode-desktop-win-x64.zip"),
      "windows-x64-setup": t("opencode-desktop-win-x64.exe"),
      "windows-arm64-zst": tz("windows-arm64-zst"; "opencode-desktop-win-arm64.tar.zst"),
      "windows-arm64": t("opencode-desktop-win-arm64.zip"),
      "windows-arm64-setup": t("opencode-desktop-win-arm64.exe"),
      "linux-x64-zst": tz("linux-x64-zst"; "opencode-desktop-linux-x86_64.tar.zst"),
      "linux-x64-appimage": t("opencode-desktop-linux-x86_64.AppImage"),
      "linux-x64-deb": t("opencode-desktop-linux-amd64.deb"),
      "linux-x64-rpm": t("opencode-desktop-linux-x86_64.rpm"),
      "linux-arm64-zst": tz("linux-arm64-zst"; "opencode-desktop-linux-arm64.tar.zst"),
      "linux-arm64-appimage": t("opencode-desktop-linux-arm64.AppImage"),
      "linux-arm64-deb": t("opencode-desktop-linux-arm64.deb"),
      "linux-arm64-rpm": t("opencode-desktop-linux-aarch64.rpm")
    }
  ')
  files=$(jq -n --argjson f "$uploaded" '
    $f + {
      "macos-arm64-dmg": $f["opencode-desktop-mac-arm64.dmg"],
      "macos-x64-dmg": $f["opencode-desktop-mac-x64.dmg"],
      "windows-x64-setup": $f["opencode-desktop-win-x64.exe"],
      "windows-arm64-setup": $f["opencode-desktop-win-arm64.exe"],
      "linux-x64-appimage": $f["opencode-desktop-linux-x86_64.AppImage"],
      "linux-x86_64-appimage": $f["opencode-desktop-linux-x86_64.AppImage"],
      "linux-x64-deb": $f["opencode-desktop-linux-amd64.deb"],
      "linux-x86_64-deb": $f["opencode-desktop-linux-amd64.deb"],
      "linux-x64-rpm": $f["opencode-desktop-linux-x86_64.rpm"],
      "linux-x86_64-rpm": $f["opencode-desktop-linux-x86_64.rpm"],
      "linux-arm64-appimage": $f["opencode-desktop-linux-arm64.AppImage"],
      "linux-aarch64-appimage": $f["opencode-desktop-linux-arm64.AppImage"],
      "linux-arm64-deb": $f["opencode-desktop-linux-arm64.deb"],
      "linux-aarch64-deb": $f["opencode-desktop-linux-arm64.deb"],
      "linux-arm64-rpm": $f["opencode-desktop-linux-aarch64.rpm"],
      "linux-aarch64-rpm": $f["opencode-desktop-linux-aarch64.rpm"]
    }
  ')

  date_str=$(date -u +%Y-%m-%dT%H:%M:%S.000Z)
  manifests=$(jq -n \
    --argjson win "$(feed_manifest "$rollout_percent" "$date_str" "$win_arm64_setup" "$win_x64_setup")" \
    --argjson mac "$(feed_manifest "$rollout_percent" "$date_str" "$mac_arm64_zip" "$mac_arm64_dmg" "$mac_x64_zip" "$mac_x64_dmg")" \
    --argjson lin "$(feed_manifest "$rollout_percent" "$date_str" "$lin_x64_app" "$lin_x64_deb" "$lin_x64_rpm")" \
    --argjson larm "$(feed_manifest "$rollout_percent" "$date_str" "$lin_arm64_app" "$lin_arm64_deb" "$lin_arm64_rpm")" \
    '{"desktop.yml": $win, "desktop-mac.yml": $mac, "desktop-linux.yml": $lin, "desktop-linux-arm64.yml": $larm}')

  notes_url="https://github.com/anomalyco/opencode"
  [ "$OPENCODE_CHANNEL" != latest ] || notes_url="https://github.com/anomalyco/opencode/releases/tag/v$OPENCODE_VERSION"
  metadata=$(jq -n --arg notes_url "$notes_url" --argjson rollout_percent "$rollout_percent" \
    --argjson revoked_versions "$revoked" --argjson targets "$targets" --argjson history "$history" \
    --argjson files "$files" --argjson manifests "$manifests" \
    '{notes_url: $notes_url, rollout_percent: $rollout_percent, revoked_versions: $revoked_versions, targets: $targets, history: $history, files: $files, manifests: $manifests}')
  publish_update desktop opencode "$metadata"
}

case "${1:-}" in
  --publish) shift; cmd_publish "$@" ;;
  --set-staging) shift; cmd_set_staging "$@" ;;
  *) die "Usage: publish-desktop.sh --publish <in-dir> | --set-staging" ;;
esac
