#!/usr/bin/env bash
# publish-desktop.sh: publishes Rune desktop binaries, verified ocpatch-v1 deltas, AnomalyFeed targets,
# external download slug aliases, and electron-updater compatibility manifests to opencode.ai/update,
# adjusts staging/rollout percentage (--set-staging), or revokes bad desktop version(s) (--revoke).
. "$(dirname "$0")/lib.sh"

case "${OPENCODE_CHANNEL:-}" in
  latest) wire_channel=latest ;;
  dev|pr) wire_channel=dev ;;
  *) die "Unsupported OPENCODE_CHANNEL '${OPENCODE_CHANNEL:-}'" ;;
esac

update_base="https://opencode.ai/update"
if dry_run && [[ "${OPENCODE_UPDATE_BASE_URL:-}" =~ ^http://127\.0\.0\.1:[0-9]+$ ]]; then
  update_base="$OPENCODE_UPDATE_BASE_URL"
fi
feed_url="$update_base/api/$wire_channel/desktop/opencode"
rollout_percent=${OPENCODE_STAGING_PERCENTAGE:-100}
[[ "$rollout_percent" =~ ^([0-9]|[1-9][0-9]|100)$ ]] ||
  die "Invalid OPENCODE_STAGING_PERCENTAGE '$rollout_percent' (expected integer 0..100)"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cmd_set_staging() {
  [ "$OPENCODE_CHANNEL" = latest ] || die "--set-staging is only allowed on OPENCODE_CHANNEL=latest"
  local live="$work/live.json" status live_ver updated
  status=$(fetch_url "$feed_url" "$live")
  [ "$status" = 200 ] || die "Could not fetch live latest desktop feed (HTTP $status)"
  jq -e '
    type == "object" and (.version | type == "string") and (.metadata | type == "object")
    and .channel == "latest" and .name == "desktop" and .distribution == "opencode"
  ' "$live" > /dev/null 2>&1 ||
    die "Malformed or mismatched HTTP 200 JSON from live latest desktop feed $feed_url (expected latest/desktop/opencode)"
  if jq -e '.active == false' "$live" > /dev/null 2>&1; then
    die "Live latest desktop feed $feed_url returned an inactive rollout fallback (.active == false, version=$(jq -r '.version // "unknown"' "$live")). Set the 'latest' rollout duration to 0 hours (duration_hours=0) in https://opencode.ai/update/admin and retry."
  fi
  jq -e '.active == true' "$live" > /dev/null 2>&1 ||
    die "Live latest desktop feed $feed_url is missing authoritative .active == true state; refusing set-staging"
  live_ver=$(jq -r '.version // empty' "$live" | tr -d '\r')
  [ "$live_ver" = "$OPENCODE_VERSION" ] ||
    die "Live latest desktop version is '$live_ver' (expected '$OPENCODE_VERSION'); refusing set-staging"
  if jq -e --arg v "$OPENCODE_VERSION" '[(.metadata.revoked_versions // []), (.metadata.revokedVersions // []), (.revoked_versions // []), (.revokedVersions // [])] | add | index($v) != null' "$live" > /dev/null 2>&1; then
    die "Refusing set-staging for revoked desktop version $OPENCODE_VERSION"
  fi
  jq -e '.metadata | type == "object" and (.targets | type == "object") and (.files | type == "object") and (.manifests | type == "object")' "$live" > /dev/null ||
    die "Live latest desktop metadata is missing targets/files/manifests"
  jq -c --argjson pct "$rollout_percent" '
    .metadata
    | (if (.release_github == null and (.github | type == "object")) then .release_github = .github else . end)
    | del(.github)
    | .rollout_percent = $pct
    | .manifests |= with_entries(.value |= (if $pct < 100 then .stagingPercentage = $pct else del(.stagingPercentage) end))
  ' "$live" > "$work/metadata.json"
  publish_update desktop opencode "@$work/metadata.json"
}

cmd_revoke() {
  [ $# -ge 1 ] || die "Usage: publish-desktop.sh --revoke <ver> [ver...]"
  local raw_ver
  for raw_ver in "$@"; do
    [[ "$raw_ver" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] ||
      die "Invalid desktop version '$raw_ver' for --revoke"
  done
  local rev_json live="$work/live.json" status payload target_ver metadata
  rev_json=$(printf '%s\n' "$@" | jq -R . | jq -cs 'unique')

  status=$(fetch_url "$feed_url" "$live")
  [ "$status" = 200 ] || die "Could not fetch live $wire_channel desktop feed $feed_url for revoke (HTTP $status)"
  jq -e --arg ch "$wire_channel" '
    type == "object" and (.version | type == "string") and (.metadata | type == "object")
    and .channel == $ch and .name == "desktop" and .distribution == "opencode"
  ' "$live" > /dev/null 2>&1 ||
    die "Malformed or mismatched HTTP 200 JSON from live desktop feed $feed_url (expected channel=$wire_channel, name=desktop, distribution=opencode)"
  if jq -e '.active == false' "$live" > /dev/null 2>&1; then
    die "Live desktop feed $feed_url returned an inactive rollout fallback (.active == false, version=$(jq -r '.version // "unknown"' "$live")). Set the '$wire_channel' rollout duration to 0 hours (duration_hours=0) in https://opencode.ai/update/admin and retry."
  fi
  jq -e '.active == true' "$live" > /dev/null 2>&1 ||
    die "Live desktop feed $feed_url is missing authoritative .active == true state; refusing revoke"
  jq -e '
    def obj_map: type == "object" and all(.[]; type == "object");
    def slot_ok($o; $k): ($o | has($k) | not) or (($o[$k] | type == "array") and ($o[$k] | all(type == "string")));
    (.metadata.targets | obj_map)
    and slot_ok(.metadata; "revoked_versions") and slot_ok(.metadata; "revokedVersions")
    and slot_ok(.; "revoked_versions") and slot_ok(.; "revokedVersions")
    and ((.metadata | has("history") | not) or (.metadata.history | type == "array"))
  ' "$live" > /dev/null 2>&1 ||
    die "Live desktop feed $feed_url is missing authoritative Rune metadata.targets or has malformed metadata; refusing revoke"

  jq -e --arg ch "$wire_channel" --argjson revs "$rev_json" '
    def required_targets: [
      "macos-arm64-zst","macos-arm64","macos-arm64-dmg",
      "macos-x64-zst","macos-x64","macos-x64-dmg",
      "windows-x64-zst","windows-x64","windows-x64-setup",
      "windows-arm64-zst","windows-arm64","windows-arm64-setup",
      "linux-x64-zst","linux-x64-appimage","linux-x64-deb","linux-x64-rpm",
      "linux-arm64-zst","linux-arm64-appimage","linux-arm64-deb","linux-arm64-rpm"
    ];
    def required_manifests: ["desktop.yml","desktop-mac.yml","desktop-linux.yml","desktop-linux-arm64.yml"];
    def valid_file:
      type == "object"
      and (.url | type == "string" and test("^https://opencode\\.ai/files/"))
      and (.size | type == "number" and . > 0 and . == floor)
      and (.sha256 | type == "string" and test("^[0-9a-f]{64}$"));
    def norm_meta:
      (if (.release_github == null and (.github | type == "object")) then .release_github = .github else . end)
      | del(.github, .revokedVersions);
    def complete_entry:
      type == "object"
      and (.version | type == "string")
      and (.targets | type == "object")
      and (.targets as $t | all(required_targets[]; ($t[.] | valid_file)))
      and (.files | type == "object") and ((.files | length) > 0)
      and (.manifests | type == "object")
      and (.manifests as $m | all(required_manifests[]; ($m[.] | type == "object" and (.files | type == "array" and length > 0))));
    (([(.metadata.revoked_versions // []), (.metadata.revokedVersions // []), (.revoked_versions // []), (.revokedVersions // [])] | add) + $revs | unique) as $rev
    | (.version) as $cur
    | ((.metadata.history // []) | map(select(type == "object" and (.version | type == "string") and (.targets | type == "object")))) as $hist
    | if ($rev | index($cur) != null) then
        ([$hist[] | . as $e | select(($rev | index($e.version) == null) and ($e | complete_entry))]) as $candidates
        | if ($candidates | length) > 0 then
            ($candidates[0]) as $next
            | {
                paused: false,
                version: $next.version,
                metadata: ({
                  notes_url: ($next.notes_url // (if $ch == "latest" then "https://github.com/anomalyco/opencode/releases/tag/v" + $next.version else "https://github.com/anomalyco/opencode" end)),
                  rollout_percent: 100,
                  revoked_versions: $rev,
                  targets: ($next.targets | with_entries(.value |= del(.patches))),
                  history: ([$hist[] | select(.version != $next.version)][:8]),
                  files: $next.files,
                  manifests: ($next.manifests | with_entries(.value |= del(.stagingPercentage)))
                } + (if $ch != "latest" and ($next.highlights | type) == "array" then {highlights: $next.highlights} else {} end))
              }
          else
            {
              paused: true,
              version: .version,
              metadata: (
                .metadata | norm_meta
                | del(.required)
                | .revoked_versions = $rev
                | .rollout_percent = 0
                | if (.manifests | type) == "object" then .manifests |= with_entries(.value |= (.stagingPercentage = 0)) else . end
              )
            }
          end
      else
        {
          paused: false,
          version: .version,
          metadata: (
            .metadata | norm_meta
            | .revoked_versions = $rev
          )
        }
      end
  ' "$live" > "$work/payload.json" || die "Failed to compute revoked desktop manifest for $*"

  if jq -e '.paused == true' "$work/payload.json" > /dev/null && jq -e '.minimum == true' "$live" > /dev/null; then
    die "Cannot pause desktop version $(jq -r '.version' "$live") while server-side minimum=true is set (rune-update ignores rollout_percent=0 when minimum=true). Clear minimum in https://opencode.ai/update/admin first, then re-run revoke_desktop."
  fi
  target_ver=$(jq -er '.version' "$work/payload.json" | tr -d '\r')
  jq -c '.metadata' "$work/payload.json" > "$work/metadata.json"
  OPENCODE_CHANNEL="$wire_channel" OPENCODE_VERSION="$target_ver" publish_update desktop opencode "@$work/metadata.json"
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
  local win_x64_zst="$in_dir/sign-desktop-windows-zst-x64/opencode-desktop-win-x64.tar.zst"
  local win_x64_zip="$in_dir/sign-desktop-windows-zip/opencode-desktop-win-x64.zip"
  local win_x64_setup="$in_dir/sign-desktop-windows/opencode-desktop-win-x64.exe"
  local win_arm64_zst="$in_dir/sign-desktop-windows-zst-arm64/opencode-desktop-win-arm64.tar.zst"
  local win_arm64_zip="$in_dir/sign-desktop-windows-zip/opencode-desktop-win-arm64.zip"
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

  # Fetch prior feed via shared fail-closed validator (rejects rollout-hidden 404, malformed 200, inactive fallback, and revoked target version).
  local live="$work/live.json" feed_kind
  printf '[]\n' > "$work/history.json"
  printf '[]\n' > "$work/revoked.json"
  feed_kind=$(read_desktop_feed "$feed_url" "$live" "$wire_channel" "$OPENCODE_VERSION")
  if [ "$feed_kind" != empty ]; then
    jq -c '[(.metadata.revoked_versions // []), (.metadata.revokedVersions // []), (.revoked_versions // []), (.revokedVersions // [])] | add | unique' "$live" > "$work/revoked.json"
  fi
  local valid_hl='def valid_highlights: type == "array" and length <= 5 and all(.[]; type == "object" and (keys - ["title", "description"] | length == 0) and (.title | type == "string" and length > 0 and length <= 80) and (.description | type == "string" and length > 0 and length <= 320));'
  if [ "$feed_kind" = rune ]; then
    jq -c --arg cur "$OPENCODE_VERSION" --arg ch "$OPENCODE_CHANNEL" "$valid_hl"'
      ([{version: .version, targets: .metadata.targets, files: .metadata.files, manifests: .metadata.manifests, notes_url: .metadata.notes_url, highlights: .metadata.highlights}]
       + ((.metadata.history // []) | if type == "array" then map(select(type == "object" and (.version | type == "string") and (.targets | type == "object"))) else [] end))
      | reduce .[] as $e ({seen: [$cur], out: []};
          if (.seen | index($e.version) != null) then .
          else {seen: (.seen + [$e.version]), out: (.out + [
            {version: $e.version, targets: ($e.targets | with_entries(.value |= del(.patches)))}
            + (if ($e.files | type) == "object" then {files: $e.files} else {} end)
            + (if ($e.manifests | type) == "object" then {manifests: $e.manifests} else {} end)
            + (if ($e.notes_url | type) == "string" then {notes_url: $e.notes_url} else {} end)
            + (if $ch != "latest" and ($e.highlights | valid_highlights) then {highlights: $e.highlights} else {} end)
          ])} end)
      | .out[:8]
    ' "$live" > "$work/history.json"
  fi

  # Verify ocpatch-v1 headers, digests, and manifest file lists against signed .tar.zst targets before uploading patches.
  local patches_map='{}'
  local -a patch_files=()
  local patches_json="$in_dir/desktop-deltas/patches.json"
  if [ -s "$patches_json" ] && [ "$(jq 'length' "$patches_json")" -gt 0 ]; then
    local js verified_json="$work/verified-patches.json"
    js=$(command -v node || command -v bun) || die "node or bun is required to verify delta patches"
    cat <<'NODE_EOF' > "$work/verify-deltas.cjs"
      const { createHash } = require("node:crypto"), { spawnSync } = require("node:child_process"), fs = require("node:fs"), zlib = require("node:zlib");
      const die = (m) => { console.error(m); process.exit(1); };
      const [pjson, pdir, ver, outPath, ...specs] = process.argv.slice(2);
      const zstInfo = {};
      for (const s of specs) {
        const i = s.indexOf("="), k = s.slice(0, i), p = s.slice(i + 1), b = fs.readFileSync(p);
        zstInfo[k] = [b.length, createHash("sha256").update(b).digest("hex"), p];
      }
      const hasZstd = spawnSync("bash", ["-c", "command -v zstd >/dev/null 2>&1"]).status === 0;
      const listTarZst = (p) => {
        if (hasZstd) {
          const r = spawnSync("bash", ["-c", "set -euo pipefail; t=$(mktemp); trap 'rm -f \"$t\"' EXIT; zstd -dc \"$1\" > \"$t\"; tar -tf \"$t\"", "_", p], { encoding: "utf8", maxBuffer: 32 * 1024 * 1024 });
          if (r.error || r.status !== 0) die("failed to list " + p + ": " + (r.stderr || r.error));
          return r.stdout;
        }
        if (typeof zlib.zstdDecompressSync === "function") {
          const tarBuf = zlib.zstdDecompressSync(fs.readFileSync(p));
          const t = spawnSync("tar", ["-tf", "-"], { input: tarBuf, encoding: "utf8", maxBuffer: 32 * 1024 * 1024 });
          if (t.error || t.status !== 0) die("tar -tf failed for " + p + ": " + (t.stderr || t.error));
          return t.stdout;
        }
        const direct = spawnSync("tar", ["--zstd", "-tf", p], { encoding: "utf8", maxBuffer: 32 * 1024 * 1024 });
        if (direct.error || direct.status !== 0) die("failed to list " + p + ": " + (direct.stderr || direct.error));
        return direct.stdout;
      };
      const tarFilesCache = {};
      const tarFilesFor = (k, p) => {
        if (tarFilesCache[k]) return tarFilesCache[k];
        const norm = [];
        for (const raw of listTarZst(p).split(/\r?\n/)) {
          const s = raw.replace(/^(?:\.\/)+/, "");
          if (!s || s === "." || s.endsWith("/")) continue;
          norm.push(s);
        }
        let out = norm;
        if (k.startsWith("macos-")) {
          let root = null;
          out = [];
          for (const s of norm) {
            const slash = s.indexOf("/");
            if (slash <= 0) die("unexpected top-level macOS archive entry in " + p + ": " + s);
            const head = s.slice(0, slash);
            if (!head.endsWith(".app")) die("unexpected macOS bundle root in " + p + ": " + head);
            if (root === null) root = head;
            else if (root !== head) die("multiple macOS .app roots in " + p + ": " + root + " vs " + head);
            out.push(s.slice(slash + 1));
          }
        }
        out.sort();
        if (out.length === 0) die("empty target archive " + p);
        for (let i = 1; i < out.length; i++) if (out[i] === out[i - 1]) die("duplicate tar entry in " + p + ": " + out[i]);
        return (tarFilesCache[k] = out);
      };
      const entries = JSON.parse(fs.readFileSync(pjson, "utf8"));
      if (!Array.isArray(entries)) die("patches.json must be a JSON array");
      const out = {}, files = [], seen = new Set();
      for (const e of entries) {
        const { target_key: k, file: fn, from_version: fver, from_sha256: fsha, to_sha256: tsha, size: sz, sha256: psha } = e;
        if (!zstInfo[k] || !/^[A-Za-z0-9._-]+\.ocpatch$/.test(fn)) die("bad patch entry " + k + "/" + fn);
        const [zsize, zsha, zpath] = zstInfo[k];
        if (tsha !== zsha || fsha === zsha || !/^[0-9a-f]{64}$/.test(fsha) || !/^[0-9a-f]{64}$/.test(psha)) die("digest mismatch " + fn);
        if (seen.has(k + ":" + fsha)) die("duplicate patch " + k + "/" + fsha);
        seen.add(k + ":" + fsha);
        const pp = pdir.replace(/\\/g, "/").replace(/\/+$/, "") + "/" + fn, st = fs.lstatSync(pp);
        if (!st.isFile() || st.isSymbolicLink()) die("missing patch " + pp);
        const buf = fs.readFileSync(pp);
        if (buf.length !== sz || buf.length <= 0 || buf.length * 100 >= zsize * 75) die("invalid patch size " + fn);
        if (!buf.subarray(0, 8).equals(Buffer.from("OCPTCH01"))) die("bad magic " + fn);
        const hlen = buf.readUInt32LE(8);
        if (hlen === 0 || hlen > 4 * 1024 * 1024 || 12 + hlen > buf.length) die("bad header len " + fn);
        const hdr = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(buf.subarray(12, 12 + hlen)));
        if (hdr.format !== "ocpatch-v1" || hdr.from_sha256 !== fsha || hdr.to_sha256 !== zsha) die("header mismatch " + fn);
        if (!Array.isArray(hdr.entries) || hdr.entries.length === 0) die("empty patch entries " + fn);
        const pFiles = [];
        for (const ent of hdr.entries) {
          if (!ent || typeof ent !== "object" || typeof ent.path !== "string" || !ent.path || ent.path.startsWith("/") || ent.path.endsWith("/") || ent.path.includes("\\") || ent.path.split("/").some((seg) => !seg || seg === "." || seg === "..")) {
            die("invalid patch entry path in " + fn);
          }
          pFiles.push(ent.path);
        }
        pFiles.sort();
        for (let i = 1; i < pFiles.length; i++) if (pFiles[i] === pFiles[i - 1]) die("duplicate patch entry path in " + fn + ": " + pFiles[i]);
        const tFiles = tarFilesFor(k, zpath);
        if (pFiles.length !== tFiles.length || pFiles.some((x, i) => x !== tFiles[i])) {
          die("patch file list mismatch for " + fn + " (patch=" + pFiles.length + ", target=" + tFiles.length + ")");
        }
        if (createHash("sha256").update(buf).digest("hex") !== psha) die("sha256 mismatch " + fn);
        (out[k] ||= []).push({ format: "ocpatch-v1", from_version: fver, from_sha256: fsha, url: "https://opencode.ai/files/bin/" + ver + "/" + fn, size: sz, sha256: psha });
        files.push(pp);
      }
      fs.writeFileSync(outPath, JSON.stringify({ map: out, files }));
NODE_EOF
    "$js" "$work/verify-deltas.cjs" "$patches_json" "$in_dir/desktop-deltas" "$OPENCODE_VERSION" "$verified_json" \
      "macos-arm64-zst=$mac_arm64_zst" "macos-x64-zst=$mac_x64_zst" \
      "windows-x64-zst=$win_x64_zst" "windows-arm64-zst=$win_arm64_zst" \
      "linux-x64-zst=$lin_x64_zst" "linux-arm64-zst=$lin_arm64_zst" || die "Delta patch verification failed"
    patches_map=$(jq -c '.map' "$verified_json")
    while IFS= read -r pf; do [ -n "$pf" ] && patch_files+=("$pf"); done < <(jq -r '.files[]' "$verified_json" | tr -d '\r')
  fi

  local notes_url date_str
  printf '%s\n' "$patches_map" > "$work/patches-map.json"
  upload_files "${all_files[@]}" "${patch_files[@]}" > "$work/uploaded.json"
  jq -n --slurpfile fa "$work/uploaded.json" --slurpfile pa "$work/patches-map.json" '
    ($fa[0]) as $f | ($pa[0]) as $p |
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
  ' > "$work/targets.json"
  jq -n --slurpfile fa "$work/uploaded.json" '
    ($fa[0]) as $f | $f + {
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
  ' > "$work/files.json"

  date_str=$(date -u +%Y-%m-%dT%H:%M:%S.000Z)
  jq -n \
    --argjson win "$(feed_manifest "$rollout_percent" "$date_str" "$win_arm64_setup" "$win_x64_setup")" \
    --argjson mac "$(feed_manifest "$rollout_percent" "$date_str" "$mac_arm64_zip" "$mac_arm64_dmg" "$mac_x64_zip" "$mac_x64_dmg")" \
    --argjson lin "$(feed_manifest "$rollout_percent" "$date_str" "$lin_x64_app" "$lin_x64_deb" "$lin_x64_rpm")" \
    --argjson larm "$(feed_manifest "$rollout_percent" "$date_str" "$lin_arm64_app" "$lin_arm64_deb" "$lin_arm64_rpm")" \
    '{"desktop.yml": $win, "desktop-mac.yml": $mac, "desktop-linux.yml": $lin, "desktop-linux-arm64.yml": $larm}' > "$work/manifests.json"

  printf '[]\n' > "$work/highlights.json"
  local raw_highlights="$in_dir/release-notes/highlights.json"
  if [ "$OPENCODE_CHANNEL" != latest ] && [ -s "$raw_highlights" ]; then
    jq -ce "$valid_hl select(valid_highlights)" "$raw_highlights" > "$work/highlights.json" 2>/dev/null || {
      echo "::warning::Ignoring malformed release-notes/highlights.json; falling back to []" >&2
      printf '[]\n' > "$work/highlights.json"
    }
  fi

  notes_url="https://github.com/anomalyco/opencode"
  [ "$OPENCODE_CHANNEL" != latest ] || notes_url="https://github.com/anomalyco/opencode/releases/tag/v$OPENCODE_VERSION"
  jq -n --arg notes_url "$notes_url" --arg ch "$OPENCODE_CHANNEL" --argjson rollout_percent "$rollout_percent" \
    --slurpfile revoked "$work/revoked.json" --slurpfile targets "$work/targets.json" --slurpfile history "$work/history.json" \
    --slurpfile files "$work/files.json" --slurpfile manifests "$work/manifests.json" --slurpfile highlights "$work/highlights.json" \
    '({notes_url: $notes_url, rollout_percent: $rollout_percent, revoked_versions: $revoked[0], targets: $targets[0], history: $history[0], files: $files[0], manifests: $manifests[0]} + (if $ch != "latest" then {highlights: $highlights[0]} else {} end))' > "$work/metadata.json"
  publish_update desktop opencode "@$work/metadata.json"
}

case "${1:-}" in
  --publish) shift; cmd_publish "$@" ;;
  --set-staging) shift; cmd_set_staging "$@" ;;
  --revoke) shift; cmd_revoke "$@" ;;
  *) die "Usage: publish-desktop.sh --publish <in-dir> | --set-staging | --revoke <ver> [ver...]" ;;
esac
