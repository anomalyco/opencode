#!/usr/bin/env bash
# Verify and bump the pinned CEF build (our own proprietary-codec releases, anomalyco/cef-builds).
#
#   bump-cef.sh <release-tag>          Verify the release, then update every pin. The tag is the
#                                      release's CEF full version, e.g.
#                                      158.0.7+g8900448+chromium-158.0.8127.108.
#   bump-cef.sh --check                Verify the currently pinned release; edits nothing.
#
# The release must carry all six minimal archives (macosarm64, macosx64, linux64, linuxarm64,
# windows64, windowsarm64). Every archive is checked against its sibling .sha256 and the GitHub
# asset digest. GitHub build-provenance attestations are verified as well when the release has
# them (anomalyco/cef-builds does not attest yet; it is our own repo and workflow).
#
# CEF_PATH/CEF_CACHE_DIR choose where archives are cached (default: $CEF_PATH, else
# ~/.local/share/cef). Existing files are reused when their SHA-256 matches; partial downloads
# are removed on exit.
#
# Set CEF_SOURCE_REF (e.g. refs/heads/main) to additionally require the attested source ref.
# Without it the script still prints the ref and requires the same ref, commit and workflow run
# across every archive.
set -euo pipefail

REPO="anomalyco/cef-builds"
WORKFLOW="$REPO/.github/workflows/build.yml"
PLATFORMS=(macosarm64 macosx64 linux64 linuxarm64 windows64 windowsarm64)

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ENGINE_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
ROOT="$(cd "$ENGINE_DIR/../.." && pwd)"
PKG_RELEASE="$SCRIPT_DIR/package-release.sh"
PKG_LINUX="$SCRIPT_DIR/package-linux.sh"
PKG_WINDOWS="$SCRIPT_DIR/package-windows.ps1"
CARGO_TOML="$ENGINE_DIR/Cargo.toml"
CARGO_LOCK="$ENGINE_DIR/Cargo.lock"
INSTALLER="$ROOT/crates/browser-pane/src/installer.rs"

CACHE_DIR="${CEF_CACHE_DIR:-${CEF_PATH:-$HOME/.local/share/cef}}"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/bump-cef.XXXXXX")"
ASSETS="$TMP/assets.tsv"
changed=0
failures=0
attested_ref=""
attested_sha=""
attested_run=""

cleanup() {
  rm -rf "$TMP"
  rm -f "$CACHE_DIR"/*.part.$$ 2>/dev/null || true
}
trap cleanup EXIT

info() { printf '%s\n' "$*"; }
step() { printf '\n==> %s\n' "$*"; }
warn() { printf 'bump-cef: %s\n' "$*" >&2; }
die() { warn "$*"; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || die "needs $1"; }

usage() {
  cat >&2 <<'USAGE'
usage: bump-cef.sh <release-tag>
       bump-cef.sh --check

  <release-tag>  the release's CEF full version, e.g. 158.0.7+g8900448+chromium-158.0.8127.108.
                 Verify it, update the pins, and re-record scripts/guardrails/engine-inputs.txt.
  --check        Verify the currently pinned release and every pin; edit nothing.
USAGE
  exit 2
}

sha256_file() {
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    sha256sum "$1" | awk '{print $1}'
  fi
}

# replace_pin <file> <old> <new> <label>
# Literal replacement; fails when the old pin is missing. Python is used because the values
# contain sed metacharacters (`+`, `.`, `$`, `{}`) and this runs on both BSD and GNU userlands.
replace_pin() {
  local file=$1 old=$2 new=$3 label=$4
  [ "$old" = "$new" ] && return 0
  OLD="$old" NEW="$new" python3 - "$file" <<'PY' || die "could not update $label in $file"
import os, sys
path = sys.argv[1]
old = os.environ["OLD"]
new = os.environ["NEW"]
with open(path, encoding="utf-8") as f:
    text = f.read()
if old not in text:
    sys.exit(1)
with open(path, "w", encoding="utf-8") as f:
    f.write(text.replace(old, new))
PY
  info "  $label: $old -> $new"
  changed=1
}

# replace_arch_pin <file> <x64|arm64> <old> <new> <label>
# Only the named architecture's line in package-windows.ps1, so equal x64/arm64 values (a future
# Magnetite windows-arm64 build) cannot replace each other twice.
replace_arch_pin() {
  local file=$1 arch=$2 old=$3 new=$4 label=$5
  [ "$old" = "$new" ] && return 0
  ARCH="$arch" OLD="$old" NEW="$new" python3 - "$file" <<'PY' || die "could not update $label in $file"
import os, sys
path = sys.argv[1]
prefix = "  x64   = " if os.environ["ARCH"] == "x64" else "  arm64 = "
old = os.environ["OLD"]
new = os.environ["NEW"]
lines = open(path, encoding="utf-8").read().splitlines(keepends=True)
hits = 0
for i, line in enumerate(lines):
    if line.startswith(prefix):
        hits += 1
        if old not in line:
            sys.exit(1)
        lines[i] = line.replace(old, new)
if hits != 1:
    sys.exit(1)
with open(path, "w", encoding="utf-8") as f:
    f.writelines(lines)
PY
  info "  $label: $old -> $new"
  changed=1
}

fetch_url() { # <url> <out> [expected sha256]
  local url=$1 out=$2 expected=${3:-}
  if [ -f "$out" ]; then
    if [ -z "$expected" ] || [ "$(sha256_file "$out")" = "$expected" ]; then
      return 0
    fi
    rm -f "$out"
  fi
  local part="$out.part.$$"
  info "  download $(basename "$out")"
  if ! curl -fsSL --retry 3 --connect-timeout 20 -o "$part" "$url"; then
    rm -f "$part"
    die "could not download $url"
  fi
  local actual
  actual="$(sha256_file "$part")"
  if [ -n "$expected" ] && [ "$actual" != "$expected" ]; then
    rm -f "$part"
    die "$(basename "$out") has SHA-256 $actual, expected $expected"
  fi
  mv -f "$part" "$out"
}

asset_field() { awk -F '\t' -v n="$1" -v f="$2" '$1 == n { print $f; exit }' "$ASSETS"; }

# verify_attestation <archive> — fail unless GitHub attests it was built by the workflow, and
# require one source ref, commit and workflow run for every archive in the release.
verify_attestation() {
  local archive=$1 out ref sha run repo
  if [ -n "${CEF_SOURCE_REF:-}" ]; then
    out="$(gh attestation verify "$archive" --repo "$REPO" --signer-workflow "$WORKFLOW" --source-ref "$CEF_SOURCE_REF" --format json --jq '.[0].verificationResult.signature.certificate | [.githubWorkflowRef, .githubWorkflowSHA, .runInvocationURI, .githubWorkflowRepository] | @tsv')" \
      || die "attestation verification failed for $(basename "$archive")"
  else
    out="$(gh attestation verify "$archive" --repo "$REPO" --signer-workflow "$WORKFLOW" --format json --jq '.[0].verificationResult.signature.certificate | [.githubWorkflowRef, .githubWorkflowSHA, .runInvocationURI, .githubWorkflowRepository] | @tsv')" \
      || die "attestation verification failed for $(basename "$archive")"
  fi
  IFS=$'\t' read -r ref sha run repo <<< "$out"
  [ -n "$ref" ] && [ -n "$sha" ] && [ -n "$run" ] || die "attestation for $(basename "$archive") has no source ref/commit/run"
  [ "$repo" = "$REPO" ] || die "attestation for $(basename "$archive") is from $repo, not $REPO"
  if [ -n "${CEF_SOURCE_REF:-}" ] && [ "$ref" != "$CEF_SOURCE_REF" ]; then
    die "attestation source ref $ref does not match CEF_SOURCE_REF=$CEF_SOURCE_REF"
  fi
  if [ -z "$attested_sha" ]; then
    attested_ref=$ref; attested_sha=$sha; attested_run=$run
  else
    [ "$ref" = "$attested_ref" ] || die "source ref differs across archives: $ref vs $attested_ref"
    [ "$sha" = "$attested_sha" ] || die "source commit differs across archives: $sha vs $attested_sha"
    [ "$run" = "$attested_run" ] || die "workflow run differs across archives: $run vs $attested_run"
  fi
}

# Pin readers. Each script keeps its own spelling and quoting, so read each file's own values.
pin_release_full="$(sed -n 's/^CEF_FULL_VERSION="\(.*\)"$/\1/p' "$PKG_RELEASE")"
pin_release_tag="$(sed -n 's|.*/releases/download/\([^"}]*\).*|\1|p' "$PKG_RELEASE" | head -1)"
pin_release_mac_arm="$(awk '/CEF_PLATFORM="macosarm64"/ { seen=1; next } seen && /CEF_SHA256=/ { gsub(/.*CEF_SHA256="|".*/, ""); print; exit }' "$PKG_RELEASE")"
pin_release_mac_x64="$(awk '/CEF_PLATFORM="macosx64"/ { seen=1; next } seen && /CEF_SHA256=/ { gsub(/.*CEF_SHA256="|".*/, ""); print; exit }' "$PKG_RELEASE")"

pin_linux_full="$(sed -n "s/^cef_full_version='\(.*\)'$/\1/p" "$PKG_LINUX")"
pin_linux_tag="$(sed -n 's|.*/releases/download/\([^"}]*\).*|\1|p' "$PKG_LINUX" | head -1)"
pin_linux_x64="$(awk '/cef_platform=linux64/ { seen=1; next } seen && /cef_sha256=/ { sub(/^[[:space:]]*cef_sha256=/, ""); print; exit }' "$PKG_LINUX")"
pin_linux_arm64="$(awk '/cef_platform=linuxarm64/ { seen=1; next } seen && /cef_sha256=/ { sub(/^[[:space:]]*cef_sha256=/, ""); print; exit }' "$PKG_LINUX")"

pin_windows_tag="$(sed -n "s/.*else { 'https:\/\/github.com\/[^\/]*\/[^\/]*\/releases\/download\/\([^']*\)' }.*/\1/p" "$PKG_WINDOWS" | head -1)"
pin_windows_x64_line="$(grep -E '^  x64   = ' "$PKG_WINDOWS")"
pin_windows_arm_line="$(grep -E '^  arm64 = ' "$PKG_WINDOWS")"
win_field() { sed -n "s/.*$1 = '\([^']*\)'.*/\1/p" <<< "$2"; }
pin_windows_x64_full="$(win_field CefVersion "$pin_windows_x64_line")"
pin_windows_x64_sha="$(win_field Sha256 "$pin_windows_x64_line")"
pin_windows_arm_full="$(win_field CefVersion "$pin_windows_arm_line")"
pin_windows_arm_sha="$(win_field Sha256 "$pin_windows_arm_line")"
pin_windows_arm_base="$(sed -n 's/.*BaseUrl = \(.*\) }$/\1/p' <<< "$pin_windows_arm_line")"

[ -n "$pin_release_full" ] && [ -n "$pin_release_tag" ] && [ -n "$pin_release_mac_arm" ] && [ -n "$pin_release_mac_x64" ] \
  || die "could not read the current package-release.sh pin"
[ -n "$pin_linux_full" ] && [ -n "$pin_linux_tag" ] && [ -n "$pin_linux_x64" ] && [ -n "$pin_linux_arm64" ] \
  || die "could not read the current package-linux.sh pin"
[ -n "$pin_windows_tag" ] && [ -n "$pin_windows_x64_full" ] && [ -n "$pin_windows_x64_sha" ] \
  && [ -n "$pin_windows_arm_full" ] && [ -n "$pin_windows_arm_sha" ] && [ -n "$pin_windows_arm_base" ] \
  || die "could not read the current package-windows.ps1 pin"

MODE=bump
if [ "${1:-}" = "--check" ]; then
  MODE=check
  shift
fi
if [ "$MODE" = check ]; then
  [ $# -eq 0 ] || usage
  TAG="$pin_release_tag"
else
  [ $# -eq 1 ] || usage
  TAG="$1"
fi
[[ "$TAG" =~ ^[0-9]+\.[0-9]+\.[0-9]+(\+[^[:space:]]+)?(-[0-9]+)?$ ]] || die "invalid CEF release tag '$TAG'"

need gh
need curl
need tar
need python3
[ "$MODE" = bump ] && need node
mkdir -p "$CACHE_DIR"
info "bump-cef: $([ "$MODE" = check ] && echo 'checking' || echo 'bumping') CEF pin via $REPO tag $TAG"
info "cache: $CACHE_DIR"

# 1. The release, its five minimal archives, and one full CEF version.
step "Release $TAG"
if ! gh api "repos/$REPO/releases/tags/$TAG" --jq '.assets[] | [.name, (.digest // ""), .browser_download_url] | @tsv' > "$ASSETS"; then
  die "could not read release $TAG from $REPO"
fi
new_full=""
for platform in "${PLATFORMS[@]}"; do
  matches="$(cut -f1 "$ASSETS" | grep -E "_${platform}_minimal\\.tar\\.bz2$" || true)"
  count="$(printf '%s\n' "$matches" | grep -c . || true)"
  [ "$count" -eq 1 ] || die "release $TAG has $count ${platform} minimal archives, expected exactly 1"
  name="$(printf '%s\n' "$matches" | head -1)"
  full="${name#cef_binary_}"
  full="${full%_"${platform}"_minimal.tar.bz2}"
  [ -n "$full" ] && [[ "$full" == *+* ]] || die "cannot derive the CEF full version from $name"
  if [ -z "$new_full" ]; then
    new_full="$full"
  elif [ "$full" != "$new_full" ]; then
    die "release $TAG mixes CEF full versions: $new_full and $full"
  fi
done
new_build="${new_full%%+*}"
if [[ "$TAG" == *+* ]]; then tag_build="${TAG%%+*}"; else tag_build="${TAG%-*}"; fi
[ "$tag_build" = "$new_build" ] || die "tag $TAG names CEF $tag_build, but the archives are $new_build"
info "  CEF $new_full"
info "  Chromium $(printf '%s' "$new_full" | sed 's/.*chromium-//')"

# 2-3. Every archive: SHA-256 against the sibling .sha256, the GitHub digest, and attestation.
step "Verify archives"
# Attestation is optional until anomalyco/cef-builds publishes build provenance; release
# digests and sibling .sha256 files are checked either way.
first_digest="$(asset_field "$(cut -f1 "$ASSETS" | grep -E '_macosarm64_minimal\.tar\.bz2$' | head -1)" 2)"
first_digest="${first_digest#sha256:}"
if gh api "repos/$REPO/attestations/sha256:$first_digest" >/dev/null 2>&1; then
  have_attestations=1
else
  have_attestations=0
fi
hash_macosarm64=""; hash_macosx64=""; hash_linux64=""; hash_linuxarm64=""; hash_windows64=""; hash_windowsarm64=""
for platform in "${PLATFORMS[@]}"; do
  name="$(cut -f1 "$ASSETS" | grep -E "_${platform}_minimal\\.tar\\.bz2$" | head -1)"
  digest="$(asset_field "$name" 2)"
  url="$(asset_field "$name" 3)"
  [ -n "$digest" ] || die "$name has no GitHub digest"
  [[ "$digest" == sha256:* ]] || die "$name has a non-SHA-256 GitHub digest: $digest"
  digest="${digest#sha256:}"
  [[ "$digest" =~ ^[0-9a-f]{64}$ ]] || die "$name has an invalid GitHub digest: $digest"
  archive="$CACHE_DIR/$name"
  fetch_url "$url" "$archive" "$digest"
  actual="$(sha256_file "$archive")"
  [ "$actual" = "$digest" ] || die "$name has SHA-256 $actual, GitHub says $digest"

  sha_url="$(asset_field "$name.sha256" 3)"
  [ -n "$sha_url" ] || die "$name has no sibling .sha256 asset"
  sha_file="$CACHE_DIR/$name.sha256"
  rm -f "$sha_file"
  fetch_url "$sha_url" "$sha_file"
  published="$(awk '{print $1; exit}' "$sha_file")"
  grep -Fq "$name" "$sha_file" || die "$name.sha256 does not name $name"
  [[ "$published" =~ ^[0-9a-f]{64}$ ]] || die "$name.sha256 has an invalid hash"
  [ "$actual" = "$published" ] || die "$name has SHA-256 $actual, its .sha256 says $published"
  if [ "$have_attestations" = 1 ]; then
    verify_attestation "$archive"
    info "  $platform  sha256 ok  attestation ok"
  else
    info "  $platform  sha256 ok"
  fi
  case "$platform" in
    macosarm64) hash_macosarm64=$actual ;;
    macosx64) hash_macosx64=$actual ;;
    linux64) hash_linux64=$actual ;;
    linuxarm64) hash_linuxarm64=$actual ;;
    windows64) hash_windows64=$actual ;;
    windowsarm64) hash_windowsarm64=$actual ;;
  esac
done
if [ "$have_attestations" = 1 ]; then
  info "  attested $attested_ref @ $attested_sha"
  info "  workflow run $attested_run"
else
  info "  no attestations in $REPO: our own build, pinned by GitHub digest and .sha256"
fi

# 4. Vendor delta: Chromium point release and the patch list, when the archives carry one.
step "Vendor delta"
new_patches="$TMP/patches-new"
extract_patches() { # <archive> <out>; false when the build carries no patch list
  local root
  root="$(basename "$1" .tar.bz2)"
  tar -xOjf "$1" "$root/Release/magnetite-patches.txt" > "$2" 2>/dev/null || return 1
  [ -s "$2" ] || return 1
}
if extract_patches "$CACHE_DIR/cef_binary_${new_full}_macosarm64_minimal.tar.bz2" "$new_patches"; then
  have_patches=1
  sort -u "$new_patches" -o "$new_patches"
else
  have_patches=0
fi
info "  CEF $(printf '%s' "$new_full" | sed 's/+.*//')"
if [ "$pin_release_full" = "$new_full" ]; then
  info "  Chromium $(printf '%s' "$new_full" | sed 's/.*chromium-//')"
else
  info "  Chromium $(printf '%s' "$pin_release_full" | sed 's/.*chromium-//') -> $(printf '%s' "$new_full" | sed 's/.*chromium-//')"
fi
old_build=$(printf '%s' "$pin_release_full" | cut -d+ -f1)
if [ "$old_build" = "$new_build" ] && [ "$pin_release_full" != "$new_full" ]; then
  info "  note: same CEF build ($new_build); split CEF runtime caching and release plans key on that build,"
  info "        so a new vendor framework at the same build needs an explicit cache/version decision."
fi
if [ "$have_patches" = 0 ]; then
  info "  the archives carry no patch list; nothing to diff"
elif [ "$MODE" = check ] || [ "$TAG" = "$pin_release_tag" ]; then
  info "  patches $(wc -l < "$new_patches" | tr -d ' ') (same release; no diff)"
else
  old_archive_name="cef_binary_${pin_release_full}_macosarm64_minimal.tar.bz2"
  old_archive="$CACHE_DIR/$old_archive_name"
  old_url="https://github.com/$REPO/releases/download/$pin_release_tag/${old_archive_name//+/%2B}"
  fetch_url "$old_url" "$old_archive" "$pin_release_mac_arm"
  old_patches="$TMP/patches-old"
  if ! extract_patches "$old_archive" "$old_patches"; then
    info "  the previously pinned archive carries no patch list; nothing to diff"
  else
    sort -u "$old_patches" -o "$old_patches"
    added="$(comm -13 "$old_patches" "$new_patches" || true)"
    removed="$(comm -23 "$old_patches" "$new_patches" || true)"
    old_count="$(wc -l < "$old_patches" | tr -d ' ')"
    new_count="$(wc -l < "$new_patches" | tr -d ' ')"
    info "  patches $old_count -> $new_count"
    if [ -n "$added" ]; then
      while IFS= read -r p; do info "  + $p"; done <<< "$added"
    fi
    if [ -n "$removed" ]; then
      while IFS= read -r p; do info "  - $p"; done <<< "$removed"
    fi
    [ -n "$added" ] || [ -n "$removed" ] || info "  (no patch changes)"
  fi
fi

# 5. windows-arm64 comes from the same release as the other platforms.
step "windows-arm64"
arm_full="$new_full"
arm_sha="$hash_windowsarm64"
arm_base='$CefDistBaseUrl'
info "  codec build $arm_full"
info "  sha256 $arm_sha"

# 6-8. Compare (--check) or write (bump) every pin.
step "Pins"
if [ "$MODE" = check ]; then
  check() { # <label> <pinned> <release>
    if [ "$2" = "$3" ]; then
      info "  ok $1"
    else
      warn "MISMATCH $1: pinned '$2', release '$3'"
      failures=$((failures + 1))
    fi
  }
  check "CEF_FULL_VERSION (package-release.sh)" "$pin_release_full" "$new_full"
  check "CEF_DIST_BASE_URL tag (package-release.sh)" "$pin_release_tag" "$TAG"
  check "macosarm64 SHA-256 (package-release.sh)" "$pin_release_mac_arm" "$hash_macosarm64"
  check "macosx64 SHA-256 (package-release.sh)" "$pin_release_mac_x64" "$hash_macosx64"
  check "cef_full_version (package-linux.sh)" "$pin_linux_full" "$new_full"
  check "CEF_DIST_BASE_URL tag (package-linux.sh)" "$pin_linux_tag" "$TAG"
  check "linux64 SHA-256 (package-linux.sh)" "$pin_linux_x64" "$hash_linux64"
  check "linuxarm64 SHA-256 (package-linux.sh)" "$pin_linux_arm64" "$hash_linuxarm64"
  check "CEF_DIST_BASE_URL tag (package-windows.ps1)" "$pin_windows_tag" "$TAG"
  check "windows64 CefVersion (package-windows.ps1)" "$pin_windows_x64_full" "$new_full"
  check "windows64 SHA-256 (package-windows.ps1)" "$pin_windows_x64_sha" "$hash_windows64"
  check "windows-arm64 CefVersion (package-windows.ps1)" "$pin_windows_arm_full" "$arm_full"
  check "windows-arm64 SHA-256 (package-windows.ps1)" "$pin_windows_arm_sha" "$arm_sha"
  check "windows-arm64 BaseUrl (package-windows.ps1)" "$pin_windows_arm_base" "$arm_base"

  lock_cef="$(awk '/^name = "cef"$/ { seen=1; next } seen && /^version = / { gsub(/^version = "|"$/, ""); print; exit }' "$CARGO_LOCK")"
  lock_sys="$(awk '/^name = "cef-dll-sys"$/ { seen=1; next } seen && /^version = / { gsub(/^version = "|"$/, ""); print; exit }' "$CARGO_LOCK")"
  check "cef crate metadata (Cargo.lock)" "${lock_cef##*+}" "$new_build"
  check "cef-dll-sys crate metadata (Cargo.lock)" "${lock_sys##*+}" "$new_build"
  check "cef dependency base (Cargo.toml)" "$(sed -n 's/^cef = { version = "=\([^"]*\)".*/\1/p' "$CARGO_TOML")" "${lock_cef%%+*}"
  check "cef-dll-sys dependency base (Cargo.toml)" "$(sed -n 's/^cef-dll-sys = "=\([^"]*\)"$/\1/p' "$CARGO_TOML")" "${lock_sys%%+*}"

  if [ "$failures" -ne 0 ]; then
    die "current pin does not match $TAG ($failures mismatch(es))"
  fi
  info "  patch list: $(wc -l < "$new_patches" | tr -d ' ') entries"
  info ""
  info "OK: $new_full ($REPO $TAG) and every pin verify."
  exit 0
fi

# Resolve the cef/cef-dll-sys crate before touching files when the CEF build changes.
new_crate_base=""
if [ "${pin_release_full%%+*}" != "$new_build" ]; then
  step "cef crate for CEF $new_build"
  crate_for() { # <crate name> -> full version on stdout
    local crate=$1 json="$TMP/crate-$1.json"
    curl -fsSL -H 'User-Agent: opencode-rune-bump-cef' "https://crates.io/api/v1/crates/$crate/versions" -o "$json" \
      || die "could not read crates.io versions for $crate"
    python3 - "$json" "$new_build" <<'PY'
import json, sys
data = json.load(open(sys.argv[1]))
want = sys.argv[2]
found = []
for v in data.get("versions", []):
    if v.get("yanked") or not v.get("num", "").endswith("+" + want):
        continue
    try:
        base = tuple(int(x) for x in v["num"].split("+")[0].split("."))
    except ValueError:
        continue
    found.append((base, v["num"]))
if not found:
    sys.exit(1)
print(max(found)[1])
PY
  }
  crate_cef="$(crate_for cef)" || die "no cef crate for CEF $new_build; publish one in tauri-apps/cef-rs first"
  crate_sys="$(crate_for cef-dll-sys)" || die "no cef-dll-sys crate for CEF $new_build; publish one in tauri-apps/cef-rs first"
  new_crate_base="${crate_cef%%+*}"
  [ "$new_crate_base" = "${crate_sys%%+*}" ] || die "cef ($crate_cef) and cef-dll-sys ($crate_sys) disagree on the crate version"
  info "  cef / cef-dll-sys $new_crate_base+$new_build"
fi

if [ "$MODE" = bump ]; then
  if [ "$pin_release_full" = "$new_full" ] && [ "$pin_release_tag" = "$TAG" ] \
     && [ "$pin_release_mac_arm" = "$hash_macosarm64" ] && [ "$pin_release_mac_x64" = "$hash_macosx64" ] \
     && [ "$pin_linux_full" = "$new_full" ] && [ "$pin_linux_x64" = "$hash_linux64" ] && [ "$pin_linux_arm64" = "$hash_linuxarm64" ] \
     && [ "$pin_windows_x64_full" = "$new_full" ] && [ "$pin_windows_x64_sha" = "$hash_windows64" ] \
     && [ "$pin_windows_arm_full" = "$arm_full" ] && [ "$pin_windows_arm_sha" = "$arm_sha" ] \
     && [ "$pin_windows_arm_base" = "$arm_base" ] && [ "${pin_release_tag}" = "$TAG" ] && [ "${pin_linux_tag}" = "$TAG" ] && [ "${pin_windows_tag}" = "$TAG" ]; then
    info "  already pinned; no files changed."
  else
    replace_pin "$PKG_RELEASE" "CEF_FULL_VERSION=\"$pin_release_full\"" "CEF_FULL_VERSION=\"$new_full\"" "package-release.sh CEF_FULL_VERSION"
    replace_pin "$PKG_RELEASE" "https://github.com/$REPO/releases/download/$pin_release_tag" "https://github.com/$REPO/releases/download/$TAG" "package-release.sh CEF_DIST_BASE_URL"
    replace_pin "$PKG_RELEASE" "CEF_SHA256=\"$pin_release_mac_arm\"" "CEF_SHA256=\"$hash_macosarm64\"" "package-release.sh macosarm64"
    replace_pin "$PKG_RELEASE" "CEF_SHA256=\"$pin_release_mac_x64\"" "CEF_SHA256=\"$hash_macosx64\"" "package-release.sh macosx64"

    replace_pin "$PKG_LINUX" "cef_full_version='$pin_linux_full'" "cef_full_version='$new_full'" "package-linux.sh cef_full_version"
    replace_pin "$PKG_LINUX" "https://github.com/$REPO/releases/download/$pin_linux_tag" "https://github.com/$REPO/releases/download/$TAG" "package-linux.sh CEF_DIST_BASE_URL"
    replace_pin "$PKG_LINUX" "cef_sha256=$pin_linux_x64" "cef_sha256=$hash_linux64" "package-linux.sh linux64"
    replace_pin "$PKG_LINUX" "cef_sha256=$pin_linux_arm64" "cef_sha256=$hash_linuxarm64" "package-linux.sh linuxarm64"

    replace_pin "$PKG_WINDOWS" "https://github.com/$REPO/releases/download/$pin_windows_tag" "https://github.com/$REPO/releases/download/$TAG" "package-windows.ps1 CEF_DIST_BASE_URL"
    replace_arch_pin "$PKG_WINDOWS" x64 "CefVersion = '$pin_windows_x64_full'" "CefVersion = '$new_full'" "package-windows.ps1 windows64 CefVersion"
    replace_arch_pin "$PKG_WINDOWS" x64 "Sha256 = '$pin_windows_x64_sha'" "Sha256 = '$hash_windows64'" "package-windows.ps1 windows64 Sha256"
    replace_arch_pin "$PKG_WINDOWS" arm64 "CefVersion = '$pin_windows_arm_full'" "CefVersion = '$arm_full'" "package-windows.ps1 windows-arm64 CefVersion"
    replace_arch_pin "$PKG_WINDOWS" arm64 "Sha256 = '$pin_windows_arm_sha'" "Sha256 = '$arm_sha'" "package-windows.ps1 windows-arm64 Sha256"
    replace_arch_pin "$PKG_WINDOWS" arm64 "BaseUrl = $pin_windows_arm_base" "BaseUrl = $arm_base" "package-windows.ps1 windows-arm64 BaseUrl"

    if [ -n "$new_crate_base" ]; then
      step "cef crates"
      old_crate_base="$(sed -n 's/^cef = { version = "=\([^"]*\)".*/\1/p' "$CARGO_TOML")"
      replace_pin "$CARGO_TOML" "version = \"=$old_crate_base\"" "version = \"=$new_crate_base\"" "Cargo.toml cef"
      replace_pin "$CARGO_TOML" "cef-dll-sys = \"=$old_crate_base\"" "cef-dll-sys = \"=$new_crate_base\"" "Cargo.toml cef-dll-sys"
      ( cd "$ENGINE_DIR" && cargo update -p cef --precise "$new_crate_base+$new_build" && cargo update -p cef-dll-sys --precise "$new_crate_base+$new_build" ) \
        || die "cargo update failed for $new_crate_base+$new_build"
    fi
  fi

  if [ "$changed" -eq 1 ]; then
    revision="$(sed -n 's/^pub const ENGINE_REVISION: u32 = \([0-9]*\);$/\1/p' "$INSTALLER")"
    [ -n "$revision" ] || die "could not read ENGINE_REVISION"
    step "guardrail record"
    ( cd "$ROOT" && node scripts/guardrails/engine-revision.mjs --write --same-revision \
      "CEF $new_build ($REPO $TAG) at the same engine protocol revision $revision; revision $revision is not published for $new_build and a newer CEF at the same revision is an update (installer.rs)" ) \
      || die "could not re-record scripts/guardrails/engine-inputs.txt"
  fi

  step "Next"
  info "  Review the patch/Chromium diff above; the archives are our own build, not Spotify's bytes."
  info "  Run ./scripts/guardrails.sh, then test H.264/AAC playback."
  info "  Commit the pin and the engine-input record together; do not bump ENGINE_REVISION for a CEF update."
  exit 0
fi