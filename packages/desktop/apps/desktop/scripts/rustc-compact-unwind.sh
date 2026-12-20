#!/usr/bin/env bash
# rustc wrapper for packaged macOS builds (build-app.sh sets RUSTC_WRAPPER to this): trims DWARF
# unwind tables (__eh_frame) in favor of the linker's compact table (__unwind_info) and enables
# cross-crate generic sharing on non-fat-LTO units.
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
# Opt-outs:
#   OPENCODE_RUNE_SHARE_GENERICS=0  disable `-Zshare-generics=yes`
#   OPENCODE_RUNE_COMPACT_UNWIND=0  disable both unwind flags (unless OPENCODE_RUNE_SYNC_UNWIND=1)
#   OPENCODE_RUNE_SYNC_UNWIND=0     disable `-Zuse-sync-unwind=yes` (defaults to COMPACT_UNWIND)
#
# -Z needs RUSTC_BOOTSTRAP. It is set for cargo's own compile units only (they carry
# `-C metadata=`) and only when a `-Z` flag is appended, never for the probes build scripts run to
# find out whether the compiler is a nightly: those must keep answering "stable", or crates switch
# to unstable code paths.
set -euo pipefail
rustc=$1
shift
unit=0
fat_lto=0
has_share_generics=0
target=
previous=
for arg in ${1+"$@"}; do
  case "$previous $arg" in
    "-C metadata="*) unit=1 ;;
    "-C lto" | "-C lto=fat" | "-C lto=yes" | "-C lto=y" | "-C lto=true" | "-C lto=on") fat_lto=1 ;;
    "-C lto="*) fat_lto=0 ;;
    "-Z share-generics" | "-Z share-generics="*) has_share_generics=1 ;;
  esac
  if [ "$previous" = --target ]; then
    target=$arg
  fi
  case "$arg" in
    -Cmetadata=*) unit=1 ;;
    -Clto | -Clto=fat | -Clto=yes | -Clto=y | -Clto=true | -Clto=on) fat_lto=1 ;;
    -Clto=*) fat_lto=0 ;;
    -Zshare-generics | -Zshare-generics=*) has_share_generics=1 ;;
    --target=*) target=${arg#--target=} ;;
  esac
  if [ "$previous" = -C ] || [ "$previous" = -Z ] || [ "$previous" = --target ]; then
    previous=
  else
    previous=$arg
  fi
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
[ "${#extra[@]}" -gt 0 ] || exec "$rustc" ${1+"$@"}
if [ "$needs_bootstrap" = 1 ]; then
  RUSTC_BOOTSTRAP=1 exec "$rustc" ${1+"$@"} ${extra[@]+"${extra[@]}"}
fi
exec "$rustc" ${1+"$@"} ${extra[@]+"${extra[@]}"}
