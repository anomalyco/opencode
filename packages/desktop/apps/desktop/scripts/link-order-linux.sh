#!/usr/bin/env bash
# The Linux link of opencode-desktop with the functions a launch runs laid out first and together,
# so a launch whose exe is not in memory reads few pages of it. Cargo calls this as the linker for
# the Linux targets (`.cargo/config.toml`); every link but the app's exe goes to cc untouched.
#
# It is link-order.sh's method (the macOS link) for lld: apps/desktop/pgo/startup-order-linux.txt
# (falling back to startup-order.txt) lists those functions in the order Linux training launches
# ran them, with crate hashes taken out of the names (a hash changes with every Rune pin, the name
# without it does not). Here the list is matched against the objects being linked:
# - Under cc with -fuse-ld=lld, matched symbol names go to lld via --symbol-ordering-file.
# - Under zig-cc (which invokes Zig's bundled lld but rejects -Wl,--symbol-ordering-file in its
#   driver), matched .text.* input section names go to lld via a -T linker script using
#   INSERT BEFORE .text, preserving zig-cc's glibc symbol versioning and ELF segments.
# A function the list names and this build lacks is skipped.
#
# When no explicit `-fuse-ld=` or `--ld-path=` flag is passed (and not delegating to `zig-cc`), the
# wrapper auto-detects `ld.lld` (`-fuse-ld=lld`, which also enables startup symbol ordering),
# `ld.mold` (`-fuse-ld=mold` on Clang or GCC 12+), or `wild` (`--ld-path=wild` on Clang) from
# `$PATH`, falling back cleanly to the default `cc` linker if none is installed or if the
# auto-selected linker fails.
#
# The order is an optimisation and never fails a build: with no list, no inspection tool, a linker
# that is not lld (it alone takes an order), or a link that fails with the order, the exe is linked
# exactly as it would be without this script, and the build log says so in one line.
# On unshipped PR dry-run builds (`OPENCODE_CHANNEL=pr`), zig-cc skips the linker-script ordering
# pass by default unless `OPENCODE_RUNE_LINK_ORDER=1` is set explicitly; `dev` and `latest` (stable)
# releases always keep full ordering. OPENCODE_RUNE_LINK_ORDER=0 links without it, and
# OPENCODE_RUNE_LINK_ORDER_JOBS bounds parallel section scanning under zig-cc (defaults to detected
# CPUs, capped at 16). Beside the exe it writes <exe>.link-order.txt.
set -uo pipefail

cc_bin=${OPENCODE_RUNE_CC:-cc}

zig_cc=0
case "$cc_bin" in
  zig-cc | */zig-cc | zig-c++ | */zig-c++) zig_cc=1 ;;
esac

# Expand rustc's @response files once so we can inspect output name, explicit linker flags, linker
# scripts, and input objects across both direct arguments and response-file entries.
args=()
for arg in "$@"; do
  case "$arg" in
    @*)
      if [ -f "${arg#@}" ]; then
        while IFS= read -r line || [ -n "$line" ]; do
          line=${line#\"}
          line=${line%\"}
          line=${line//\\\"/\"}
          args+=("${line//\\\\/\\}")
        done < "${arg#@}"
      else
        args+=("$arg")
      fi
      ;;
    *) args+=("$arg") ;;
  esac
done

out=
previous=
has_explicit_ld=0
ld_path=
fuse_ld=
lld=$zig_cc
mold=0
has_script=0
has_icf=0
objects=()
for arg in "${args[@]}"; do
  [ "$previous" = -o ] && out=$arg
  [ "$previous" = --icf ] && has_icf=1
  if [ "$previous" = --ld-path ]; then
    has_explicit_ld=1
    ld_path=$arg
    previous=
    continue
  fi
  case "$arg" in
    -fuse-ld=*) has_explicit_ld=1; fuse_ld=${arg#-fuse-ld=} ;;
    --ld-path=*) has_explicit_ld=1; ld_path=${arg#--ld-path=} ;;
    --ld-path) has_explicit_ld=1 ;;
    --icf=*) has_icf=1 ;;
    -T | -T* | --script | --script=*) has_script=1 ;;
    -Wl,*)
      case ",${arg#-Wl,}," in
        *,-T* | *,--script,* | *,--script=*) has_script=1 ;;
      esac
      case ",${arg#-Wl,}," in
        *,--icf=* | *,--icf,*) has_icf=1 ;;
      esac
      ;;
    *.o | *.rlib | *.a) [ -f "$arg" ] && objects+=("$arg") ;;
  esac
  previous=$arg
done
# Clang gives --ld-path precedence over -fuse-ld= regardless of argument order.
if [ -n "$ld_path" ]; then
  case "${ld_path##*/}" in
    lld | ld.lld | ld.lld-* | ld64.lld | lld-link) lld=1; mold=0 ;;
    mold | ld.mold) lld=0; mold=1 ;;
    *) lld=0; mold=0 ;;
  esac
elif [ -n "$fuse_ld" ]; then
  case "${fuse_ld##*/}" in
    lld | lld-* | ld.lld | ld.lld-* | ld64.lld | lld-link) lld=1; mold=0 ;;
    mold | mold-* | ld.mold) lld=0; mold=1 ;;
    *) lld=0; mold=0 ;;
  esac
fi
# zig-cc strips -fuse-ld=* and always links via Zig's bundled lld.
if [ "$zig_cc" = 1 ]; then
  lld=1
  mold=0
fi

# Auto-detect a fast linker when the caller did not choose one explicitly (and zig-cc is not active).
# Prefer ld.lld (works with both GCC and Clang and supports --symbol-ordering-file), then ld.mold
# (Clang or GCC 12+), then wild (Clang --ld-path=wild).
cc_cmd=("$cc_bin")
auto_ld=0
if [ "$zig_cc" = 0 ] && [ "$has_explicit_ld" = 0 ]; then
  if command -v ld.lld >/dev/null 2>&1; then
    cc_cmd+=(-fuse-ld=lld)
    auto_ld=1
    lld=1
  fi
  if [ "$auto_ld" = 0 ] && command -v ld.mold >/dev/null 2>&1; then
    cc_ver=$("$cc_bin" --version 2>/dev/null || true)
    if printf '%s\n' "$cc_ver" | grep -qi clang; then
      cc_cmd+=(-fuse-ld=mold)
      auto_ld=1
      mold=1
    elif printf '%s\n' "$cc_ver" | grep -qiE 'gcc|free software foundation'; then
      gcc_ver=$("$cc_bin" -dumpversion 2>/dev/null || true)
      gcc_major=${gcc_ver%%.*}
      if [ -n "$gcc_major" ] && [ "$gcc_major" -ge 12 ] 2>/dev/null; then
        cc_cmd+=(-fuse-ld=mold)
        auto_ld=1
        mold=1
      fi
    fi
  fi
  if [ "$auto_ld" = 0 ] && command -v wild >/dev/null 2>&1; then
    cc_ver=$("$cc_bin" --version 2>/dev/null || true)
    if printf '%s\n' "$cc_ver" | grep -qi clang; then
      cc_cmd+=(--ld-path=wild)
      auto_ld=1
    fi
  fi
fi

# Populated only for the app exe when linking through lld (excluding zig-cc, whose driver rejects
# --icf) or mold, never GNU ld.bfd or wild, and never forwarded to the plain `$cc_bin` fallback below.
icf_args=()

# Run the link with safe ICF (when active) and the auto-selected fast linker if active; on failure,
# drop `--icf=safe` first and then the auto-selected linker so an injected flag never breaks a build.
run_link() {
  if [ "${#icf_args[@]}" -gt 0 ]; then
    "${cc_cmd[@]}" "$@" "${icf_args[@]}" && exit 0
    echo "link-order-linux: link failed with --icf=safe; retrying without it" >&2
  fi
  if [ "$auto_ld" = 1 ]; then
    "${cc_cmd[@]}" "$@" && exit 0
    echo "link-order-linux: auto-selected linker (${cc_cmd[1]}) failed; retrying with default $cc_bin" >&2
    exec "$cc_bin" "$@"
  fi
  exec "${cc_cmd[@]}" "$@"
}

# Anything this script does not order is handed on at once (still benefiting from auto-detected linker).
case "$(basename "${out:-none}")" in
  opencode-desktop | opencode_desktop-*) ;;
  *) run_link "$@" ;;
esac
if [ "${OPENCODE_RUNE_ICF:-1}" = 1 ] && [ "$has_icf" = 0 ] && [ "$zig_cc" = 0 ] && { [ "$lld" = 1 ] || [ "$mold" = 1 ]; }; then
  icf_args=(-Wl,--icf=safe)
fi
[ "${OPENCODE_RUNE_LINK_ORDER:-1}" = 1 ] || run_link "$@"

note() {
  echo "link order: $1" >&2
  echo "link order: $1" >> "$out.link-order.txt" 2>/dev/null || true
}
rm -f "$out.link-order.txt"

if [ "$zig_cc" = 1 ] && [ -z "${OPENCODE_RUNE_LINK_ORDER:-}" ] && [ "${OPENCODE_CHANNEL:-}" = pr ]; then
  note "skipping linker-script order on PR zig-cc build (set OPENCODE_RUNE_LINK_ORDER=1 to force); linked without the order"
  run_link "$@"
fi

pgo_dir=$(CDPATH= cd -- "$(dirname "$0")" >/dev/null && pwd)/../pgo
if [ -n "${OPENCODE_RUNE_ORDER_LIST:-}" ]; then
  list=$OPENCODE_RUNE_ORDER_LIST
elif [ -s "$pgo_dir/startup-order-linux.txt" ]; then
  list=$pgo_dir/startup-order-linux.txt
else
  list=$pgo_dir/startup-order.txt
fi

if [ ! -s "$list" ]; then
  note "no list at $list; linked without the order"
  run_link "$@"
fi
if [ "$lld" != 1 ]; then
  note "this link does not go through lld (only it takes an order); linked without the order"
  run_link "$@"
fi
if [ "${#objects[@]}" -eq 0 ]; then
  note "no objects to read; linked without the order"
  run_link "$@"
fi

if [ "$zig_cc" = 1 ]; then
  if [ "$has_script" = 1 ]; then
    note "link already passes a linker script; linked without the order"
    run_link "$@"
  fi
  if command -v readelf >/dev/null 2>&1; then
    sec_tool=readelf
  elif command -v objdump >/dev/null 2>&1; then
    sec_tool=objdump
  else
    note "no readelf or objdump; linked without the order"
    run_link "$@"
  fi
  tmpdir=$(mktemp -d "${TMPDIR:-/tmp}/opencode-order.XXXXXX") || run_link "$@"
  trap 'rm -rf "$tmpdir"' EXIT
  order="$tmpdir/order"
  # Match each listed function against the actual .text.* input section names (including
  # .text.hot.*, .text.unlikely.*, .text.startup.*, .text.exit.*). The two regexes in plain()
  # are the list's own (startup-order.sh). Scan and filter objects in parallel contiguous slices
  # (bounded batches of 64 to keep argv compact), then deduplicate in original encounter order and
  # stable-sort by rank so tied ranks preserve exact single-threaded first-encounter order.
  scan_section_chunk() {
    local start=$1 end=$2 out_part=$3
    {
      local idx
      local -a batch=()
      for ((idx = start; idx < end; idx++)); do
        batch+=("${objects[$idx]}")
        if [ "${#batch[@]}" -ge 64 ]; then
          if [ "$sec_tool" = readelf ]; then
            LC_ALL=C readelf -SW "${batch[@]}" 2>/dev/null || true
          else
            LC_ALL=C objdump -h "${batch[@]}" 2>/dev/null || true
          fi
          batch=()
        fi
      done
      if [ "${#batch[@]}" -gt 0 ]; then
        if [ "$sec_tool" = readelf ]; then
          LC_ALL=C readelf -SW "${batch[@]}" 2>/dev/null || true
        else
          LC_ALL=C objdump -h "${batch[@]}" 2>/dev/null || true
        fi
      fi
    } | LC_ALL=C awk -v list="$list" -v tool="$sec_tool" '
      function plain(name) {
        if (index(name, ".llvm.") > 0) sub(/\.llvm\.[0-9]+$/, "", name)
        if (index(name, "Cs") > 0) gsub(/Cs[0-9A-Za-z][0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?_/, "C", name)
        if (index(name, "B") > 0) gsub(/B[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?_/, "B_", name)
        return name
      }
      BEGIN {
        while ((getline line < list) > 0) if (line != "" && line !~ /^#/ && !(line in rank)) rank[line] = ++count
        close(list)
      }
      {
        sec = ""
        if (tool == "readelf") {
          if (index($0, ".text.") > 0 && $0 ~ /^[ \t]*\[[ \t]*[0-9]+\][ \t]+\.text\./) {
            sub(/^[ \t]*\[[ \t]*[0-9]+\][ \t]+/, "")
            if ($2 == "PROGBITS") sec = $1
          }
        } else {
          if (pending_sec != "") {
            cand = pending_sec
            pending_sec = ""
            if ($0 ~ /^[ \t]+[A-Z]/ && $0 ~ /(^|[, \t\r])CONTENTS([, \t\r]|$)/ && $0 ~ /(^|[, \t\r])CODE([, \t\r]|$)/) {
              sec = cand
            }
          }
          if (sec == "" && $1 ~ /^[0-9]+$/ && $2 ~ /^\.text\./) {
            pending_sec = $2
            next
          }
        }
        if (sec == "" || sec ~ /["\\ \t]/) next
        sym = sec
        sub(/^\.text\.(unlikely\.|hot\.|startup\.|exit\.)?/, "", sym)
        key = plain(sym)
        if (key in rank && !(sec in seen)) {
          seen[sec] = 1
          print rank[key] "\t" sec
        }
      }
    ' > "$out_part"
  }
  scan_jobs=${OPENCODE_RUNE_LINK_ORDER_JOBS:-}
  if [ -z "$scan_jobs" ]; then
    if command -v nproc >/dev/null 2>&1; then
      scan_jobs=$(nproc 2>/dev/null || true)
    elif command -v getconf >/dev/null 2>&1; then
      scan_jobs=$(getconf _NPROCESSORS_ONLN 2>/dev/null || true)
    elif command -v sysctl >/dev/null 2>&1; then
      scan_jobs=$(sysctl -n hw.ncpu 2>/dev/null || true)
    fi
  fi
  case "$scan_jobs" in
    '' | *[!0-9]*) scan_jobs=1 ;;
  esac
  scan_jobs=$((10#$scan_jobs))
  if [ "$scan_jobs" -lt 1 ]; then
    scan_jobs=1
  elif [ "$scan_jobs" -gt 16 ]; then
    scan_jobs=16
  fi
  if [ "$scan_jobs" -gt "${#objects[@]}" ]; then
    scan_jobs=${#objects[@]}
  fi
  scan_parts=()
  scan_ok=1
  obj_count=${#objects[@]}
  if [ "$scan_jobs" -le 1 ]; then
    scan_parts=("$tmpdir/part.0")
    scan_section_chunk 0 "$obj_count" "${scan_parts[0]}" || scan_ok=0
  else
    scan_base=$((obj_count / scan_jobs))
    scan_rem=$((obj_count % scan_jobs))
    scan_offset=0
    scan_pids=()
    for ((w = 0; w < scan_jobs; w++)); do
      scan_len=$scan_base
      if [ "$w" -lt "$scan_rem" ]; then
        scan_len=$((scan_len + 1))
      fi
      scan_end=$((scan_offset + scan_len))
      part="$tmpdir/part.$w"
      scan_parts+=("$part")
      scan_section_chunk "$scan_offset" "$scan_end" "$part" &
      scan_pids+=("$!")
      scan_offset=$scan_end
    done
    for pid in "${scan_pids[@]}"; do
      wait "$pid" || scan_ok=0
    done
  fi
  if [ "$scan_ok" != 1 ] || ! { LC_ALL=C awk -F $'\t' '!seen[$2]++' "${scan_parts[@]}" | LC_ALL=C sort -t $'\t' -n -s -k1,1 > "$order.ranked"; }; then
    note "failed to scan sections; linked without the order"
    rm -rf "$tmpdir"
    run_link "$@"
  fi
  cut -f2 "$order.ranked" > "$order"
  found=$(cut -f1 "$order.ranked" | uniq | wc -l | tr -d ' ')
  listed=$(grep -c -v -e '^#' -e '^$' "$list")
  if [ ! -s "$order" ]; then
    note "none of the $listed listed functions are in this build; linked without the order"
    rm -rf "$tmpdir"
    run_link "$@"
  fi
  {
    printf 'SECTIONS {\n  .text.link_order : {\n'
    awk '{ printf "    *(\"%s\")\n", $0 }' "$order"
    printf '  }\n}\nINSERT BEFORE .text;\n'
  } > "$order.ld"
  note "$found of $listed listed functions are in this build ($(wc -l < "$order" | tr -d ' ') sections via linker script)"
  # zig-cc's driver rejects --icf=safe (icf_args stays empty above), so run the ordered link once.
  "$cc_bin" "$@" -T "$order.ld" && exit 0
  note "THE LINK FAILED WITH THE ORDER SCRIPT; linking without it"
  rm -rf "$tmpdir"
  run_link "$@"
fi

if ! command -v nm >/dev/null 2>&1; then
  note "no nm; linked without the order"
  run_link "$@"
fi

tmpdir=$(mktemp -d "${TMPDIR:-/tmp}/opencode-order.XXXXXX") || run_link "$@"
trap 'rm -rf "$tmpdir"' EXIT
order="$tmpdir/order"
# nm prints archive member headers (ending in ':') and complaints about non-object members: skip
# headers and whitespace, and match any listed symbol (Rust, C, or main). The two regexes in plain()
# are the list's own (startup-order.sh).
{ nm --defined-only --format=just-symbols "${objects[@]}" 2>/dev/null || true; } | awk -v list="$list" '
  function plain(name) {
    sub(/\.llvm\.[0-9]+$/, "", name)
    gsub(/Cs[0-9A-Za-z][0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?_/, "C", name)
    gsub(/B[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?_/, "B_", name)
    return name
  }
  BEGIN {
    while ((getline line < list) > 0) if (line != "" && line !~ /^#/ && !(line in rank)) rank[line] = ++count
  }
  $0 != "" && $0 !~ /[: \t]/ { key = plain($0); if (key in rank && !($0 in seen)) { seen[$0] = 1; print rank[key] "\t" $0 } }
' | sort -n -s -k1,1 > "$order.ranked"
cut -f2 "$order.ranked" > "$order"
found=$(cut -f1 "$order.ranked" | uniq | wc -l | tr -d ' ')
listed=$(grep -c -v -e '^#' -e '^$' "$list")
if [ ! -s "$order" ]; then
  note "none of the $listed listed functions are in this build; linked without the order"
  rm -rf "$tmpdir"
  run_link "$@"
fi
note "$found of $listed listed functions are in this build ($(wc -l < "$order" | tr -d ' ') symbols)"
# A link that fails with the order is made again without it (dropping `--icf=safe` first so
# ordering is preserved when ICF fails, then falling back via run_link).
if [ "${#icf_args[@]}" -gt 0 ]; then
  "${cc_cmd[@]}" "$@" "${icf_args[@]}" -Wl,--symbol-ordering-file="$order" -Wl,--no-warn-symbol-ordering && exit 0
  note "link failed with --icf=safe and the order file; retrying order file without --icf=safe"
fi
"${cc_cmd[@]}" "$@" -Wl,--symbol-ordering-file="$order" -Wl,--no-warn-symbol-ordering && exit 0
note "THE LINK FAILED WITH THE ORDER FILE; linking without it"
rm -rf "$tmpdir"
run_link "$@"
