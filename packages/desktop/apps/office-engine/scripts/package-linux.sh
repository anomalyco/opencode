#!/usr/bin/env bash
# Builds the Linux office engine (x64 or arm64) and packages it as a deterministic .tar.zst + index.json.
#
#   package-linux.sh [--arch x64|arm64] [<out-dir>]
set -euo pipefail

engine=$(cd "$(dirname "$0")/.." && pwd)
repo=$(cd "$engine/../.." && pwd)
arch=""
out=""

while [ $# -gt 0 ]; do
  case "$1" in
    --arch) arch=$2; shift 2 ;;
    --arch=*) arch=${1#--arch=}; shift ;;
    *) out=$1; shift ;;
  esac
done

out=${out:-"$engine/dist"}
mkdir -p "$out"
out=$(cd "$out" && pwd)

[[ $(uname -s) == 'Linux' ]] || { echo "package-linux.sh must run on Linux" >&2; exit 1; }
host_machine=$(uname -m)
if [ -z "$arch" ]; then
  case "$host_machine" in
    x86_64) arch=x64 ;;
    aarch64) arch=arm64 ;;
    *) echo "Unsupported Linux machine '$host_machine'" >&2; exit 1 ;;
  esac
fi

case "$arch" in
  x64 | x86_64) arch=x64; expected_machine=x86_64 ;;
  arm64 | aarch64) arch=arm64; expected_machine=aarch64 ;;
  *) echo "Unsupported Linux architecture '$arch' (expected x64 or arm64)" >&2; exit 1 ;;
esac
[[ "$host_machine" == "$expected_machine" ]] || {
  echo "package-linux.sh --arch $arch must run on Linux $expected_machine (got $host_machine)" >&2
  exit 1
}

bo_ver=$(grep -A1 '^name = "betteroffice-opc"$' "$engine/Cargo.lock" | sed -n 's/^version = "\(.*\)"$/\1/p')
revision=$(sed -n 's/^pub const OFFICE_ENGINE_REVISION: u32 = \([0-9][0-9]*\);$/\1/p' "$repo/features/office/src/engine/installer.rs")
[[ "$bo_ver" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "Could not parse betteroffice-opc version" >&2; exit 1; }
[[ "$revision" =~ ^[0-9]+$ ]] || { echo "Could not parse OFFICE_ENGINE_REVISION" >&2; exit 1; }
version="$bo_ver.$revision"
release_version="$bo_ver-$revision"

OPENCODE_OFFICE_ENGINE_VERSION="$version" cargo build --release --locked --manifest-path "$engine/Cargo.toml"
bin="$engine/target/release/opencode-office-engine"
[ -x "$bin" ] || { echo "Missing built binary $bin" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
bundle="$work/OpenCode Office Engine"
mkdir -p "$bundle"
check_elf_glibc() {
  local elf=$1
  local max_glibc=$2
  command -v readelf >/dev/null 2>&1 || {
    echo "package-linux: readelf not found (install binutils) while OPENCODE_RUNE_MAX_GLIBC=$max_glibc is set" >&2
    return 1
  }
  local elf_info
  elf_info=$(readelf -dV "$elf")
  if grep -E '\(NEEDED\).*\[libstdc\+\+\.so\.6\]' <<< "$elf_info" >/dev/null; then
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
  echo "package-linux: $elf glibc ok (max GLIBC_${max_found:-none} <= GLIBC_$max_glibc, no libstdc++.so.6)" >&2
}

install -Dm755 "$bin" "$bundle/opencode-office-engine"
if command -v strip >/dev/null 2>&1; then
  strip --strip-unneeded "$bundle/opencode-office-engine"
fi
if [ -n "${OPENCODE_RUNE_MAX_GLIBC:-}" ]; then
  check_elf_glibc "$bundle/opencode-office-engine" "$OPENCODE_RUNE_MAX_GLIBC"
fi
"$bundle/opencode-office-engine" --self-check

name="OpenCode-Office-Engine-$version-linux-$arch.tar.zst"
archive="$out/$name"
rm -f "$archive"
tar --format=ustar --numeric-owner --owner=0 --group=0 --mtime='UTC 2020-01-01' \
  -C "$work" -cf - "OpenCode Office Engine/opencode-office-engine" | zstd -19 -T2 -o "$archive"

size=$(stat -c %s "$archive")
sha=$(sha256sum "$archive" | awk '{print $1}')
printf '{"release":{"version":"%s","targets":{"linux-%s":{"url":"%s","size":%s,"sha256":"%s"}}}}\n' \
  "$release_version" "$arch" "$name" "$size" "$sha" > "$out/index.json"
echo "Packaged $archive ($size bytes, sha256 $sha)"
