#!/usr/bin/env bash
# Build the Linux sidecar (x64 or arm64) and an index the pane can install from file: or HTTP.
#
#   package-linux.sh [--arch x64|arm64] [--component combined|cef|wrapper] [<out-dir>]
#   package-linux.sh [--arch x64|arm64] --combine <cef.tar.zst> <wrapper.tar.zst> [<out-dir>]
#
# Components:
#   combined (default): OpenCode-Browser-Engine-<cef>.<rev>-linux-<arch>.tar.zst (target linux-<arch>)
#   cef:                OpenCode-Browser-CEF-<cef>-linux-<arch>.tar.zst (target linux-<arch>-cef; no Cargo build)
#   wrapper:            OpenCode-Browser-Engine-Wrapper-<cef>.<rev>-linux-<arch>.tar.zst (target linux-<arch>-wrapper)
#
# CEF is our own prebuilt minimal distribution (anomalyco/cef-builds) with the proprietary
# codecs (H.264, AAC, HEVC) the official builds leave out, fetched once and checked against the
# SHA-256 pinned below; cef-dll-sys in Cargo.lock must name the same CEF build. CEF_DIST_BASE_URL
# overrides the release. Bump the pin with apps/browser-engine/scripts/bump-cef.sh <release-tag>;
# it verifies every archive's SHA-256 and updates these pins.
set -euo pipefail

engine=$(cd "$(dirname "$0")/.." && pwd)
arch=""
component="combined"
combine_cef=""
combine_wrapper=""
out=""
while [ $# -gt 0 ]; do
  case "$1" in
    --combine)
      [ $# -ge 3 ] || { echo "--combine requires <cef.tar.zst> <wrapper.tar.zst>" >&2; exit 1; }
      combine_cef="$2"
      combine_wrapper="$3"
      component="combined"
      shift 3
      ;;
    --arch)
      [ $# -ge 2 ] || { echo "--arch requires a value (x64 or arm64)" >&2; exit 1; }
      arch="$2"
      shift 2
      ;;
    --arch=*)
      arch="${1#--arch=}"
      shift
      ;;
    --component)
      [ $# -ge 2 ] || { echo "--component requires a value (combined, cef, or wrapper)" >&2; exit 1; }
      component="$2"
      shift 2
      ;;
    --component=*)
      component="${1#--component=}"
      shift
      ;;
    --)
      shift
      if [ $# -gt 0 ]; then
        [ -z "$out" ] || { echo "Unexpected extra argument: $1" >&2; exit 1; }
        out="$1"
        shift
      fi
      ;;
    -*)
      echo "Unknown option: $1" >&2
      exit 1
      ;;
    *)
      [ -z "$out" ] || { echo "Unexpected extra argument: $1" >&2; exit 1; }
      out="$1"
      shift
      ;;
  esac
done

case "$component" in
  combined | cef | wrapper) ;;
  *) echo "Unsupported component '$component' (expected combined, cef, or wrapper)" >&2; exit 1 ;;
esac

out=${out:-"$engine/dist"}
mkdir -p "$out"
out=$(cd "$out" && pwd)
[ -z "$combine_cef" ] || [[ "$combine_cef" = /* ]] || combine_cef="$PWD/$combine_cef"
[ -z "$combine_wrapper" ] || [[ "$combine_wrapper" = /* ]] || combine_wrapper="$PWD/$combine_wrapper"
cd "$engine"

[[ $(uname -s) == 'Linux' ]] || { echo "package-linux.sh must run on Linux (got $(uname -s))" >&2; exit 1; }
host_machine=$(uname -m)
if [ -z "$arch" ]; then
  case "$host_machine" in
    x86_64) arch=x64 ;;
    aarch64) arch=arm64 ;;
    *) echo "Unsupported Linux machine '$host_machine' (expected x86_64 or aarch64)" >&2; exit 1 ;;
  esac
fi

case "$arch" in
  x64 | x86_64)
    arch=x64
    expected_machine=x86_64
    cef_platform=linux64
    cef_dir_name=cef_linux_x86_64
    cef_sha256=660cb52d5e8436c417173f503ef0ad0ebbb68bac2bd95da28665da672d2d6ff8
    target_key=linux-x64
    ;;
  arm64 | aarch64)
    arch=arm64
    expected_machine=aarch64
    cef_platform=linuxarm64
    cef_dir_name=cef_linux_aarch64
    cef_sha256=becf50f97fd538018ef78ff1e33b6dd9e722b2fcb2f36456a065bed683e1b5e1
    target_key=linux-arm64
    ;;
  *)
    echo "Unsupported Linux architecture '$arch' (expected x64 or arm64)" >&2
    exit 1
    ;;
esac

[[ "$host_machine" == "$expected_machine" ]] || {
  echo "package-linux.sh --arch $arch must run on Linux $expected_machine (got $host_machine)" >&2
  exit 1
}

cef_full_version='158.0.7+g8900448+chromium-158.0.8127.108'
cef_dist_base_url="${CEF_DIST_BASE_URL:-https://github.com/anomalyco/cef-builds/releases/download/158.0.7+g8900448+chromium-158.0.8127.108}"
cef_build=$(grep -A1 '^name = "cef-dll-sys"$' "$engine/Cargo.lock" | sed -n 's/^version = ".*+\(.*\)"$/\1/p')
if [ "$cef_build" != "${cef_full_version%%+*}" ]; then
  echo "Cargo.lock's cef-dll-sys is CEF $cef_build, not ${cef_full_version%%+*}: update cef_full_version and the pinned SHA-256s in package-linux.sh." >&2
  exit 1
fi

check_elf_glibc() {
  local elf=$1
  local max_glibc=$2
  local forbid_libstdcxx=${3:-1}
  command -v readelf >/dev/null 2>&1 || {
    echo "package-linux: readelf not found (install binutils) while OPENCODE_RUNE_MAX_GLIBC=$max_glibc is set" >&2
    return 1
  }
  local elf_info
  elf_info=$(readelf -dV "$elf")
  if [ "$forbid_libstdcxx" = "1" ] && grep -E '\(NEEDED\).*\[libstdc\+\+\.so\.6\]' <<< "$elf_info" >/dev/null; then
    echo "package-linux: $elf dynamically links libstdc++.so.6 (DT_NEEDED):" >&2
    grep -E '\(NEEDED\)' <<< "$elf_info" >&2 || true
    return 1
  fi
  local versions ver highest max_found=""
  local -a bad=()
  versions=$(grep -Eo 'GLIBC_[0-9]+(\.[0-9]+)+' <<< "$elf_info" | sed 's/^GLIBC_//' | sort -uV || true)
  while IFS= read -r ver; do
    [ -n "$ver" ] || continue
    max_found="$ver"
    highest=$(printf '%s\n%s\n' "$max_glibc" "$ver" | sort -V | tail -n1)
    if [ "$highest" != "$max_glibc" ]; then
      bad+=("GLIBC_$ver")
    fi
  done <<< "$versions"
  if [ "${#bad[@]}" -gt 0 ]; then
    echo "package-linux: $elf requires glibc above $max_glibc: ${bad[*]}" >&2
    grep -E 'Name: GLIBC_|File: libc\.so' <<< "$elf_info" >&2 || true
    return 1
  fi
  if [ "$forbid_libstdcxx" = "1" ]; then
    echo "package-linux: $elf glibc ok (max GLIBC_${max_found:-none} <= GLIBC_$max_glibc, no libstdc++.so.6)" >&2
  else
    echo "package-linux: $elf glibc ok (max GLIBC_${max_found:-none} <= GLIBC_$max_glibc)" >&2
  fi
}

if [ -n "$combine_cef" ]; then
  revision=$(sed -n 's/^pub const ENGINE_REVISION: u32 = \([0-9]*\);/\1/p' ../../crates/browser-pane/src/installer.rs)
  [[ $cef_build =~ ^[0-9]+\.[0-9]+\.[0-9]+$ && $revision =~ ^[0-9]+$ ]]
  work=$(mktemp -d "$out/.linux.XXXXXXXX")
  trap 'rm -rf "$work"' EXIT
  bundle='OpenCode Browser Engine'
  app="$work/$bundle"
  tar --zstd -xf "$combine_cef" -C "$work"
  tar --zstd -xf "$combine_wrapper" -C "$work"
  [ -f "$app/libcef.so" ] && [ -x "$app/opencode-browser-engine" ] && [ -x "$app/opencode-browser-engine-helper" ] || {
    echo "package-linux: combined archive missing required binaries under $app" >&2
    exit 1
  }
  if [ -n "${OPENCODE_RUNE_MAX_GLIBC:-}" ]; then
    check_elf_glibc "$app/libcef.so" "$OPENCODE_RUNE_MAX_GLIBC" 0
    check_elf_glibc "$app/opencode-browser-engine" "$OPENCODE_RUNE_MAX_GLIBC"
    check_elf_glibc "$app/opencode-browser-engine-helper" "$OPENCODE_RUNE_MAX_GLIBC"
  fi
  name="OpenCode-Browser-Engine-$cef_build.$revision-$target_key.tar.zst"
  tar --format=ustar --sort=name --mtime=@0 --owner=0 --group=0 -C "$work" -cf - "$bundle" | zstd -T2 -10 -o "$work/$name"
  mv "$work/$name" "$out/"
  printf '%s (%s bytes)\nsha256 %s\n' "$out/$name" "$(stat -c %s "$out/$name")" "$(sha256sum "$out/$name" | cut -d' ' -f1)"
  exit 0
fi

export CEF_PATH="${CEF_PATH:-$HOME/.local/share/cef}"
mkdir -p "$CEF_PATH"
archive_name="cef_binary_${cef_full_version}_${cef_platform}_minimal.tar.bz2"
versioned_dir="$CEF_PATH/$cef_build"
cef_dir="$versioned_dir/$cef_dir_name"
# cef-dll-sys downloads Spotify's stock build of this CEF version into the same folder when a build
# runs without this script first. Its archive can carry the same filename as ours, so the SHA-256
# recorded in archive.json is what tells them apart; anything else has no codecs and must not be
# packaged in place of the pin.
pinned_sha256() { # <cef dir>
  [ -f "$1/archive.json" ] &&
    [ "$(jq -r '.sha256 // empty' "$1/archive.json" 2>/dev/null || true)" = "$cef_sha256" ]
}
if [ -f "$cef_dir/archive.json" ] && ! pinned_sha256 "$cef_dir"; then
  echo "Replacing $cef_dir: not the pinned codec build" >&2
  rm -rf "$cef_dir"
fi
if [ ! -d "$versioned_dir" ] && [ -f "$CEF_PATH/archive.json" ] && [ -f "$CEF_PATH/libcef.so" ] &&
   pinned_sha256 "$CEF_PATH"; then
  cef_dir="$CEF_PATH"
elif [ ! -f "$cef_dir/archive.json" ] || [ ! -f "$cef_dir/libcef.so" ]; then
  download="$CEF_PATH/$archive_name"
  if [ ! -f "$download" ]; then
    url_name="${archive_name//+/%2B}"
    echo "Downloading $archive_name" >&2
    curl -fsSL --retry 3 -o "$download.part" "${cef_dist_base_url%/}/$url_name"
    mv -f "$download.part" "$download"
  fi
  actual_sha256=$(sha256sum "$download" | cut -d' ' -f1)
  if [ "$actual_sha256" != "$cef_sha256" ]; then
    rm -f "$download"
    echo "$archive_name has SHA-256 $actual_sha256, not the pinned $cef_sha256" >&2
    exit 1
  fi
  sha1=$(sha1sum "$download" | cut -d' ' -f1)
  unpack=$(mktemp -d "$CEF_PATH/.unpack.XXXXXXXX")
  tar -xjf "$download" -C "$unpack"
  root="$unpack/${archive_name%.tar.bz2}"
  stage="$unpack/stage"
  mv "$root/Release" "$stage"
  mv "$root/Resources"/* "$stage/"
  for item in CMakeLists.txt cmake include libcef_dll CREDITS.html LICENSE.txt; do
    if [ -e "$root/$item" ]; then
      mv "$root/$item" "$stage/"
    fi
  done
  jq -n --arg name "$archive_name" --arg sha1 "$sha1" --arg sha256 "$cef_sha256" \
    '{type:"minimal",name:$name,sha1:$sha1,sha256:$sha256}' > "$stage/archive.json"
  mkdir -p "$versioned_dir"
  rm -rf "$cef_dir"
  mv "$stage" "$cef_dir"
  rm -rf "$unpack" "$download"
fi

bin=""
cef="$cef_dir"
if [ "$component" != "cef" ]; then
  cargo build --locked --release --bins
  bin=$(cargo metadata --no-deps --format-version 1 | jq -r .target_directory)/release
  cef=$("$bin/opencode-browser-engine" --print-cef-dir)
fi

version=$(sed -n 's/^#define CEF_VERSION "\([0-9.]*\)+.*"/\1/p' "$cef/include/cef_version.h")
revision=$(sed -n 's/^pub const ENGINE_REVISION: u32 = \([0-9]*\);/\1/p' ../../crates/browser-pane/src/installer.rs)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ && $revision =~ ^[0-9]+$ ]]

work=$(mktemp -d "$out/.linux.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
bundle='OpenCode Browser Engine'
app="$work/$bundle"
mkdir -p "$app"

if [ "$component" != "cef" ]; then
  install -m755 "$bin/opencode-browser-engine" "$bin/opencode-browser-engine-helper" "$app/"
  if [ -n "${OPENCODE_RUNE_MAX_GLIBC:-}" ]; then
    check_elf_glibc "$app/opencode-browser-engine" "$OPENCODE_RUNE_MAX_GLIBC"
    check_elf_glibc "$app/opencode-browser-engine-helper" "$OPENCODE_RUNE_MAX_GLIBC"
  fi
fi

if [ "$component" != "wrapper" ]; then
  mkdir -p "$app/locales"
  # The distribution carries debug symbols in libcef.so. Only its dynamic symbols ship.
  strip --strip-unneeded -o "$app/libcef.so" "$cef/libcef.so"
  if [ -n "${OPENCODE_RUNE_MAX_GLIBC:-}" ]; then
    check_elf_glibc "$app/libcef.so" "$OPENCODE_RUNE_MAX_GLIBC" 0
  fi
  install -m644 "$cef"/{chrome_100_percent.pak,chrome_200_percent.pak,icudtl.dat,resources.pak,v8_context_snapshot.bin,CREDITS.html} "$app/"
  install -m644 "$cef/libvulkan.so.1" "$app/"
  if [[ -f "$cef/LICENSE.txt" ]]; then
    install -m644 "$cef/LICENSE.txt" "$app/"
  else
    archive=$(jq -er .name "$cef/archive.json")
    tar -xOjf "$(dirname "$cef")/$archive" "${archive%.tar.bz2}/LICENSE.txt" > "$app/LICENSE.txt"
  fi
  for locale in $(jq -r '.locales[].id' ../../crates/opencode-i18n/locales/locales.json); do
    case $locale in en) locale=en-US;; zh) locale=zh-CN;; zht) locale=zh-TW;; no) locale=nb;; esac
    if [[ -f "$cef/locales/$locale.pak" ]]; then install -m644 "$cef/locales/$locale.pak" "$app/locales/"; fi
  done
fi

case "$component" in
  combined)
    name="OpenCode-Browser-Engine-$version.$revision-$target_key.tar.zst"
    index_name="index.json"
    artifact="browser-engine"
    index_version="$version-$revision"
    index_target="$target_key"
    ;;
  cef)
    name="OpenCode-Browser-CEF-$version-$target_key.tar.zst"
    index_name="index.json"
    artifact="browser-engine"
    index_version="$version-$revision"
    index_target="$target_key-cef"
    ;;
  wrapper)
    name="OpenCode-Browser-Engine-Wrapper-$version.$revision-$target_key.tar.zst"
    index_name="index.json"
    artifact="browser-engine"
    index_version="$version-$revision"
    index_target="$target_key-wrapper"
    ;;
esac

tar --format=ustar --sort=name --mtime=@0 --owner=0 --group=0 -C "$work" -cf - "$bundle" | zstd -T2 -10 -o "$work/$name"
size=$(stat -c %s "$work/$name")
sha=$(sha256sum "$work/$name" | cut -d' ' -f1)
jq -n --arg artifact "$artifact" --arg version "$index_version" --arg target "$index_target" --arg name "$name" --arg sha "$sha" --argjson size "$size" \
  '{schema:1,artifact:$artifact,release:{version:$version,targets:{($target):{url:$name,size:$size,sha256:$sha}}}}' > "$work/$index_name"
mv "$work/$name" "$work/$index_name" "$out/"
printf '%s (%s bytes)\nsha256 %s\n' "$out/$name" "$size" "$sha"
