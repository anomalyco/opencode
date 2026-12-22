#!/usr/bin/env bash
# Configure Zig 0.17.0 as the Linux C/C++ compiler and linker targeting a pinned glibc ceiling.
#
#   setup-linux-zig-cc.sh [--glibc 2.31] [--mode desktop|standalone]
#
# Caches the pinned `zig-<arch>-linux-0.17.0.tar.xz` archive in `~/.cache/seer/ghostty-vt/`,
# always verifies it against the hardcoded SHA-256 via `sha256sum -c`, extracts freshly into
# `$RUNNER_TEMP/zig-toolchain/`, writes `zig-cc` and `zig-c++` wrappers into `$RUNNER_TEMP/zig-cc/`,
# smoke-checks the C wrapper, and exports `ZIG` plus Cargo/cc-rs/linker variables to `$GITHUB_ENV`.
# In `--mode desktop`, also exports `RUSTC_WRAPPER` pointing to
# `apps/desktop/scripts/rustc-compact-unwind.sh` for `-Zshare-generics=yes`, unless
# `RUSTC_WRAPPER`/`CARGO_BUILD_RUSTC_WRAPPER` is already set or `OPENCODE_RUNE_SHARE_GENERICS=0`.
set -euo pipefail

glibc="2.31"
mode="standalone"
while [ $# -gt 0 ]; do
  case "$1" in
    --glibc)
      [ $# -ge 2 ] || { echo "setup-linux-zig-cc: --glibc requires a value" >&2; exit 1; }
      glibc="$2"
      shift 2
      ;;
    --glibc=*)
      glibc="${1#--glibc=}"
      shift
      ;;
    --mode)
      [ $# -ge 2 ] || { echo "setup-linux-zig-cc: --mode requires a value (desktop or standalone)" >&2; exit 1; }
      mode="$2"
      shift 2
      ;;
    --mode=*)
      mode="${1#--mode=}"
      shift
      ;;
    *)
      echo "setup-linux-zig-cc: unknown argument '$1'" >&2
      exit 1
      ;;
  esac
done

[[ "$glibc" =~ ^[0-9]+\.[0-9]+(\.[0-9]+)?$ ]] || {
  echo "setup-linux-zig-cc: invalid --glibc '$glibc'" >&2
  exit 1
}
case "$mode" in
  desktop | standalone) ;;
  *) echo "setup-linux-zig-cc: unsupported --mode '$mode' (expected desktop or standalone)" >&2; exit 1 ;;
esac

[[ "$(uname -s)" == "Linux" ]] || {
  echo "setup-linux-zig-cc: must run on Linux (got $(uname -s))" >&2
  exit 1
}

# Pinned Zig 0.17.0 archives and SHA-256 checksums matching crates/terminal/build_support.rs.
zig_ver="0.17.0"
machine=$(uname -m)
case "$machine" in
  x86_64)
    zig_arch="x86_64"
    target_lower="x86_64_unknown_linux_gnu"
    target_upper="X86_64_UNKNOWN_LINUX_GNU"
    zig_sha256="1cbe9df9f27e6b78d14ccbca43b6703a404ef79ef1c463de901d7f088d4e2026"
    ;;
  aarch64)
    zig_arch="aarch64"
    target_lower="aarch64_unknown_linux_gnu"
    target_upper="AARCH64_UNKNOWN_LINUX_GNU"
    zig_sha256="9e8d11661d4ae3bd57702a3832781e23ad151dde5798e16a5ccd503f65234ff8"
    ;;
  *)
    echo "setup-linux-zig-cc: unsupported Linux architecture '$machine'" >&2
    exit 1
    ;;
esac

cache_root="${GHOSTTY_VT_CACHE_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/seer/ghostty-vt}"
zig_folder="zig-${zig_arch}-linux-${zig_ver}"
archive="${zig_folder}.tar.xz"
archive_cache="$cache_root/$archive"
temp_root="${RUNNER_TEMP:-${TMPDIR:-/tmp}}"
toolchain_root="$temp_root/zig-toolchain"
zig_dir="$toolchain_root/$zig_folder"
zig_bin="$zig_dir/zig"
zig_target="${zig_arch}-linux-gnu.${glibc}"
multiarch_lib="/usr/lib/${zig_arch}-linux-gnu"

stage=""
extract_stage=""
smoke_dir=""
cleanup() {
  if [ -n "$stage" ]; then rm -rf "$stage"; fi
  if [ -n "$extract_stage" ]; then rm -rf "$extract_stage"; fi
  if [ -n "$smoke_dir" ]; then rm -rf "$smoke_dir"; fi
}
trap cleanup EXIT

verify_archive() {
  local path=$1
  local dir base
  [ -f "$path" ] && [ ! -L "$path" ] || return 1
  dir=$(dirname "$path")
  base=$(basename "$path")
  (cd "$dir" && printf '%s  %s\n' "$zig_sha256" "$base" | sha256sum -c --status >/dev/null 2>&1)
}

archive_ready=0
if [ -f "$archive_cache" ] && [ ! -L "$archive_cache" ]; then
  if verify_archive "$archive_cache"; then
    archive_ready=1
    echo "setup-linux-zig-cc: verified cached archive $archive_cache (sha256=$zig_sha256)" >&2
  else
    echo "setup-linux-zig-cc: cached archive $archive_cache failed SHA-256 check; removing and re-downloading" >&2
    rm -f "$archive_cache"
  fi
elif [ -e "$archive_cache" ] || [ -L "$archive_cache" ]; then
  echo "setup-linux-zig-cc: unexpected cache entry at $archive_cache; removing and re-downloading" >&2
  rm -rf "$archive_cache"
fi

if [ "$archive_ready" != "1" ]; then
  mkdir -p "$cache_root"
  stage=$(mktemp -d "$cache_root/.zig-download.XXXXXXXX")
  download_path="$stage/$archive"
  # Try shuffled community mirrors first and keep ziglang.org as the final fallback (matching the
  # Zig Software Foundation CI mirror policy). Every download is verified against $zig_sha256 below.
  mirrors=(
    "https://pkg.hexops.org/zig/${archive}"
    "https://zigmirror.hryx.net/zig/${archive}"
    "https://zig.linus.dev/zig/${archive}"
    "https://zig.squirl.dev/${archive}"
    "https://zig.mirror.mschae23.de/zig/${archive}"
    "https://ziglang.freetls.fastly.net/${archive}"
    "https://zig.tilok.dev/${archive}"
    "https://zig-mirror.tsimnet.eu/zig/${archive}"
    "https://zigmirror.com/${archive}"
  )
  i=$((${#mirrors[@]} - 1))
  while [ "$i" -gt 0 ]; do
    j=$((RANDOM % (i + 1)))
    tmp_mirror="${mirrors[i]}"
    mirrors[i]="${mirrors[j]}"
    mirrors[j]="$tmp_mirror"
    i=$((i - 1))
  done
  fallback_url="https://ziglang.org/download/${zig_ver}/${archive}"
  sources=("${mirrors[@]}" "$fallback_url")
  fetched=0
  for url in "${sources[@]}"; do
    rm -f "$download_path"
    # Fail over quickly from stalled community mirrors; keep a wider window for ziglang.org last.
    speed_limit=262144
    speed_time=10
    max_time=45
    if [ "$url" = "$fallback_url" ]; then
      speed_limit=65536
      speed_time=15
      max_time=180
    fi
    echo "setup-linux-zig-cc: downloading $url" >&2
    if ! curl --fail --silent --show-error --location \
      --connect-timeout 15 \
      --speed-limit "$speed_limit" \
      --speed-time "$speed_time" \
      --max-time "$max_time" \
      -o "$download_path" "$url"; then
      echo "setup-linux-zig-cc: download failed from $url; trying next source" >&2
      continue
    fi
    if ! verify_archive "$download_path"; then
      actual_sha=$(sha256sum "$download_path" | cut -d' ' -f1)
      echo "setup-linux-zig-cc: SHA-256 mismatch from $url (got $actual_sha, expected $zig_sha256)" >&2
      rm -f "$download_path"
      continue
    fi
    fetched=1
    break
  done
  if [ "$fetched" != "1" ]; then
    echo "setup-linux-zig-cc: failed to download verified Zig $zig_ver archive" >&2
    exit 1
  fi
  mv -f "$download_path" "$archive_cache"
  rm -rf "$stage"
  stage=""
fi

if ! verify_archive "$archive_cache"; then
  echo "setup-linux-zig-cc: archive $archive_cache failed SHA-256 verification before extraction" >&2
  exit 1
fi

mkdir -p "$toolchain_root"
extract_stage=$(mktemp -d "$toolchain_root/.extract.XXXXXXXX")
tar -xJf "$archive_cache" -C "$extract_stage" --strip-components=1
got_ver=$("$extract_stage/zig" version)
if [ "$got_ver" != "$zig_ver" ]; then
  echo "setup-linux-zig-cc: unpacked Zig reported version '$got_ver', expected '$zig_ver'" >&2
  exit 1
fi
rm -rf "$zig_dir"
mv "$extract_stage" "$zig_dir"
extract_stage=""
echo "setup-linux-zig-cc: extracted verified Zig $zig_ver to $zig_bin (archive sha256=$zig_sha256)" >&2

out="$temp_root/zig-cc"
mkdir -p "$out"

write_wrapper() {
  local wrapper_path=$1
  local subcmd=$2
  local q_zig q_target q_lib
  printf -v q_zig '%q' "$zig_bin"
  printf -v q_target '%q' "$zig_target"
  printf -v q_lib '%q' "$multiarch_lib"
  cat > "$wrapper_path" <<EOF
#!/usr/bin/env bash
set -euo pipefail
args=()
linking=1
while [ \$# -gt 0 ]; do
  case "\$1" in
    -target)
      shift
      if [ \$# -gt 0 ]; then shift; fi
      ;;
    --target=* | -target=* | -fuse-ld=* | -Wl,--fix-cortex-a53-843419)
      shift
      ;;
    -c | -S | -E | -M | -MM | -fsyntax-only | -v | --version | -V | -dumpversion | -dumpmachine | -print-*)
      linking=0
      args+=("\$1")
      shift
      ;;
    *)
      args+=("\$1")
      shift
      ;;
  esac
done
if [ "\$linking" = 1 ] && [ "\${#args[@]}" -gt 0 ] && [ -d ${q_lib} ]; then
  args+=("-L${multiarch_lib}" "-Wl,-rpath-link,${multiarch_lib}")
fi
exec ${q_zig} ${subcmd} -target ${q_target} \${args[@]+"\${args[@]}"}
EOF
  chmod 0755 "$wrapper_path"
}

write_wrapper "$out/zig-cc" "cc"
write_wrapper "$out/zig-c++" "c++"

# Smoke-test zig-cc and warm Zig's glibc stub cache before parallel Cargo builds start.
smoke_dir=$(mktemp -d "$out/.smoke.XXXXXXXX")
smoke_bin="$smoke_dir/smoke"
printf 'int main(void) { return 0; }\n' | "$out/zig-cc" -x c - -o "$smoke_bin"
"$smoke_bin"
if command -v readelf >/dev/null 2>&1; then
  smoke_glibc=$(readelf -V "$smoke_bin" | grep -Eo 'GLIBC_[0-9]+(\.[0-9]+)+' | sed 's/^GLIBC_//' | sort -uV | tail -n1 || true)
  if [ -n "$smoke_glibc" ]; then
    highest=$(printf '%s\n%s\n' "$glibc" "$smoke_glibc" | sort -V | tail -n1)
    if [ "$highest" != "$glibc" ]; then
      echo "setup-linux-zig-cc: smoke binary required GLIBC_$smoke_glibc > GLIBC_$glibc" >&2
      exit 1
    fi
  fi
fi
rm -rf "$smoke_dir"

export_var() {
  local key=$1
  local val=$2
  if [ -n "${GITHUB_ENV:-}" ]; then
    printf '%s=%s\n' "$key" "$val" >> "$GITHUB_ENV"
  fi
  echo "setup-linux-zig-cc: $key=$val" >&2
}

export_var "CC_${target_lower}" "$out/zig-cc"
export_var "CXX_${target_lower}" "$out/zig-c++"
export_var "CXXSTDLIB_${target_lower}" "c++"
export_var "ZIG" "$zig_bin"
if [ "$mode" = "desktop" ]; then
  export_var "OPENCODE_RUNE_CC" "$out/zig-cc"
  # Reuse upstream generic monomorphizations on non-fat-LTO units (`-Zshare-generics=yes` via
  # `rustc-compact-unwind.sh`, whose Darwin-only compact-unwind flags stay off on Linux), matching
  # `apps/desktop/scripts/build-app.sh`. Respect caller-supplied `RUSTC_WRAPPER` (including empty
  # `RUSTC_WRAPPER=""`) and `CARGO_BUILD_RUSTC_WRAPPER`; opt out via `OPENCODE_RUNE_SHARE_GENERICS=0`.
  if [ -z "${RUSTC_WRAPPER+x}" ] && [ -z "${CARGO_BUILD_RUSTC_WRAPPER+x}" ] && [ "${OPENCODE_RUNE_SHARE_GENERICS:-1}" = 1 ]; then
    wrapper="$(CDPATH= cd -- "$(dirname "${BASH_SOURCE[0]}")/.." >/dev/null && pwd -P)/apps/desktop/scripts/rustc-compact-unwind.sh"
    if [ -f "$wrapper" ] && [ -x "$wrapper" ]; then
      export_var "RUSTC_WRAPPER" "$wrapper"
    else
      echo "setup-linux-zig-cc: rustc wrapper not executable at $wrapper; leaving RUSTC_WRAPPER unset" >&2
    fi
  fi
else
  export_var "CARGO_TARGET_${target_upper}_LINKER" "$out/zig-cc"
fi
export_var "OPENCODE_RUNE_MAX_GLIBC" "$glibc"
