#!/usr/bin/env bash
# rustc for the packaged macOS build (build-app.sh sets RUSTC_WRAPPER to this): every crate is
# compiled so that its functions unwind by the linker's compact table (__unwind_info), not by a
# DWARF entry each in __eh_frame.
#
# Without it 79 % of the exe's functions (47,212 of 59,537 in a fat-LTO build, 125,183 of 145,052
# in a thin one) carry a DWARF entry: 3.7 MiB and 9.2 MiB of the exe, which macOS reads before a
# first run like every other byte. Two defaults cause it, and each flag below lifts one:
#   -Zuse-sync-unwind=yes   rustc asks for unwind rows at every instruction ("async"), epilogues
#                           included, which the compact form cannot say. Rows at calls are what a
#                           panic needs; clang builds arm64 macOS code this way.
#   -Cllvm-args=--emit-compact-unwind-non-canonical
#                           LLVM keeps the compact form from functions whose landing pads use a
#                           personality other than C++'s or Objective-C's, so from every Rust
#                           function with a destructor on its stack. The linker takes up to three
#                           personalities; the exe has two.
# Panics still unwind and are caught (catch_unwind, a thread's join); crash reports and samplers
# walk frame pointers and the compact table.
#
# Also enables `-Zshare-generics=yes` on non-fat-LTO units so downstream crates reuse upstream
# monomorphizations instead of emitting duplicate copies when `incremental = false` (such as
# `release-quick`, `release-thin`, `perf`, and external deps). Opt out via
# `OPENCODE_RUNE_SHARE_GENERICS=0` (and `OPENCODE_RUNE_COMPACT_UNWIND=0` for the unwind flags).
#
# -Z needs RUSTC_BOOTSTRAP. It is set for cargo's own compile units only (they carry
# `-C metadata=`), never for the probes build scripts run to find out whether the compiler is a
# nightly: those must keep answering "stable", or crates switch to unstable code paths.
rustc=$1
shift
unit=0
fat_lto=0
has_share_generics=0
target=
previous=
for arg in "$@"; do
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
[ "$unit" = 1 ] || exec "$rustc" "$@"
extra=()
if [ "${OPENCODE_RUNE_COMPACT_UNWIND:-1}" = 1 ]; then
  is_darwin_arm64=0
  case "$target" in
    aarch64-apple-darwin) is_darwin_arm64=1 ;;
    "")
      case "$(uname -sm)" in
        "Darwin arm64") is_darwin_arm64=1 ;;
      esac
      ;;
  esac
  if [ "$is_darwin_arm64" = 1 ]; then
    extra+=(-Zuse-sync-unwind=yes -Cllvm-args=--emit-compact-unwind-non-canonical)
  fi
fi
if [ "${OPENCODE_RUNE_SHARE_GENERICS:-1}" = 1 ] && [ "$fat_lto" = 0 ] && [ "$has_share_generics" = 0 ]; then
  extra+=(-Zshare-generics=yes)
fi
[ "${#extra[@]}" -gt 0 ] || exec "$rustc" "$@"
RUSTC_BOOTSTRAP=1 exec "$rustc" "$@" "${extra[@]}"
