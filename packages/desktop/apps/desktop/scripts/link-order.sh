#!/usr/bin/env bash
# The macOS link of opencode-desktop with the functions a launch runs laid out first and together,
# so a launch whose exe is not in memory reads few pages of it. Cargo calls this as the linker
# (build-app.sh sets CARGO_TARGET_<TRIPLE>_LINKER); so are the app's code libraries when a build
# has them (see below); every other link goes to cc untouched.
#
# apps/desktop/pgo/startup-order.txt lists those functions in the order a training launch ran them
# (apps/desktop/scripts/startup-order.sh makes it), with the crate hashes taken out of the names:
# a hash changes with every Rune pin, the name without it does not. Here the list is matched
# against the names in the objects being linked, and the linker gets the real names
# (-order_file). A function the list names and this build lacks is skipped. A failure to make the
# order never fails the link: the exe is then linked as it would be without this script.
#
# Beside the exe it writes <exe>.link-order.txt: how many of the listed functions this build has.
set -uo pipefail
list=${OPENCODE_RUNE_ORDER_LIST:-}

# rustc passes a long command line as @file: one argument a line, in double quotes.
args=()
for arg in "$@"; do
  case "$arg" in
    @*)
      f=${arg#@}
      if [ -r "$f" ] && [ ! -d "$f" ]; then
        while IFS= read -r line || [ -n "$line" ]; do
          line=${line#\"}
          line=${line%\"}
          line=${line//\\\"/\"}
          args+=("${line//\\\\/\\}")
        done < "$f"
      else
        args+=("$arg")
      fi
      ;;
    *) args+=("$arg") ;;
  esac
done

out=
previous=
apple_ld=1
is_dylib=0
has_export_flag=0
objects=()
for arg in ${args[@]+"${args[@]}"}; do
  [ "$previous" = -o ] && out=$arg
  if [ "$previous" = --ld-path ]; then
    case "$arg" in
      ld | ld64 | ld_prime | */ld | */ld64 | */ld_prime) apple_ld=1 ;;
      *) apple_ld=0 ;;
    esac
  fi
  case "$arg" in
    -fuse-ld=ld | -fuse-ld=ld64 | -fuse-ld=ld_prime | -fuse-ld=classic) apple_ld=1 ;;
    -fuse-ld=*) apple_ld=0 ;;
    --ld-path=ld | --ld-path=ld64 | --ld-path=ld_prime | --ld-path=*/ld | --ld-path=*/ld64 | --ld-path=*/ld_prime) apple_ld=1 ;;
    --ld-path=*) apple_ld=0 ;;
    -dynamiclib | -bundle | -r | -Wl,-dylib | -Wl,-dylib,* | -Wl,*,-dylib | -Wl,*,-dylib,* | -Wl,-r | -Wl,-r,* | -Wl,*,-r | -Wl,*,-r,*)
      is_dylib=1
      ;;
    -exported_symbol | -exported_symbols_list | -no_exported_symbols | \
    -unexported_symbol | -unexported_symbols_list | \
    -Wl,-exported_symbol | -Wl,-exported_symbol,* | -Wl,*,-exported_symbol | -Wl,*,-exported_symbol,* | \
    -Wl,-exported_symbols_list | -Wl,-exported_symbols_list,* | -Wl,*,-exported_symbols_list | -Wl,*,-exported_symbols_list,* | \
    -Wl,-no_exported_symbols | -Wl,-no_exported_symbols,* | -Wl,*,-no_exported_symbols | -Wl,*,-no_exported_symbols,* | \
    -Wl,-unexported_symbol | -Wl,-unexported_symbol,* | -Wl,*,-unexported_symbol | -Wl,*,-unexported_symbol,* | \
    -Wl,-unexported_symbols_list | -Wl,-unexported_symbols_list,* | -Wl,*,-unexported_symbols_list | -Wl,*,-unexported_symbols_list,*)
      has_export_flag=1
      ;;
    *.o | *.rlib | *.a) [ -f "$arg" ] && objects+=("$arg") ;;
  esac
  previous=$arg
done
link=("$@")
keep=
is_exe=0
case "$(basename "${out:-none}")" in
  opencode-desktop | opencode_desktop-*) is_exe=1 ;;
  libopencode_layer_*.dylib)
    # One of the app's code libraries (build-app.sh, OPENCODE_RUNE_LAYERS). rustc exports a
    # library's Rust names only, but a higher library also calls the C code linked into this one
    # (SQLite, zstd: generic Rust wrappers are compiled where they are used). So every global
    # name is exported (rustc's list is dropped), and c-names.py has the archives with C code loaded
    # whole (a function only a higher library calls would otherwise not be in the file at all), from
    # a copy with its hidden names visible where the C code was compiled that way.
    link=()
    skip=0
    for arg in ${args[@]+"${args[@]}"}; do
      if [ "$skip" = 1 ]; then
        skip=0
        continue
      fi
      case "$arg" in
        -Wl,-exported_symbols_list) skip=1 ;;
        -Wl,-exported_symbols_list,*) ;;
        *) link+=("$arg") ;;
      esac
    done
    visible=()
    while IFS= read -r arg; do visible+=("$arg"); done < <(python3 "$(dirname "$0")/c-names.py" "$out.c-names" "${link[@]}")
    [ "${#visible[@]}" -eq 0 ] || link=("${visible[@]}")
    # The link is kept, with the objects rustc deletes after it: layers-exports.py makes it again
    # once the whole app is built, exporting only the names another file takes.
    case "$out" in /*) keep="$out.relink" ;; *) keep="$PWD/$out.relink" ;; esac
    rm -rf "$keep"
    mkdir -p "$keep"
    kept=()
    count=0
    for arg in "${link[@]}"; do
      case "$arg" in
        *.o)
          if [ -f "$arg" ]; then
            count=$((count + 1))
            cp "$arg" "$keep/$count-${arg##*/}"
            arg="$keep/$count-${arg##*/}"
          fi
          ;;
      esac
      kept+=("$arg")
    done
    printf '%s\n' "${kept[@]}" > "$keep/args"
    pwd > "$keep/cwd"
    ;;
  *) exec cc "$@" ;;
esac
# Explicitly request Apple ld_prime's code deduplication pass (overriding any earlier
# `-no_deduplicate`); set OPENCODE_RUNE_DEDUPLICATE=0 to opt out.
dedup=()
if [ "${OPENCODE_RUNE_DEDUPLICATE:-1}" = 1 ] && [ "$apple_ld" = 1 ]; then
  dedup=(-Wl,-deduplicate)
fi
# Keep only __mh_execute_header in the main executable's export trie so -Zshare-generics=yes
# does not leave default-visibility Rust generics in LC_DYLD_EXPORTS_TRIE (Apple's strip leaves
# unreferenced trie bytes behind). Skipped for layered builds, non-Apple linkers, non-executables,
# and explicit exported/unexported symbol flags (ld forbids combining them); set
# OPENCODE_RUNE_EXPORT_ALL=1 to opt out.
exp=()
if [ "$is_exe" = 1 ] && [ "$is_dylib" = 0 ] && [ "${OPENCODE_RUNE_LAYERS:-0}" != 1 ] && [ "$apple_ld" = 1 ] && [ "$has_export_flag" = 0 ] && [ "${OPENCODE_RUNE_EXPORT_ALL:-0}" != 1 ]; then
  exp=(-Wl,-exported_symbol,__mh_execute_header)
fi
[ "${#exp[@]}" -eq 0 ] || link+=("${exp[@]}")
run_cc() {
  if [ "${#dedup[@]}" -gt 0 ]; then
    cc "$@" "${dedup[@]}" && exit 0
    echo "link order: the link failed with -deduplicate; retrying without it" >&2
  fi
  exec cc "$@"
}
[ -n "$list" ] && [ -s "$list" ] && [ "${#objects[@]}" -gt 0 ] || run_cc "${link[@]}"

order=$(mktemp -t opencode-order)
trap 'rm -f "$order"' EXIT
# nm prints an archive's member names and its complaints about members that are not objects:
# only lines that are symbols pass. The two patterns are the list's own (startup-order.sh).
{ nm -j -U "${objects[@]}" 2>/dev/null || true; } | awk -v list="$list" '
  function plain(name) {
    sub(/^_/, "", name)
    sub(/\.llvm\.[0-9]+$/, "", name)
    gsub(/Cs[0-9A-Za-z][0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?_/, "C", name)
    gsub(/B[0-9A-Za-z]?[0-9A-Za-z]?[0-9A-Za-z]?_/, "B_", name)
    return name
  }
  BEGIN {
    while ((getline line < list) > 0) if (line != "" && line !~ /^#/ && !(line in rank)) rank[line] = ++count
  }
  /^_/ { key = plain($0); if (key in rank && !($0 in seen)) { seen[$0] = 1; print rank[key] "\t" $0 } }
' | sort -n -s -k1,1 > "$order.ranked"
cut -f2 "$order.ranked" > "$order"
found=$(cut -f1 "$order.ranked" | uniq | wc -l | tr -d ' ')
listed=$(grep -c -v -e '^#' -e '^$' "$list")
rm -f "$order.ranked"
echo "link order: $found of $listed listed functions are in this build ($(wc -l < "$order" | tr -d ' ') symbols)" | tee "$out.link-order.txt" >&2
[ -s "$order" ] || run_cc "${link[@]}"
if [ -n "$keep" ]; then
  cp "$order" "$keep/order"
  printf '%s\n' "-Wl,-order_file,$keep/order" >> "$keep/args"
fi
# The order is an optimisation: a link that fails with it is made again without it.
if [ "${#dedup[@]}" -gt 0 ]; then
  cc "${link[@]}" "${dedup[@]}" -Wl,-order_file,"$order" && exit 0
  echo "link order: the link failed with -deduplicate and the order file; retrying order file without -deduplicate" | tee -a "$out.link-order.txt" >&2
fi
cc "${link[@]}" -Wl,-order_file,"$order" && exit 0
echo "link order: the link failed with the order file; linking without it" | tee -a "$out.link-order.txt" >&2
run_cc "${link[@]}"
