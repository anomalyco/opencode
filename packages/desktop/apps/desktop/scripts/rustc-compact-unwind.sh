#!/usr/bin/env bash
# rustc wrapper for packaged macOS and Linux builds (build-app.sh and setup-linux-zig-cc.sh set
# RUSTC_WRAPPER to this): trims DWARF unwind tables (__eh_frame) in favor of the linker's compact
# table (__unwind_info) on macOS, enables cross-crate generic sharing on non-fat-LTO units, and
# strips workspace / Cargo home prefixes from emitted source paths on release compile units.
#
# Without unwind tuning, 79 % of the Apple silicon exe's functions (47,212 of 59,537 in a fat-LTO
# build, 125,183 of 145,052 in a thin one) carry a DWARF entry: 3.7 MiB and 9.2 MiB of the exe,
# which macOS reads before a first run like every other byte. Two defaults cause it, and each flag
# below lifts one:
#   -Zuse-sync-unwind=yes   (all macOS: aarch64-apple-darwin and x86_64-apple-darwin) rustc asks
#                           for unwind rows at every instruction ("async"), epilogues included,
#                           which the compact form cannot say. Rows at calls are what a panic
#                           needs; clang builds arm64 macOS code this way, and Intel macOS drops
#                           per-instruction async __eh_frame rows too.
#   -Cllvm-args=--emit-compact-unwind-non-canonical
#                           (all macOS: aarch64-apple-darwin and x86_64-apple-darwin) LLVM keeps the
#                           compact form from functions whose landing pads use a personality other
#                           than C++'s or Objective-C's, so from every Rust function with a
#                           destructor on its stack. The linker takes up to three personalities; the
#                           exe has two.
# Panics still unwind and are caught (catch_unwind, a thread's join); crash reports and samplers
# walk frame pointers and the compact table.
#
# Also enables `-Zshare-generics=yes` on non-fat-LTO units so downstream crates reuse upstream
# monomorphizations instead of emitting duplicate copies when `incremental = false` (such as
# `release-quick`, `release-thin`, `perf`, and external deps).
#
# Also emits stable `--remap-path-prefix` flags (general -> specific, since rustc applies the last
# matching rule) so `core::panic::Location` / `file!()` strings drop host- and runner-specific
# prefixes (workspace root -> ``, `CARGO_TARGET_DIR` -> `target`, `CARGO_HOME/registry/src/<idx>`
# -> ``, active `CARGO_HOME/git/checkouts/<repo>-<hash>/<rev>` -> `<repo>`, with relative `cargo`,
# `registry`, and `git` fallbacks) without affecting `include_str!` / `include_bytes!` reads or
# `CARGO_MANIFEST_DIR`. Uses pure-Bash string ops and globs (zero forks per compile unit for normal
# canonical absolute invocation paths; the existing `uname -sm` fallback still forks only when
# `OSTYPE`/`HOSTTYPE` do not identify the host) and skips proc-macros, compiler probes, kept-symbol
# builds, debuginfo / debug-assertions units, and invocations that already pass
# `--remap-path-prefix`. Git repo names containing `=` fall back to the generic `git` mapping.
# Also passes straight through (no injected flags or `RUSTC_BOOTSTRAP`) when
# `RUSTC_WORKSPACE_WRAPPER` or `CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER` is non-empty, since Cargo then
# passes the inner wrapper as `$1` (matching `rustc-share-generics.rs`).
#
# Opt-outs:
#   OPENCODE_RUNE_SHARE_GENERICS=0  disable `-Zshare-generics=yes`
#   OPENCODE_RUNE_COMPACT_UNWIND=0  disable both unwind flags (unless OPENCODE_RUNE_SYNC_UNWIND=1)
#   OPENCODE_RUNE_SYNC_UNWIND=0     disable `-Zuse-sync-unwind=yes` (defaults to COMPACT_UNWIND)
#   OPENCODE_RUNE_REMAP_PATHS=0     disable `--remap-path-prefix` (also skipped when
#                                   OPENCODE_RUNE_KEEP_SYMBOLS=1, debuginfo/debug-assertions is on,
#                                   or the caller already supplies `--remap-path-prefix`)
#
# -Z needs RUSTC_BOOTSTRAP. It is set for cargo's own compile units only (they carry
# `-C metadata=`) and only when a `-Z` flag is appended (never for `--remap-path-prefix` alone),
# never for the probes build scripts run to find out whether the compiler is a nightly: those must
# keep answering "stable", or crates switch to unstable code paths.
set -euo pipefail
rustc=$1
shift
if [ -n "${RUSTC_WORKSPACE_WRAPPER:-}" ] || [ -n "${CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER:-}" ]; then
  exec "$rustc" ${1+"$@"}
fi
unit=0
fat_lto=0
has_share_generics=0
has_debuginfo=0
has_debug_assertions=0
has_remap=0
is_probe=0
is_proc_macro=0
end_of_opts=0
target=
previous=

scan_codegen() {
  case "$1" in
    metadata=*) unit=1 ;;
    lto | lto=fat | lto=yes | lto=y | lto=true | lto=on) fat_lto=1 ;;
    lto=*) fat_lto=0 ;;
    debuginfo=0 | debuginfo=none) has_debuginfo=0 ;;
    debuginfo=*) has_debuginfo=1 ;;
    debug-assertions | debug-assertions=yes | debug-assertions=y | debug-assertions=true | debug-assertions=on) has_debug_assertions=1 ;;
    debug-assertions=no | debug-assertions=n | debug-assertions=false | debug-assertions=off) has_debug_assertions=0 ;;
    debug-assertions=*) has_debug_assertions=1 ;;
  esac
}

for arg in ${1+"$@"}; do
  if [ "$end_of_opts" = 1 ]; then
    break
  fi
  if [ -n "$previous" ]; then
    case "$previous" in
      -C | --codegen) scan_codegen "$arg" ;;
      -Z)
        case "$arg" in
          share-generics | share-generics=*) has_share_generics=1 ;;
        esac
        ;;
      --target) target=$arg ;;
      --crate-type)
        case ",$arg," in
          *,proc-macro,*) is_proc_macro=1 ;;
        esac
        ;;
    esac
    previous=
    continue
  fi
  case "$arg" in
    --) end_of_opts=1 ;;
    -C | --codegen | -Z | --target | --crate-type) previous=$arg ;;
    --remap-path-prefix)
      has_remap=1
      previous=$arg
      ;;
    --print)
      is_probe=1
      previous=$arg
      ;;
    --out-dir | -o | -L | -l | --extern | --crate-name | --cfg | --check-cfg | --emit | --sysroot | --cap-lints | --edition | --error-format | --json | --color | --explain | --force-warn | -A | -W | -D | -F | --allow | --warn | --deny | --forbid)
      previous=$arg
      ;;
    -C*) scan_codegen "${arg#-C}" ;;
    --codegen=*) scan_codegen "${arg#--codegen=}" ;;
    -Zshare-generics | -Zshare-generics=*) has_share_generics=1 ;;
    --target=*) target=${arg#--target=} ;;
    -g) has_debuginfo=1 ;;
    --remap-path-prefix=*) has_remap=1 ;;
    --crate-type=*)
      case ",${arg#--crate-type=}," in
        *,proc-macro,*) is_proc_macro=1 ;;
      esac
      ;;
    --print=* | --version | -V | -vV | -Vv) is_probe=1 ;;
  esac
done
[ "$unit" = 1 ] || exec "$rustc" ${1+"$@"}
extra=()
needs_bootstrap=0
compact_unwind=${OPENCODE_RUNE_COMPACT_UNWIND:-1}
sync_unwind=${OPENCODE_RUNE_SYNC_UNWIND:-$compact_unwind}
if [ "$sync_unwind" = 1 ] || [ "$compact_unwind" = 1 ]; then
  is_darwin=0
  case "$target" in
    aarch64-apple-darwin | x86_64-apple-darwin)
      is_darwin=1
      ;;
    "")
      # Prefer Bash's built-in host variables over forking `uname` on every compile unit.
      case "${OSTYPE:-}:${HOSTTYPE:-}" in
        darwin*:arm64 | darwin*:aarch64 | darwin*:x86_64)
          is_darwin=1
          ;;
        darwin*:* | :*)
          case "$(uname -sm)" in
            "Darwin arm64" | "Darwin x86_64") is_darwin=1 ;;
          esac
          ;;
      esac
      ;;
  esac
  if [ "$is_darwin" = 1 ] && [ "$sync_unwind" = 1 ]; then
    extra+=(-Zuse-sync-unwind=yes)
    needs_bootstrap=1
  fi
  if [ "$is_darwin" = 1 ] && [ "$compact_unwind" = 1 ]; then
    extra+=(-Cllvm-args=--emit-compact-unwind-non-canonical)
  fi
fi
if [ "${OPENCODE_RUNE_SHARE_GENERICS:-1}" = 1 ] && [ "$fat_lto" = 0 ] && [ "$has_share_generics" = 0 ]; then
  extra+=(-Zshare-generics=yes)
  needs_bootstrap=1
fi
if [ "$has_remap" = 0 ] && [ -n "${RUSTFLAGS:-}" ]; then
  case " ${RUSTFLAGS} " in
    *[[:space:]]--remap-path-prefix[[:space:]]* | *[[:space:]]--remap-path-prefix=*) has_remap=1 ;;
  esac
fi
if [ "$has_remap" = 0 ] && [ -n "${CARGO_ENCODED_RUSTFLAGS:-}" ]; then
  us=$'\x1f'
  case "${us}${CARGO_ENCODED_RUSTFLAGS}${us}" in
    *"${us}--remap-path-prefix${us}"* | *"${us}--remap-path-prefix="*) has_remap=1 ;;
  esac
fi
if [ "${OPENCODE_RUNE_REMAP_PATHS:-1}" = 1 ] \
  && [ "${OPENCODE_RUNE_KEEP_SYMBOLS:-0}" != 1 ] \
  && [ "$is_probe" = 0 ] \
  && [ "$is_proc_macro" = 0 ] \
  && [ "$has_debuginfo" = 0 ] \
  && [ "$has_debug_assertions" = 0 ] \
  && [ "$has_remap" = 0 ]; then
  # Resolve `packages/desktop` with zero forks when invoked via a clean absolute path
  # (`build-app.sh` and `setup-linux-zig-cc.sh` both export absolute `RUSTC_WRAPPER`).
  script_path=${BASH_SOURCE[0]}
  desktop_root=
  case "$script_path" in
    /*)
      case "$script_path" in
        *//* | */./* | */../* | */. | */..)
          desktop_root=$(CDPATH= cd -- "${script_path%/*}/../../.." 2>/dev/null && pwd -P) || desktop_root=
          ;;
        *)
          desktop_root=${script_path%/*}
          desktop_root=${desktop_root%/*}
          desktop_root=${desktop_root%/*}
          desktop_root=${desktop_root%/*}
          ;;
      esac
      ;;
    */*) desktop_root=$(CDPATH= cd -- "${script_path%/*}/../../.." 2>/dev/null && pwd -P) || desktop_root= ;;
    *) desktop_root=$(CDPATH= cd -- "../../.." 2>/dev/null && pwd -P) || desktop_root= ;;
  esac
  pwd_alias=
  if [ -n "$desktop_root" ] && [ "$desktop_root" != "/" ] && [ -f "$desktop_root/Cargo.toml" ]; then
    extra+=("--remap-path-prefix=$desktop_root=")
    # Match physical `PWD` when logical wrapper path traverses a symlink (e.g. macOS `/tmp`).
    if [ -n "${PWD:-}" ] && [ "$PWD" != "$desktop_root" ] && [ "$PWD" != "/" ] && [ "$desktop_root" -ef "$PWD" ]; then
      extra+=("--remap-path-prefix=$PWD=")
      pwd_alias=$PWD
    fi
  else
    desktop_root=
  fi
  if [ -n "${CARGO_TARGET_DIR:-}" ]; then
    case "$CARGO_TARGET_DIR" in
      /*)
        target_dir=$CARGO_TARGET_DIR
        while [ "${target_dir%/}" != "$target_dir" ] && [ "$target_dir" != "/" ]; do
          target_dir=${target_dir%/}
        done
        if [ "$target_dir" != "/" ] && [ "$target_dir" != "$desktop_root" ] && [ "$target_dir" != "$pwd_alias" ]; then
          extra+=("--remap-path-prefix=$target_dir=target")
        fi
        ;;
    esac
  fi
  cargo_home=${CARGO_HOME:-${HOME:+${HOME%/}/.cargo}}
  case "$cargo_home" in
    /*)
      while [ "${cargo_home%/}" != "$cargo_home" ] && [ "$cargo_home" != "/" ]; do
        cargo_home=${cargo_home%/}
      done
      if [ "$cargo_home" != "/" ]; then
        extra+=("--remap-path-prefix=$cargo_home=cargo")
        extra+=("--remap-path-prefix=$cargo_home/registry/src=registry")
        if [ -d "$cargo_home/registry/src" ]; then
          shopt -u failglob
          shopt -s nullglob
          for idx_dir in "$cargo_home/registry/src/"*/; do
            [ -d "$idx_dir" ] || continue
            extra+=("--remap-path-prefix=${idx_dir%/}=")
          done
        fi
        extra+=("--remap-path-prefix=$cargo_home/git/checkouts=git")
        # Strip only the active crate's `<repo>-<hash>/<rev>` via `CARGO_MANIFEST_DIR` so dev
        # machines with dozens of cached checkout revisions do not bloat every rustc argv.
        if [ -n "${CARGO_MANIFEST_DIR:-}" ]; then
          case "$CARGO_MANIFEST_DIR" in
            "$cargo_home/git/checkouts/"*/*)
              rel=${CARGO_MANIFEST_DIR#"$cargo_home/git/checkouts/"}
              repo_dir=${rel%%/*}
              rest=${rel#*/}
              rev_dir=${rest%%/*}
              if [ -n "$repo_dir" ] && [ -n "$rev_dir" ]; then
                h='[0-9a-f]'
                h4="$h$h$h$h"
                repo_name=${repo_dir%-$h4$h4$h4$h4}
                [ -n "$repo_name" ] || repo_name=$repo_dir
                # `rustc` splits `--remap-path-prefix` on the last `=`; fall back to `git` if the
                # destination repo name itself contains `=`.
                case "$repo_name" in
                  *=*) ;;
                  *) extra+=("--remap-path-prefix=$cargo_home/git/checkouts/$repo_dir/$rev_dir=$repo_name") ;;
                esac
              fi
              ;;
          esac
        fi
      fi
      ;;
  esac
fi
[ "${#extra[@]}" -gt 0 ] || exec "$rustc" ${1+"$@"}
# Prepend wrapper flags so `--` before input files never swallows them and any `--remap-path-prefix`
# inside a caller-supplied `@response` file still takes precedence (last-match-wins).
if [ "$needs_bootstrap" = 1 ]; then
  RUSTC_BOOTSTRAP=1 exec "$rustc" ${extra[@]+"${extra[@]}"} ${1+"$@"}
fi
exec "$rustc" ${extra[@]+"${extra[@]}"} ${1+"$@"}
