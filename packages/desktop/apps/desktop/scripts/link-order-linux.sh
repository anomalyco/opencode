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
# The order is an optimisation and never fails a build: with no list, no inspection tool, a linker
# that is not lld (it alone takes an order), or a link that fails with the order, the exe is linked
# exactly as it would be without this script, and the build log says so in one line.
# OPENCODE_RUNE_LINK_ORDER=0 links without it. Beside the exe it writes <exe>.link-order.txt.
set -uo pipefail

cc_bin=${OPENCODE_RUNE_CC:-cc}

# The output's name, from the arguments as given or from rustc's @file (one argument a line, in
# double quotes). Anything this script does not order is handed on at once.
out=
previous=
for arg in "$@"; do
  [ "$previous" = -o ] && out=$arg
  previous=$arg
done
response=
if [ -z "$out" ]; then
  for arg in "$@"; do
    case "$arg" in
      @*) response=${arg#@} ;;
    esac
  done
  [ -n "$response" ] && [ -f "$response" ] && out=$(grep -A1 -x -e '"-o"' -e '-o' "$response" | sed -n 2p | sed -e 's/^"//' -e 's/"$//')
fi
case "$(basename "${out:-none}")" in
  opencode-desktop | opencode_desktop-*) ;;
  *) exec "$cc_bin" "$@" ;;
esac
[ "${OPENCODE_RUNE_LINK_ORDER:-1}" = 1 ] || exec "$cc_bin" "$@"

note() {
  echo "link order: $1" >&2
  echo "link order: $1" >> "$out.link-order.txt" 2>/dev/null || true
}
rm -f "$out.link-order.txt"

zig_cc=0
case "$cc_bin" in
  zig-cc | */zig-cc | zig-c++ | */zig-c++) zig_cc=1 ;;
esac

pgo_dir=$(CDPATH= cd -- "$(dirname "$0")" >/dev/null && pwd)/../pgo
if [ -n "${OPENCODE_RUNE_ORDER_LIST:-}" ]; then
  list=$OPENCODE_RUNE_ORDER_LIST
elif [ -s "$pgo_dir/startup-order-linux.txt" ]; then
  list=$pgo_dir/startup-order-linux.txt
else
  list=$pgo_dir/startup-order.txt
fi

args=()
for arg in "$@"; do
  case "$arg" in
    @*)
      while IFS= read -r line; do
        line=${line#\"}
        line=${line%\"}
        line=${line//\\\"/\"}
        args+=("${line//\\\\/\\}")
      done < "${arg#@}"
      ;;
    *) args+=("$arg") ;;
  esac
done
objects=()
lld=$zig_cc
has_script=0
for arg in "${args[@]}"; do
  case "$arg" in
    -fuse-ld=lld | -fuse-ld=*lld*) lld=1 ;;
    -T | -T* | --script | --script=*) has_script=1 ;;
    -Wl,*)
      case ",${arg#-Wl,}," in
        *,-T* | *,--script,* | *,--script=*) has_script=1 ;;
      esac
      ;;
    *.o | *.rlib | *.a) [ -f "$arg" ] && objects+=("$arg") ;;
  esac
done
if [ ! -s "$list" ]; then
  note "no list at $list; linked without the order"
  exec "$cc_bin" "$@"
fi
if [ "$lld" != 1 ]; then
  note "this link does not go through lld (only it takes an order); linked without the order"
  exec "$cc_bin" "$@"
fi
if [ "${#objects[@]}" -eq 0 ]; then
  note "no objects to read; linked without the order"
  exec "$cc_bin" "$@"
fi

if [ "$zig_cc" = 1 ]; then
  if [ "$has_script" = 1 ]; then
    note "link already passes a linker script; linked without the order"
    exec "$cc_bin" "$@"
  fi
  if command -v readelf >/dev/null 2>&1; then
    sec_tool=readelf
  elif command -v objdump >/dev/null 2>&1; then
    sec_tool=objdump
  else
    note "no readelf or objdump; linked without the order"
    exec "$cc_bin" "$@"
  fi
  tmpdir=$(mktemp -d "${TMPDIR:-/tmp}/opencode-order.XXXXXX") || exec "$cc_bin" "$@"
  trap 'rm -rf "$tmpdir"' EXIT
  order="$tmpdir/order"
  # Match each listed function against the actual .text.* input section names (including
  # .text.hot.*, .text.unlikely.*, .text.startup.*, .text.exit.*). The two regexes in plain()
  # are the list's own (startup-order.sh).
  {
    if [ "$sec_tool" = readelf ]; then
      readelf -SW "${objects[@]}" 2>/dev/null || true
    else
      objdump -h "${objects[@]}" 2>/dev/null || true
    fi
  } | awk -v list="$list" -v tool="$sec_tool" '
    function plain(name) {
      sub(/\.llvm\.[0-9]+$/, "", name)
      gsub(/Cs[0-9A-Za-z][0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?_/, "C", name)
      gsub(/B[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?_/, "B_", name)
      return name
    }
    BEGIN {
      while ((getline line < list) > 0) if (line != "" && line !~ /^#/ && !(line in rank)) rank[line] = ++count
    }
    {
      sec = ""
      if (tool == "readelf") {
        if ($0 ~ /^[ \t]*\[[ \t]*[0-9]+\][ \t]+\.text\./) {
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
  ' | sort -n -s -k1,1 > "$order.ranked"
  cut -f2 "$order.ranked" > "$order"
  found=$(cut -f1 "$order.ranked" | uniq | wc -l | tr -d ' ')
  listed=$(grep -c -v -e '^#' -e '^$' "$list")
  if [ ! -s "$order" ]; then
    note "none of the $listed listed functions are in this build; linked without the order"
    rm -rf "$tmpdir"
    exec "$cc_bin" "$@"
  fi
  {
    printf 'SECTIONS {\n  .text.link_order : {\n'
    awk '{ printf "    *(\"%s\")\n", $0 }' "$order"
    printf '  }\n}\nINSERT BEFORE .text;\n'
  } > "$order.ld"
  note "$found of $listed listed functions are in this build ($(wc -l < "$order" | tr -d ' ') sections via linker script)"
  # A link that fails with the order is made again without it, with the arguments as they came.
  "$cc_bin" "$@" -T "$order.ld" && exit 0
  note "THE LINK FAILED WITH THE ORDER SCRIPT; linking without it"
  rm -rf "$tmpdir"
  exec "$cc_bin" "$@"
fi

if ! command -v nm >/dev/null 2>&1; then
  note "no nm; linked without the order"
  exec "$cc_bin" "$@"
fi

tmpdir=$(mktemp -d "${TMPDIR:-/tmp}/opencode-order.XXXXXX") || exec "$cc_bin" "$@"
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
  exec "$cc_bin" "$@"
fi
note "$found of $listed listed functions are in this build ($(wc -l < "$order" | tr -d ' ') symbols)"
# A link that fails with the order is made again without it, with the arguments as they came.
"$cc_bin" "$@" -Wl,--symbol-ordering-file="$order" -Wl,--no-warn-symbol-ordering && exit 0
note "THE LINK FAILED WITH THE ORDER FILE; linking without it"
rm -rf "$tmpdir"
exec "$cc_bin" "$@"
