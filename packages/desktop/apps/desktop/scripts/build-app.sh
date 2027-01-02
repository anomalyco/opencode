#!/usr/bin/env bash
# Builds OpenCode.app / OpenCode Dev.app into OUT, ad-hoc signed, for the desktop release and PR
# workflows. opencode-rune-sign-macos.sh signs it with the Developer ID afterwards. Local dev
# installs (ai.opencode.desktop.local) use apps/desktop/scripts/bundle.sh and are never touched here.
#
#   apps/desktop/scripts/build-app.sh OUT
#
# Environment:
#   OPENCODE_RUNE_VERSION        (stamped into apps/desktop/Cargo.toml first)
#   OPENCODE_RUNE_BUILD_CHANNEL  (compiled in; `opencode-desktop --version` prints both)
#   OPENCODE_RUNE_APP_NAME       (default: "OpenCode" on stable, "OpenCode Dev" on dev/other)
#   OPENCODE_RUNE_EXECUTABLE     (default: "OpenCode" on stable, "OpenCode Dev" on dev, "opencode-desktop" on other)
#   OPENCODE_RUNE_SQUIRREL_BRIDGE (1 bundles the minimal Squirrel.framework ShipIt relaunch shim for
#                                 Electron -> Rune cutover; default: 1 on stable/dev, 0 on beta/other)
#   OPENCODE_RUNE_LEGACY_MACOS_TRAMPOLINE (1 bundles a signed Mach-O exec trampoline at
#                                 Contents/MacOS/opencode-desktop when CFBundleExecutable differs so
#                                 live dev Rune builds such as 0.0.0-dev-1450 can stage and apply
#                                 in-place updates; default: 1 on dev, 0 on stable/beta/other)
#   OPENCODE_RUNE_BUNDLE_ID      (default: "ai.opencode.desktop" on stable, "ai.opencode.desktop.dev" on dev,
#                                 "ai.opencode.desktop.local" on other)
#   OPENCODE_RUNE_ICON           (default: "$ROOT/apps/desktop/assets/icon-prod/icon.icns" on stable, plus its
#                                 Liquid Glass icon.icon compiled to Assets.car when actool is there;
#                                 "$ROOT/apps/desktop/assets/icon-dev/icon.icns" on dev/other)
#   OPENCODE_RUNE_URL_SCHEME     (default: "opencode" on stable/dev; "opencode-local" on other)
#   OPENCODE_RUNE_TARGET         (optional Cargo target triple, e.g. x86_64-apple-darwin)
#   OPENCODE_RUNE_PROFILE        (default: "release"; e.g. "release-thin" for faster dev CI; a pull request
#                                 from a branch with "thin-build" in its name builds release-thin)
#   OPENCODE_RUNE_SYMBOLS        (folder for opencode-desktop.dSYM.zip; default: $RUNNER_TEMP/macos, else OUT)
#   OPENCODE_RUNE_KEEP_SYMBOLS   (1 ships the exe with its symbol names and writes no dSYM)
#   OPENCODE_RUNE_BUNDLE_CLI     (0 skips bundling Contents/Resources/opencode-cli + opencode-cli.version from npm;
#                                 default 1, matching official Desktop)
#   OPENCODE_OFFLINE_ENGINES_DIR (optional folder from scripts/offline-engines.mjs fetch; ships the browser and
#                                 Office engines in the bundle for machines without internet)
#   OPENCODE_RUNE_LAYERS         (1 ships part of the app's code as a library in Contents/Frameworks beside a
#                                 smaller exe (apps/desktop/layers/layers.txt), so the first launch of a new
#                                 build waits for the largest file and not for all the code; so does a pull
#                                 request from a branch with "code-layers" in its name. 0 until the release's
#                                 signing step signs every Contents/Frameworks/*.dylib.)
#   OPENCODE_RUNE_COMPACT_UNWIND (0 disables compact/sync unwind flags unless OPENCODE_RUNE_SYNC_UNWIND=1; see rustc-compact-unwind.sh)
#   OPENCODE_RUNE_SYNC_UNWIND    (0 disables -Zuse-sync-unwind=yes on macOS; defaults to OPENCODE_RUNE_COMPACT_UNWIND)
#   OPENCODE_RUNE_SHARE_GENERICS (0 disables -Zshare-generics=yes on non-fat-LTO units; see rustc-compact-unwind.sh)
#   OPENCODE_RUNE_LINK_ORDER     (0 links without apps/desktop/pgo/startup-order.txt; see link-order.sh)
#   OPENCODE_RUNE_EXPORT_ALL     (1 keeps all main-executable exports instead of __mh_execute_header; see link-order.sh)
#   OPENCODE_RUNE_PGO_TRAIN      (1 builds the instrumented training exe for the active target and profile;
#                                 so does a pull request from a branch with "order-train" in its name;
#                                 see apps/desktop/pgo/README.md)
#   OPENCODE_RUNE_PGO_USE        (0 or OPENCODE_NO_PGO=1 builds without apps/desktop/pgo's profile; so does
#                                 a pull request from a branch with "no-profile" in its name: what the
#                                 profile is worth is that build against the profiled one)
#   OPENCODE_RUNE_PGO_PROFILE    (optional path to a local candidate `.profdata` for A/B testing without
#                                 modifying apps/desktop/pgo/; paired with OPENCODE_RUNE_PGO_STAMP or
#                                 `<profile>.txt` beside it. Default lookup is keyed by
#                                 `apps/desktop/pgo/<triple>-<profile>.{profdata,txt}`, falling back to
#                                 legacy `<triple>.{profdata,txt}` only when PROFILE=release.)
#   OPENCODE_RUNE_STALE_PROFILE_OK (1 forces applying a checked-in profile even when its stamped Rune pin
#                                 mismatches Cargo.lock or is unverifiable, for A/B comparisons. By default,
#                                 an implicit checked-in profile with a mismatched or unverifiable Rune pin
#                                 warns and automatically falls back to mode=off; OPENCODE_RUNE_PGO_STAMP
#                                 alone does not bypass this guard.)
set -euo pipefail
OUT=${1:?usage: build-app.sh OUT}
: "${OPENCODE_RUNE_VERSION:?Set OPENCODE_RUNE_VERSION}"
: "${OPENCODE_RUNE_BUILD_CHANNEL:?Set OPENCODE_RUNE_BUILD_CHANNEL}"
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
# Match official OpenCode channel identities, executables, and icons (packages/desktop/src/main/identity.ts).
# Squirrel.Mac renames the installed bundle to <CFBundleExecutable>.app on update, so packaged stable/dev
# channels keep Electron's CFBundleExecutable ("OpenCode" / "OpenCode Dev") and ship a minimal
# Squirrel.framework ShipIt relaunch shim for the one-time Electron -> Rune cutover.
case "$OPENCODE_RUNE_BUILD_CHANNEL" in
  stable)
    PRODUCT_NAME=OpenCode
    DEFAULT_EXE_NAME=OpenCode
    DEFAULT_BUNDLE_ID=ai.opencode.desktop
    DEFAULT_URL_SCHEME=opencode
    ICON_DIR=$ROOT/apps/desktop/assets/icon-prod
    DEFAULT_SQUIRREL_BRIDGE=1
    DEFAULT_LEGACY_MACOS_TRAMPOLINE=0
    ;;
  dev)
    PRODUCT_NAME="OpenCode Dev"
    DEFAULT_EXE_NAME="OpenCode Dev"
    DEFAULT_BUNDLE_ID=ai.opencode.desktop.dev
    DEFAULT_URL_SCHEME=opencode
    ICON_DIR=$ROOT/apps/desktop/assets/icon-dev
    DEFAULT_SQUIRREL_BRIDGE=1
    DEFAULT_LEGACY_MACOS_TRAMPOLINE=1
    ;;
  beta)
    PRODUCT_NAME="OpenCode (Rune) Beta"
    DEFAULT_EXE_NAME=opencode-desktop
    DEFAULT_BUNDLE_ID=anomaly.opencode-rune.beta
    DEFAULT_URL_SCHEME=opencode-rune-beta
    ICON_DIR=$ROOT/apps/desktop/assets
    DEFAULT_SQUIRREL_BRIDGE=0
    DEFAULT_LEGACY_MACOS_TRAMPOLINE=0
    ;;
  *)
    PRODUCT_NAME="OpenCode Dev"
    DEFAULT_EXE_NAME=opencode-desktop
    DEFAULT_BUNDLE_ID=ai.opencode.desktop.local
    DEFAULT_URL_SCHEME=opencode-local
    ICON_DIR=$ROOT/apps/desktop/assets/icon-dev
    DEFAULT_SQUIRREL_BRIDGE=0
    DEFAULT_LEGACY_MACOS_TRAMPOLINE=0
    ;;
esac
DEFAULT_ICON=$ICON_DIR/icon.icns
APP_NAME=${OPENCODE_RUNE_APP_NAME:-$PRODUCT_NAME}
EXE_NAME=${OPENCODE_RUNE_EXECUTABLE:-$DEFAULT_EXE_NAME}
BUNDLE_ID=${OPENCODE_RUNE_BUNDLE_ID:-$DEFAULT_BUNDLE_ID}
ICON_PATH=${OPENCODE_RUNE_ICON:-$DEFAULT_ICON}
URL_SCHEME=${OPENCODE_RUNE_URL_SCHEME:-$DEFAULT_URL_SCHEME}
SQUIRREL_BRIDGE=${OPENCODE_RUNE_SQUIRREL_BRIDGE:-$DEFAULT_SQUIRREL_BRIDGE}
LEGACY_MACOS_TRAMPOLINE=${OPENCODE_RUNE_LEGACY_MACOS_TRAMPOLINE:-$DEFAULT_LEGACY_MACOS_TRAMPOLINE}
case "$EXE_NAME" in
  ""|*/*|*\"*|*\\*) echo "Invalid OPENCODE_RUNE_EXECUTABLE: '$EXE_NAME'" >&2; exit 1 ;;
esac
PROFILE=${OPENCODE_RUNE_PROFILE:-release}
# A pull request from a branch with "thin-build" in its name is built as the dev channel builds
# (release-thin), so a change can be sized and timed as that channel ships it.
case "${GITHUB_HEAD_REF:-}" in *thin-build*) PROFILE=release-thin ;; esac
# Fonts, sounds.pack, i18n/locales.pack, plugin catalogs/packs, themes.min.json, fixture.json, and plugin-types live in the bundle (apps/desktop/build.rs:
# cfg(bundle_assets); src/workspace/system/bundle.rs): macOS reads a new exe whole before its
# first run, and a file in Resources only when the app opens it.
: "${OPENCODE_RUNE_BUNDLE_ASSETS:=1}"
export OPENCODE_RUNE_BUNDLE_ASSETS

case "$OPENCODE_RUNE_VERSION" in
  0.0.0-dev-[0-9]*) BUILD=${OPENCODE_RUNE_VERSION#0.0.0-dev-} ;;
  0.0.0-pr-[0-9]*) BUILD=${OPENCODE_RUNE_VERSION##*-} ;;
  *) BUILD=$(printf '%s\n' "${OPENCODE_RUNE_VERSION%%-*}" | awk -F. '{ print ($1 * 10000) + ($2 * 100) + $3 }') ;;
esac

# Part of the app's code as a library beside a smaller exe (apps/desktop/layers/layers.txt says
# which crates). The office engines live in the standalone lazy-downloaded opencode-office-engine
# sidecar rather than in the app bundle.
LAYERS=${OPENCODE_RUNE_LAYERS:-0}
case "${GITHUB_HEAD_REF:-}" in *code-layers*) LAYERS=1 ;; esac
if [ "$LAYERS" = 1 ]; then
  export OPENCODE_RUNE_LAYERS=1
fi
# A training build records which functions run, how often and in which order (temporal
# instrumentation), for the active profile and the link order. It keeps its names.
TRAIN=${OPENCODE_RUNE_PGO_TRAIN:-0}
case "${GITHUB_HEAD_REF:-}" in *order-train*) TRAIN=1 ;; esac
[ "$TRAIN" != 1 ] || export OPENCODE_RUNE_KEEP_SYMBOLS=1

PGO_USE=${OPENCODE_RUNE_PGO_USE:-1}
off_reason=""
if [ "${OPENCODE_NO_PGO:-0}" = 1 ]; then
  PGO_USE=0
  off_reason="OPENCODE_NO_PGO=1"
elif [ "${OPENCODE_RUNE_PGO_USE:-1}" != 1 ]; then
  PGO_USE=0
  off_reason="OPENCODE_RUNE_PGO_USE=${OPENCODE_RUNE_PGO_USE}"
fi
case "${GITHUB_HEAD_REF:-}" in
  *no-profile*)
    PGO_USE=0
    off_reason="GITHUB_HEAD_REF matches no-profile"
    ;;
esac

PGO_PROFILE=${OPENCODE_RUNE_PGO_PROFILE:-}
PGO_STAMP=${OPENCODE_RUNE_PGO_STAMP:-}
if [ -n "$PGO_STAMP" ]; then
  case "$PGO_STAMP" in
    /*) ;;
    *) PGO_STAMP="$ROOT/$PGO_STAMP" ;;
  esac
  [ -f "$PGO_STAMP" ] || { echo "PGO stamp not found: $PGO_STAMP" >&2; exit 1; }
fi

if [ "$TRAIN" = 1 ] && [ "$PGO_USE" != 1 ]; then
  echo "Cannot combine PGO training (OPENCODE_RUNE_PGO_TRAIN=1) with PGO-off ($off_reason)" >&2
  exit 1
fi
if [ -n "$PGO_PROFILE" ] && [ "$TRAIN" = 1 ]; then
  echo "Cannot combine OPENCODE_RUNE_PGO_PROFILE with OPENCODE_RUNE_PGO_TRAIN=1" >&2
  exit 1
fi
if [ -n "$PGO_PROFILE" ] && [ "$PGO_USE" != 1 ]; then
  echo "Cannot combine OPENCODE_RUNE_PGO_PROFILE with PGO-off ($off_reason)" >&2
  exit 1
fi

host_triple=$(rustc -vV | sed -n 's/^host: //p')
target_triple=${OPENCODE_RUNE_TARGET:-$host_triple}
cross=0
[ "$target_triple" = "$host_triple" ] || cross=1

# Resolve PGO mode (`train` | `use` | `off`) keyed by `<triple>-<profile>.{profdata,txt}` so
# `release-thin` never consumes a fat `release` profile (whose mangled symbol hashes differ).
# When no thin counts exist, `release-thin` stays an unprofiled thin build.
is_sha40() {
  case "$1" in
    *[!0-9a-f]*|"") return 1 ;;
  esac
  [ "${#1}" -eq 40 ]
}

pgo_warn() {
  if [ "${GITHUB_ACTIONS:-}" = true ]; then
    echo "::warning::$1"
  fi
  echo "WARNING: $1" >&2
}

keyed_profile="$ROOT/apps/desktop/pgo/$target_triple-$PROFILE.profdata"
legacy_profile="$ROOT/apps/desktop/pgo/$target_triple.profdata"
PGO_STALE_OK=${OPENCODE_RUNE_STALE_PROFILE_OK:-0}
pgo_mode=off
pgo_explicit_profile=0
pgo_guard_fallback=0
pgo_warn_msg=""
pgo_age_note=""
profile_path=""
stamp_path=""
stamp_commit_full=""
stamp_rune_full=""
stamp_rune_display="?"
lock_rune_unique=""
lock_rune_display="?"
pin_status=""
pin_detail=""

if [ "$TRAIN" = 1 ]; then
  if [ "${OPENCODE_RUNE_PGO_TRAIN:-0}" = 1 ] || [ "$target_triple" = aarch64-apple-darwin ]; then
    pgo_mode=train
  else
    off_reason="branch order-train skips non-arm64 target $target_triple"
  fi
elif [ "$PGO_USE" != 1 ]; then
  pgo_mode=off
elif [ -n "$PGO_PROFILE" ]; then
  case "$PGO_PROFILE" in
    /*) profile_path="$PGO_PROFILE" ;;
    *) profile_path="$ROOT/$PGO_PROFILE" ;;
  esac
  [ -s "$profile_path" ] || { echo "Missing or empty candidate profile: $profile_path" >&2; exit 1; }
  stamp_path=${PGO_STAMP:-${profile_path%.profdata}.txt}
  pgo_explicit_profile=1
  pgo_mode=use
elif [ -s "$keyed_profile" ]; then
  profile_path="$keyed_profile"
  stamp_path=${PGO_STAMP:-${profile_path%.profdata}.txt}
  pgo_mode=use
elif [ "$PROFILE" = release ] && [ -s "$legacy_profile" ]; then
  profile_path="$legacy_profile"
  stamp_path=${PGO_STAMP:-${profile_path%.profdata}.txt}
  pgo_mode=use
elif [ "$target_triple" = aarch64-apple-darwin ] && [ "$PROFILE" = release ]; then
  echo "Missing release profile: $keyed_profile (or legacy $legacy_profile)" >&2
  exit 1
else
  off_reason="no profile for $target_triple-$PROFILE"
fi

# Orphan guard (Rune pin identity): compare full 40-char SHAs before printing the final mode or
# adding compiler flags. When the pinned anomalyco/rune rev changes, Rust's crate disambiguator
# hashes rename Rune and app symbols so an implicit checked-in profile becomes orphaned; fall back
# to mode=off unless explicitly overridden via OPENCODE_RUNE_PGO_PROFILE or
# OPENCODE_RUNE_STALE_PROFILE_OK=1. Commit age at matching pins warns only and keeps mode=use.
if [ "$pgo_mode" = use ]; then
  if [ -f "$stamp_path" ]; then
    stamp_commit_full=$(awk '/^commit[[:space:]]+/ { sub(/^commit[[:space:]]+/, ""); sub(/[[:space:]]+$/, ""); print; exit }' "$stamp_path" | tr -d '\r' | tr 'A-F' 'a-f')
    stamp_rune_full=$(awk '/^rune[[:space:]]+/ { sub(/^rune[[:space:]]+/, ""); sub(/[[:space:]]+$/, ""); print; exit }' "$stamp_path" | tr -d '\r' | tr 'A-F' 'a-f')
  fi
  stamp_rune_display=${stamp_rune_full:-?}

  lock_file="$ROOT/Cargo.lock"
  lock_runes=""
  lock_rune_count=0
  if [ -f "$lock_file" ]; then
    lock_runes=$(
      awk '
        {
          s = $0
          while (match(s, /anomalyco\/rune\?rev=[0-9a-fA-F]+/)) {
            tok = substr(s, RSTART, RLENGTH)
            sub(/^anomalyco\/rune\?rev=/, "", tok)
            print tolower(tok)
            s = substr(s, RSTART + RLENGTH)
          }
        }
      ' "$lock_file" | sort -u
    )
    if [ -n "$lock_runes" ]; then
      lock_rune_count=$(printf '%s\n' "$lock_runes" | wc -l | tr -d '[:space:]')
      lock_rune_display=$(printf '%s\n' "$lock_runes" | paste -sd ',' -)
      if [ "$lock_rune_count" -eq 1 ]; then
        lock_rune_unique="$lock_runes"
      fi
    fi
  fi

  stamp_rune_valid=0
  if is_sha40 "$stamp_rune_full"; then stamp_rune_valid=1; fi
  lock_rune_valid=0
  if [ "$lock_rune_count" -eq 1 ] && is_sha40 "$lock_rune_unique"; then lock_rune_valid=1; fi

  if [ "$stamp_rune_valid" = 1 ] && [ "$lock_rune_valid" = 1 ]; then
    if [ "$stamp_rune_full" = "$lock_rune_unique" ]; then
      pin_status=match
    else
      pin_status=mismatch
      pin_detail="stamp=$stamp_rune_full != Cargo.lock=$lock_rune_unique"
    fi
  else
    pin_status=unverifiable
    unverifiable_reasons=""
    if [ ! -f "$stamp_path" ]; then
      unverifiable_reasons="stamp missing at $stamp_path"
    elif [ "$stamp_rune_valid" != 1 ]; then
      unverifiable_reasons="stamp rune SHA missing or malformed ('$stamp_rune_full')"
    fi
    if [ ! -f "$lock_file" ]; then
      unverifiable_reasons="${unverifiable_reasons:+${unverifiable_reasons}; }Cargo.lock missing at $lock_file"
    elif [ "$lock_rune_count" -eq 0 ]; then
      unverifiable_reasons="${unverifiable_reasons:+${unverifiable_reasons}; }no anomalyco/rune pin in Cargo.lock"
    elif [ "$lock_rune_count" -gt 1 ]; then
      unverifiable_reasons="${unverifiable_reasons:+${unverifiable_reasons}; }multiple anomalyco/rune pins in Cargo.lock ($lock_rune_display)"
    elif [ "$lock_rune_valid" != 1 ]; then
      unverifiable_reasons="${unverifiable_reasons:+${unverifiable_reasons}; }malformed anomalyco/rune pin in Cargo.lock ('$lock_rune_unique')"
    fi
    pin_detail="$unverifiable_reasons"
  fi

  if [ "$pin_status" != match ] && [ "$pgo_explicit_profile" != 1 ] && [ "$PGO_STALE_OK" != 1 ]; then
    pgo_mode=off
    pgo_guard_fallback=1
    if [ "$pin_status" = mismatch ]; then
      off_reason="rune pin mismatch ($pin_detail)"
      pgo_warn_msg="PGO orphan guard: confirmed Rune pin mismatch for $profile_path ($pin_detail). Falling back to mode=off (skipping -Cprofile-use) to avoid shipping an orphaned profile. Refresh or re-key the profile (apps/desktop/pgo/README.md), or set OPENCODE_RUNE_STALE_PROFILE_OK=1 to force use."
    else
      off_reason="unverifiable rune pin ($pin_detail)"
      pgo_warn_msg="PGO orphan guard: unverifiable Rune pin identity for $profile_path ($pin_detail). Falling back to mode=off (skipping -Cprofile-use). Fix the stamp or Cargo.lock, or set OPENCODE_RUNE_STALE_PROFILE_OK=1 to force use."
    fi
  else
    since_commits=""
    age_desc=""
    if [ -n "$stamp_commit_full" ] && git -C "$ROOT" cat-file -e "${stamp_commit_full}^{commit}" 2>/dev/null; then
      if git -C "$ROOT" merge-base --is-ancestor "$stamp_commit_full" HEAD 2>/dev/null; then
        since_commits=$(git -C "$ROOT" rev-list --count "${stamp_commit_full}..HEAD" -- apps features crates Cargo.toml Cargo.lock ':(exclude)apps/desktop/pgo/**' 2>/dev/null | tr -d '\r[:space:]' || true)
        case "$since_commits" in
          ""|*[!0-9]*) since_commits="" ;;
        esac
        if [ -n "$since_commits" ]; then
          age_desc="$since_commits commits to the app since"
        else
          age_desc="its age unknown (git rev-list unavailable)"
        fi
      else
        age_desc="its age unknown (the training commit is not an ancestor of HEAD)"
      fi
    else
      age_desc="its age unknown (the training commit is not in this clone)"
    fi
    pgo_age_note=" ($age_desc)"

    if [ "$pin_status" != match ]; then
      if [ "$pgo_explicit_profile" = 1 ] && [ "$PGO_STALE_OK" = 1 ]; then
        override_by="OPENCODE_RUNE_PGO_PROFILE + OPENCODE_RUNE_STALE_PROFILE_OK=1"
      elif [ "$pgo_explicit_profile" = 1 ]; then
        override_by="OPENCODE_RUNE_PGO_PROFILE"
      else
        override_by="OPENCODE_RUNE_STALE_PROFILE_OK=1"
      fi
      if [ "$pin_status" = mismatch ]; then
        pgo_warn_msg="PGO orphan guard overridden ($override_by): applying $profile_path despite Rune pin mismatch ($pin_detail)."
      else
        pgo_warn_msg="PGO orphan guard overridden ($override_by): applying $profile_path despite unverifiable Rune pin ($pin_detail)."
      fi
    elif [ -z "$since_commits" ] || [ "$since_commits" -ge 20 ]; then
      pgo_warn_msg="PGO profile refresh recommended for $profile_path ($age_desc); Rune pin matches ($stamp_rune_full), so keeping mode=use (retrain with apps/desktop/scripts/pgo-train-macos.sh, apps/desktop/pgo/README.md)."
    fi
  fi
fi

# Wrap rustc for packaged macOS builds (rustc-compact-unwind.sh):
#   - All macOS targets: `-Zuse-sync-unwind=yes` (call-site unwind rows instead of per-instruction
#     async DWARF rows) and `-Zshare-generics=yes` on non-fat-LTO units.
#   - Apple silicon only: `-Cllvm-args=--emit-compact-unwind-non-canonical` for compact unwind
#     (__unwind_info) on Rust landing-pad frames (9.5 MiB saved on thin-LTO); Intel keeps DWARF for
#     non-canonical landing pads.
# Respect caller-supplied RUSTC_WRAPPER (including empty `RUSTC_WRAPPER=""`) and
# CARGO_BUILD_RUSTC_WRAPPER; opt out via OPENCODE_RUNE_COMPACT_UNWIND=0,
# OPENCODE_RUNE_SYNC_UNWIND=0, and/or OPENCODE_RUNE_SHARE_GENERICS=0.
if [ -z "${RUSTC_WRAPPER+x}" ] && [ -z "${CARGO_BUILD_RUSTC_WRAPPER+x}" ]; then
  compact_unwind=${OPENCODE_RUNE_COMPACT_UNWIND:-1}
  sync_unwind=${OPENCODE_RUNE_SYNC_UNWIND:-$compact_unwind}
  if [ "${OPENCODE_RUNE_SHARE_GENERICS:-1}" = 1 ] \
    || { [ "$compact_unwind" = 1 ] && [ "$target_triple" = aarch64-apple-darwin ]; } \
    || { [ "$sync_unwind" = 1 ] && { [ "$target_triple" = aarch64-apple-darwin ] || [ "$target_triple" = x86_64-apple-darwin ]; }; }; then
    export RUSTC_WRAPPER="$ROOT/apps/desktop/scripts/rustc-compact-unwind.sh"
  fi
fi

# Keep named `--target` identical across training, profiled use, and unprofiled off builds so
# Cargo produces matching crate/symbol hashes and BIN derives from the exact same target/profile.
use_named_target=0
if [ -n "${OPENCODE_RUNE_TARGET:-}" ] || [ "$LAYERS" = 1 ] || [ "$target_triple" = aarch64-apple-darwin ] || [ "$pgo_mode" != off ] || [ "$PGO_USE" != 1 ] || [ "$pgo_guard_fallback" = 1 ]; then
  use_named_target=1
fi

if [ "$use_named_target" = 1 ]; then
  BIN="${CARGO_TARGET_DIR:-$ROOT/target}/$target_triple/$PROFILE/opencode-desktop"
else
  BIN="${CARGO_TARGET_DIR:-$ROOT/target}/$PROFILE/opencode-desktop"
fi

if [ "${OPENCODE_RUNE_SKIP_CARGO_BUILD:-0}" != "1" ]; then
  target_env_prefix="CARGO_TARGET_$(printf '%s' "$target_triple" | tr 'a-z-' 'A-Z_')"
  target_flags_var="${target_env_prefix}_RUSTFLAGS"
  # The functions a launch runs go first in the exe, together (link-order.sh): a launch whose exe
  # is not in memory then reads far fewer pages. Cargo takes the linker per target triple.
  if [ "${OPENCODE_RUNE_LINK_ORDER:-1}" = 1 ] && [ "$pgo_mode" != train ]; then
    export OPENCODE_RUNE_ORDER_LIST="$ROOT/apps/desktop/pgo/startup-order.txt"
    export "${target_env_prefix}_LINKER=$ROOT/apps/desktop/scripts/link-order.sh"
    rm -f "$(dirname "$BIN")"/deps/opencode_desktop-*.link-order.txt
  fi
  # The code libraries are linked by the same script, with or without the order (link-order.sh).
  [ "$LAYERS" != 1 ] || export "${target_env_prefix}_LINKER=$ROOT/apps/desktop/scripts/link-order.sh"
  if [ "$LAYERS" = 1 ]; then
    # Rust's standard library goes into the lowest library, with the allocator (layers/base.rs). The
    # toolchain also has it as a library of its own, which a `dylib` crate links by preference, and
    # that one allocates from the system heap whatever the app says. A sysroot of links without
    # that one file leaves rustc the static one. It is given to the target's units only (the build
    # names its target), so build scripts and macros keep the toolchain's own.
    sysroot=$(rustc --print sysroot)
    shadow="${CARGO_TARGET_DIR:-$ROOT/target}/layers-sysroot"
    rm -rf "$shadow"
    mkdir -p "$shadow/lib/rustlib/$target_triple/lib"
    for entry in "$sysroot"/*; do [ "${entry##*/}" = lib ] || ln -s "$entry" "$shadow/"; done
    for entry in "$sysroot"/lib/*; do [ "${entry##*/}" = rustlib ] || ln -s "$entry" "$shadow/lib/"; done
    for entry in "$sysroot"/lib/rustlib/*; do [ "${entry##*/}" = "$target_triple" ] || ln -s "$entry" "$shadow/lib/rustlib/"; done
    for entry in "$sysroot/lib/rustlib/$target_triple"/*; do [ "${entry##*/}" = lib ] || ln -s "$entry" "$shadow/lib/rustlib/$target_triple/"; done
    for entry in "$sysroot/lib/rustlib/$target_triple/lib"/*; do
      case "${entry##*/}" in libstd-*.dylib) ;; *) ln -s "$entry" "$shadow/lib/rustlib/$target_triple/lib/" ;; esac
    done
    export "$target_flags_var=${!target_flags_var:+${!target_flags_var} }--sysroot $shadow"
    python3 "$ROOT/apps/desktop/scripts/layers.py" "$target_triple"
  fi

  (
    cd "$ROOT"
    if [ "$pgo_mode" = train ]; then
      echo "profile-guided: mode=train target=$target_triple profile=$PROFILE (set LLVM_PROFILE_FILE when you run it; not for distribution)" >&2
      export "$target_flags_var=${!target_flags_var:+${!target_flags_var} }-Cprofile-generate -Cllvm-args=-pgo-temporal-instrumentation"
    elif [ "$pgo_mode" = use ]; then
      case "$profile_path" in
        *[[:space:]]*) echo "PGO profile path cannot contain whitespace: $profile_path" >&2; exit 1 ;;
      esac
      stamp_commit="?"
      stamp_rune="?"
      lock_rune_short="$lock_rune_display"
      total_fns="?"
      if [ -n "$stamp_commit_full" ]; then
        stamp_commit=$(printf '%s' "$stamp_commit_full" | cut -c1-12)
      fi
      if [ -n "$stamp_rune_full" ]; then
        stamp_rune=$(printf '%s' "$stamp_rune_full" | cut -c1-8)
      fi
      if [ -n "$lock_rune_unique" ]; then
        lock_rune_short=$(printf '%s' "$lock_rune_unique" | cut -c1-8)
      fi
      if [ -f "$stamp_path" ]; then
        total_fns=$(sed -n 's/^Total functions: *//p' "$stamp_path" | head -n 1 | tr -d '\r' || true)
      fi
      profdata_tool=${LLVM_PROFDATA:-$(rustc --print sysroot)/lib/rustlib/$host_triple/bin/llvm-profdata}
      fn_src="stamp"
      if [ -x "$profdata_tool" ]; then
        llvm_fns=$("$profdata_tool" show "$profile_path" 2>/dev/null | sed -n 's/^Total functions: *//p' | head -n 1 | tr -d '\r' || true)
        if [ -n "$llvm_fns" ]; then
          total_fns="$llvm_fns"
          fn_src="llvm-profdata"
        fi
      fi
      echo "profile-guided: mode=use target=$target_triple profile=$PROFILE file=$profile_path commit=${stamp_commit:-?} rune=${stamp_rune:-?} rune_now=${lock_rune_short:-?} total_functions=${total_fns:-?}($fn_src)${pgo_age_note}" >&2
      [ -z "$pgo_warn_msg" ] || pgo_warn "$pgo_warn_msg"
      # rustc for a dependency may run in that dependency's directory, so profile_path is absolute.
      export "$target_flags_var=${!target_flags_var:+${!target_flags_var} }-Cprofile-use=$profile_path -Cllvm-args=-no-pgo-warn-mismatch"
    else
      [ -z "$pgo_warn_msg" ] || pgo_warn "$pgo_warn_msg"
      if [ "$pgo_guard_fallback" = 1 ]; then
        echo "profile-guided: mode=off target=$target_triple profile=$PROFILE file=$profile_path stamp_rune=$stamp_rune_display lock_rune=$lock_rune_display (${off_reason})" >&2
      else
        echo "profile-guided: mode=off target=$target_triple profile=$PROFILE (${off_reason:-unprofiled})" >&2
      fi
    fi

    # Omit the default `stories` feature (storybook UI) from shipped macOS builds while keeping
    # every other default feature enabled (`apps/desktop/Cargo.toml`).
    cargo_args=(build --profile "$PROFILE" --locked -p opencode-desktop --manifest-path "$ROOT/Cargo.toml" --no-default-features --features embed-plugins,knobs,office,perf-monitor)
    if [ "$use_named_target" = 1 ]; then
      cargo_args+=(--target "$target_triple")
    fi
    cargo "${cargo_args[@]}"
  )
fi

# Each code library again, exporting only the names another file takes (layers-exports.py): dyld
# walks every exported name and looks up every taken one at each launch.
if [ "$LAYERS" = 1 ] && [ "${OPENCODE_RUNE_SKIP_CARGO_BUILD:-0}" != "1" ]; then
  python3 "$ROOT/apps/desktop/scripts/layers-exports.py" "$(dirname "$BIN")" "$BIN"
fi

# What the link said about the order (nothing when cargo had no link to do).
cat "$(dirname "$BIN")"/deps/opencode_desktop-*.link-order.txt 2>/dev/null >&2 || true

case "$target_triple" in
  x86_64-apple-darwin) expected_arch=x86_64 ;;
  aarch64-apple-darwin) expected_arch=arm64 ;;
  *) expected_arch= ;;
esac
if [ -n "$expected_arch" ] && command -v lipo >/dev/null 2>&1; then
  actual_arch=$(lipo -archs "$BIN")
  [ "$actual_arch" = "$expected_arch" ] || {
    echo "opencode-desktop arch reported '$actual_arch', expected '$expected_arch'" >&2
    exit 1
  }
fi

if [ "$cross" = "0" ]; then
  EXPECTED_VER="opencode-rune $OPENCODE_RUNE_VERSION ($OPENCODE_RUNE_BUILD_CHANNEL)"
  if [ "$pgo_mode" = train ]; then
    smoke_raw=$(mktemp -d "${TMPDIR:-/tmp}/pgo-version.XXXXXX")
    ACTUAL_VER=$(LLVM_PROFILE_FILE="$smoke_raw/version-%m-%p.profraw" "$BIN" --version)
    rm -rf "$smoke_raw"
  else
    ACTUAL_VER=$("$BIN" --version)
  fi
  [ "$ACTUAL_VER" = "$EXPECTED_VER" ] || {
    echo "opencode-desktop --version reported '$ACTUAL_VER', expected '$EXPECTED_VER'" >&2
    exit 1
  }
fi

xml_escape() {
  printf '%s' "$1" | sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g'
}

mkdir -p "$OUT"
APP="$OUT/$APP_NAME.app"
APP_EXE="$APP/Contents/MacOS/$EXE_NAME"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP_EXE"
# The exe ships without its symbol names. macOS reads every byte of a new executable file before
# its first run (XProtect: 5.6-5.9 ms per MiB on an M4), and the names are 27.5 MiB of a 180 MiB
# thin-LTO exe and 9 MiB of a fat-LTO one. They go into a dSYM first (same UUID as the exe, so
# crash reports, `atos -o`, `sample`, lldb and strobe resolve against it), zipped into SYMBOLS:
# the CI job's artifact folder when it exists, else OUT. Unzip it beside an exe to profile it.
if [ "${OPENCODE_RUNE_KEEP_SYMBOLS:-0}" != "1" ]; then
  SYMBOLS=${OPENCODE_RUNE_SYMBOLS:-${RUNNER_TEMP:+$RUNNER_TEMP/macos}}
  [ -n "$SYMBOLS" ] && [ -d "$SYMBOLS" ] || SYMBOLS=$OUT
  rm -rf "$OUT/opencode-desktop.dSYM" "$SYMBOLS/opencode-desktop.dSYM.zip"
  dsymutil "$BIN" -o "$OUT/opencode-desktop.dSYM" 2>&1 | grep -v 'no debug symbols in executable' >&2 || true
  [ "$(dwarfdump --uuid "$OUT/opencode-desktop.dSYM" | awk '{ print $2 }')" = "$(dwarfdump --uuid "$BIN" | awk '{ print $2 }')" ] || {
    echo "opencode-desktop.dSYM does not carry the exe's UUID" >&2
    exit 1
  }
  /usr/bin/ditto -c -k --keepParent "$OUT/opencode-desktop.dSYM" "$SYMBOLS/opencode-desktop.dSYM.zip"
  rm -rf "$OUT/opencode-desktop.dSYM"
  strip "$APP_EXE" 2>&1 | grep -v 'will invalidate the code signature' >&2 || true
  [ "$(stat -f %z "$APP_EXE")" -lt "$(stat -f %z "$BIN")" ] || {
    echo "strip left $EXE_NAME as large as it was" >&2
    exit 1
  }
  echo "$EXE_NAME: $(stat -f %z "$BIN") -> $(stat -f %z "$APP_EXE") bytes without symbol names; they are in $SYMBOLS/opencode-desktop.dSYM.zip" >&2
fi
if [ "$LAYERS" = 1 ]; then
  mkdir -p "$APP/Contents/Frameworks"
  libraries=()
  for built in "$(dirname "$BIN")"/libopencode_layer_*.dylib; do
    [ -f "$built" ] || { echo "no code libraries beside $BIN" >&2; exit 1; }
    libraries+=("${built##*/}")
    cp "$built" "$APP/Contents/Frameworks/"
  done
  # Each file names the libraries it links where cargo built them: in the bundle they are in Frameworks.
  for file in "$APP_EXE" "${libraries[@]/#/$APP/Contents/Frameworks/}"; do
    for name in "${libraries[@]}"; do
      [ "${file##*/}" != "$name" ] || continue
      old=$(otool -L "$file" | awk -v n="/$name" 'NR > 1 && length($1) >= length(n) && substr($1, length($1) - length(n) + 1) == n && !found { found = $1 } END { if (found) print found }')
      [ -z "$old" ] || install_name_tool -change "$old" "@executable_path/../Frameworks/$name" "$file" 2>&1 | grep -v 'will invalidate the code signature' >&2 || true
    done
  done
  if [ "${OPENCODE_RUNE_KEEP_SYMBOLS:-0}" != "1" ]; then
    rm -rf "$OUT/opencode-desktop-libraries" "$SYMBOLS/opencode-desktop-libraries.dSYM.zip"
    mkdir -p "$OUT/opencode-desktop-libraries"
  fi
  for name in "${libraries[@]}"; do
    library="$APP/Contents/Frameworks/$name"
    install_name_tool -id "@executable_path/../Frameworks/$name" "$library" 2>&1 | grep -v 'will invalidate the code signature' >&2 || true
    if [ "${OPENCODE_RUNE_KEEP_SYMBOLS:-0}" != "1" ]; then
      # The names the other files bind to stay; the local ones go into a dSYM, as the exe's do.
      dsymutil "$(dirname "$BIN")/$name" -o "$OUT/opencode-desktop-libraries/$name.dSYM" 2>&1 | grep -v 'no debug symbols in executable' >&2 || true
      strip -x "$library" 2>&1 | grep -v 'will invalidate the code signature' >&2 || true
    fi
    codesign --force --sign - "$library"
    echo "code library: $(stat -f %z "$library") bytes in Contents/Frameworks/$name" >&2
  done
  if [ "${OPENCODE_RUNE_KEEP_SYMBOLS:-0}" != "1" ]; then
    /usr/bin/ditto -c -k --keepParent "$OUT/opencode-desktop-libraries" "$SYMBOLS/opencode-desktop-libraries.dSYM.zip"
    rm -rf "$OUT/opencode-desktop-libraries"
  fi
  echo "code libraries: ${#libraries[@]} beside an exe of $(stat -f %z "$APP_EXE") bytes" >&2
fi
if [ "$SQUIRREL_BRIDGE" = 1 ]; then
  [ -n "$expected_arch" ] || {
    echo "Squirrel.framework bridge requires a macOS target triple, got '$target_triple'" >&2
    exit 1
  }
  shim_src="$ROOT/apps/desktop/scripts/squirrel-shipit-shim.c"
  [ -f "$shim_src" ] || { echo "missing $shim_src" >&2; exit 1; }
  fw="$APP/Contents/Frameworks/Squirrel.framework"
  fw_ver="$fw/Versions/A"
  mkdir -p "$fw_ver/Resources"
  "${CC:-clang}" -arch "$expected_arch" -mmacosx-version-min=12.0 -O2 -Wall -Wextra -Wwrite-strings -Werror \
    -dynamiclib -Wl,-dead_strip \
    -install_name "@rpath/Squirrel.framework/Versions/A/Squirrel" \
    -current_version 1.0.0 -compatibility_version 1.0.0 \
    -DSQUIRREL_FRAMEWORK_STUB \
    "$shim_src" -o "$fw_ver/Squirrel"
  "${CC:-clang}" -arch "$expected_arch" -mmacosx-version-min=12.0 -O2 -Wall -Wextra -Wwrite-strings -Werror \
    -Wl,-dead_strip \
    "$shim_src" -o "$fw_ver/Resources/ShipIt"
  if [ "${OPENCODE_RUNE_KEEP_SYMBOLS:-0}" != "1" ]; then
    strip -x "$fw_ver/Squirrel" 2>&1 | grep -v 'will invalidate the code signature' >&2 || true
    strip "$fw_ver/Resources/ShipIt" 2>&1 | grep -v 'will invalidate the code signature' >&2 || true
  fi
  chmod 0755 "$fw_ver/Squirrel" "$fw_ver/Resources/ShipIt"
  if command -v lipo >/dev/null 2>&1; then
    for mach in "$fw_ver/Squirrel" "$fw_ver/Resources/ShipIt"; do
      mach_arch=$(lipo -archs "$mach")
      [ "$mach_arch" = "$expected_arch" ] || {
        echo "$mach arch reported '$mach_arch', expected '$expected_arch'" >&2
        exit 1
      }
    done
  fi
  ESC_FW_ID=$(xml_escape "$BUNDLE_ID.squirrel-bridge")
  cat > "$fw_ver/Resources/Info.plist" <<FW_PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>Squirrel</string>
  <key>CFBundleDisplayName</key><string>Squirrel</string>
  <key>CFBundleIdentifier</key><string>$ESC_FW_ID</string>
  <key>CFBundleExecutable</key><string>Squirrel</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundlePackageType</key><string>FMWK</string>
  <key>CFBundleShortVersionString</key><string>1.0</string>
  <key>CFBundleSupportedPlatforms</key><array><string>MacOSX</string></array>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
</dict></plist>
FW_PLIST
  plutil -lint "$fw_ver/Resources/Info.plist" >/dev/null
  ln -s A "$fw/Versions/Current"
  ln -s Versions/Current/Resources "$fw/Resources"
  ln -s Versions/Current/Squirrel "$fw/Squirrel"
  codesign --force --sign - "$fw_ver/Resources/ShipIt"
  codesign --force --sign - "$fw"
fi
if [ "$LEGACY_MACOS_TRAMPOLINE" = 1 ] && [ "$EXE_NAME" != opencode-desktop ]; then
  [ -n "$expected_arch" ] || {
    echo "Legacy opencode-desktop trampoline requires a macOS target triple, got '$target_triple'" >&2
    exit 1
  }
  shim_src="$ROOT/apps/desktop/scripts/squirrel-shipit-shim.c"
  [ -f "$shim_src" ] || { echo "missing $shim_src" >&2; exit 1; }
  legacy_exe="$APP/Contents/MacOS/opencode-desktop"
  "${CC:-clang}" -arch "$expected_arch" -mmacosx-version-min=12.0 -O2 -Wall -Wextra -Wwrite-strings -Werror \
    -Wl,-dead_strip \
    -DLEGACY_MACOS_EXE_TRAMPOLINE \
    "-DOPENCODE_LEGACY_TRAMPOLINE_TARGET=\"$EXE_NAME\"" \
    "$shim_src" -o "$legacy_exe"
  if [ "${OPENCODE_RUNE_KEEP_SYMBOLS:-0}" != "1" ]; then
    strip "$legacy_exe" 2>&1 | grep -v 'will invalidate the code signature' >&2 || true
  fi
  chmod 0755 "$legacy_exe"
  if command -v lipo >/dev/null 2>&1; then
    legacy_arch=$(lipo -archs "$legacy_exe")
    [ "$legacy_arch" = "$expected_arch" ] || {
      echo "$legacy_exe arch reported '$legacy_arch', expected '$expected_arch'" >&2
      exit 1
    }
  fi
  codesign --force --sign - "$legacy_exe"
fi
cp "$ICON_PATH" "$APP/Contents/Resources/icon.icns"
# The stable app's Liquid Glass icon (macOS 26): Icon Composer's icon.icon compiled to Assets.car, which
# CFBundleIconName names. Without actool, or when it fails, the app keeps the icon.icns above.
ICON_NAME_ENTRY=""
ACTOOL=""
if command -v actool >/dev/null 2>&1; then ACTOOL=actool; elif xcrun --find actool >/dev/null 2>&1; then ACTOOL="xcrun actool"; fi
if [ -n "$ICON_DIR" ] && [ -z "${OPENCODE_RUNE_ICON:-}" ] && [ -d "$ICON_DIR/icon.icon" ] && [ -n "$ACTOOL" ]; then
  icon_build=$(mktemp -d "${TMPDIR:-/tmp}/opencode-icon.XXXXXX")
  if $ACTOOL "$ICON_DIR/icon.icon" --compile "$icon_build" --platform macosx --minimum-deployment-target 13.0 \
      --app-icon icon --include-all-app-icons --output-format human-readable-text \
      --output-partial-info-plist "$icon_build/partial.plist" > "$icon_build/actool.log" 2>&1 && [ -s "$icon_build/Assets.car" ]; then
    cp "$icon_build/Assets.car" "$APP/Contents/Resources/Assets.car"
    ICON_NAME_ENTRY="<key>CFBundleIconName</key><string>icon</string>"
  else
    echo "actool could not compile $ICON_DIR/icon.icon; the app keeps icon.icns" >&2
    cat "$icon_build/actool.log" >&2 || true
  fi
  rm -rf "$icon_build"
fi
p2p_arch=$([ "$target_triple" = "x86_64-apple-darwin" ] && echo x64 || echo arm64)
p2p_src=""
for cand in \
  "${OPENCODE_P2P_LIB:-}" \
  "$ROOT/../../node_modules/@anomaly/p2p-darwin-$p2p_arch/libblood_p2p.dylib" \
  "$ROOT/../../packages/core/node_modules/@anomaly/p2p-darwin-$p2p_arch/libblood_p2p.dylib" \
  "$ROOT/../../node_modules/.bun/node_modules/@anomaly/p2p-darwin-$p2p_arch/libblood_p2p.dylib" \
  "$ROOT/../../node_modules/.bun/@anomaly+p2p-darwin-$p2p_arch@"*/"node_modules/@anomaly/p2p-darwin-$p2p_arch/libblood_p2p.dylib"; do
  if [ -n "$cand" ] && [ -f "$cand" ]; then
    p2p_src="$cand"
    break
  fi
done
if [ -n "$p2p_src" ]; then
  p2p_dst="$APP/Contents/MacOS/libblood_p2p.dylib"
  cp "$p2p_src" "$p2p_dst"
  chmod 0755 "$p2p_dst"
  if command -v lipo >/dev/null 2>&1 && [ -n "${expected_arch:-}" ]; then
    p2p_lipo=$(lipo -archs "$p2p_dst")
    [ "$p2p_lipo" = "$expected_arch" ] || {
      echo "libblood_p2p.dylib arch reported '$p2p_lipo', expected '$expected_arch'" >&2
      exit 1
    }
  fi
  codesign --force --sign - "$p2p_dst"
elif [ "${OPENCODE_REQUIRE_P2P_LIB:-0}" = "1" ] || [ "${CI:-}" = "true" ]; then
  echo "build-app: libblood_p2p.dylib not found for darwin-$p2p_arch" >&2
  exit 1
else
  echo "build-app: libblood_p2p.dylib not found for darwin-$p2p_arch; skipping" >&2
fi
if [ -n "${OPENCODE_LINK_BIN:-}" ] && [ -f "$OPENCODE_LINK_BIN" ]; then
  link_dst="$APP/Contents/MacOS/opencode-link"
  cp "$OPENCODE_LINK_BIN" "$link_dst"
  chmod 0755 "$link_dst"
  if command -v lipo >/dev/null 2>&1 && [ -n "${expected_arch:-}" ]; then
    link_lipo=$(lipo -archs "$link_dst")
    [ "$link_lipo" = "$expected_arch" ] || {
      echo "opencode-link arch reported '$link_lipo', expected '$expected_arch'" >&2
      exit 1
    }
  fi
  codesign --force --sign - "$link_dst"
elif [ "${OPENCODE_REQUIRE_LINK_BIN:-0}" = "1" ]; then
  echo "build-app: opencode-link not found for darwin-$p2p_arch (OPENCODE_LINK_BIN='${OPENCODE_LINK_BIN:-}')" >&2
  exit 1
else
  echo "build-app: opencode-link not set for darwin-$p2p_arch; skipping" >&2
fi
if [ "${OPENCODE_RUNE_BUNDLE_CLI:-1}" != "0" ]; then
  cli_target=$([ "$target_triple" = "x86_64-apple-darwin" ] && echo darwin-x64 || echo darwin-arm64)
  bash "$ROOT/scripts/guardrails/run-js.sh" "$ROOT/scripts/fetch-cli.mjs" \
    --target "$cli_target" --dest "$APP/Contents/Resources" --channel "$OPENCODE_RUNE_BUILD_CHANNEL"
fi
cp -R "$ROOT/apps/desktop/assets/fonts" "$APP/Contents/Resources/"
if [ "${OPENCODE_RUNE_BUNDLE_ASSETS:-1}" = 1 ] || [ "${OPENCODE_RUNE_BUNDLE_I18N:-0}" = 1 ]; then
  # Pack non-English locales beside the exe into one raw-DEFLATE archive (crates/opencode-i18n/src/bundle.rs).
  python3 "$ROOT/apps/desktop/scripts/stage-i18n-pack.py" "$(dirname "$BIN")/i18n" "$APP/Contents/Resources/i18n/locales.pack"
fi
if [ "${OPENCODE_RUNE_BUNDLE_ASSETS:-1}" = 1 ]; then
  # Built-in plugin message catalogs (apps/desktop/embed_plugins.rs; English stays embedded as fallback).
  rm -rf "$APP/Contents/Resources/plugin-catalogs"
  cp -R "$(dirname "$BIN")/plugin-catalogs" "$APP/Contents/Resources/plugin-catalogs"
  found=0
  for f in "$APP/Contents/Resources/plugin-catalogs"/*.bin; do
    [ -f "$f" ] && { found=1; break; }
  done
  [ "$found" -eq 1 ] || { echo "no plugin catalogs in $(dirname "$BIN")/plugin-catalogs" >&2; exit 1; }
  # Built-in plugin bytecode packs (apps/desktop/web_plugins.rs; verified against index.json).
  rm -rf "$APP/Contents/Resources/plugin-packs"
  python3 "$ROOT/apps/desktop/scripts/stage-plugin-packs.py" "$(dirname "$BIN")/plugin-packs" "$APP/Contents/Resources/plugin-packs"
  # Staged bundle artifacts beside the exe: minified theme catalog (oc-2 embedded) and LPC-12 sounds.pack.
  for f in themes.min.json sounds.pack; do
    [ -s "$(dirname "$BIN")/$f" ] || { echo "missing or empty $f in $(dirname "$BIN")" >&2; exit 1; }
    cp "$(dirname "$BIN")/$f" "$APP/Contents/Resources/$f"
  done
  cp "$ROOT/apps/desktop/assets/fixture.json" "$APP/Contents/Resources/fixture.json"
  [ -s "$APP/Contents/Resources/fixture.json" ] || { echo "missing fixture.json" >&2; exit 1; }
  mkdir -p "$APP/Contents/Resources/plugin-types/types"
  for f in tsconfig.json opencode.d.ts plugin.schema.json types/ui.d.ts types/plugin.d.ts; do
    cp "$ROOT/plugins/$f" "$APP/Contents/Resources/plugin-types/$f"
    [ -s "$APP/Contents/Resources/plugin-types/$f" ] || { echo "missing plugin-types/$f" >&2; exit 1; }
  done
fi
# Optional offline package: the browser and Office engines, which the app installs from without
# internet. Copied before signing, so the bundle's seal covers them.
if [ -n "${OPENCODE_OFFLINE_ENGINES_DIR:-}" ]; then
  offline_target=$([ "$target_triple" = "x86_64-apple-darwin" ] && echo macos-x64 || echo macos-arm64)
  bash "$ROOT/scripts/guardrails/run-js.sh" "$ROOT/scripts/offline-engines.mjs" stage \
    --target "$offline_target" --from "$OPENCODE_OFFLINE_ENGINES_DIR" --dest "$APP/Contents/Resources/offline-engines"
fi
cp "$ROOT/LICENSE" "$APP/Contents/Resources/LICENSE"
cp "$ROOT/THIRD_PARTY_NOTICES.md" "$APP/Contents/Resources/THIRD_PARTY_NOTICES.md"

ESC_NAME=$(xml_escape "$APP_NAME")
ESC_PRODUCT=$(xml_escape "$PRODUCT_NAME")
ESC_EXE=$(xml_escape "$EXE_NAME")
ESC_ID=$(xml_escape "$BUNDLE_ID")
ESC_SCHEME=$(xml_escape "$URL_SCHEME")

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>$ESC_NAME</string>
  <key>CFBundleDisplayName</key><string>$ESC_NAME</string>
  <key>CFBundleIdentifier</key><string>$ESC_ID</string>
  <key>CFBundleExecutable</key><string>$ESC_EXE</string>
  <key>CFBundleIconFile</key><string>icon</string>$ICON_NAME_ENTRY
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$OPENCODE_RUNE_VERSION</string>
  <key>CFBundleVersion</key><string>$BUILD</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>CFBundleURLTypes</key><array><dict><key>CFBundleURLName</key><string>$ESC_ID</string><key>CFBundleURLSchemes</key><array><string>$ESC_SCHEME</string></array></dict></array>
  <key>NSLocalNetworkUsageDescription</key><string>$ESC_PRODUCT connects to devices on your local network for SSH servers you add, commands you run in its terminals, and sites you open in the browser pane.</string>
  <key>NSMicrophoneUsageDescription</key><string>$ESC_PRODUCT uses the microphone when you dictate prompts or join voice sessions.</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>NSHumanReadableCopyright</key><string>Copyright © $(date +%Y) OpenCode</string>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
  <key>NSDesktopFolderUsageDescription</key><string>$ESC_PRODUCT uses files on your Desktop for projects you open and commands you run there.</string>
  <key>NSDocumentsFolderUsageDescription</key><string>$ESC_PRODUCT uses files in your Documents folder for projects you open and commands you run there.</string>
  <key>NSDownloadsFolderUsageDescription</key><string>$ESC_PRODUCT uses files in your Downloads folder for projects you open and commands you run there.</string>
  <key>NSNetworkVolumesUsageDescription</key><string>$ESC_PRODUCT uses files on network volumes for projects you open and commands you run there.</string>
  <key>NSRemovableVolumesUsageDescription</key><string>$ESC_PRODUCT uses files on removable volumes for projects you open and commands you run there.</string>
</dict></plist>
PLIST
plutil -lint "$APP/Contents/Info.plist" >/dev/null
codesign --force --sign - "$APP"
codesign --verify --deep --strict "$APP"
if [ "$LAYERS" = 1 ] && [ "$cross" = "0" ]; then
  # The packaged exe finds its libraries in the bundle (the check above ran it where cargo built it).
  if [ "$pgo_mode" = train ]; then
    smoke_raw=$(mktemp -d "${TMPDIR:-/tmp}/pgo-version.XXXXXX")
    pkg_ver=$(LLVM_PROFILE_FILE="$smoke_raw/version-%m-%p.profraw" "$APP_EXE" --version)
    rm -rf "$smoke_raw"
  else
    pkg_ver=$("$APP_EXE" --version)
  fi
  [ "$pkg_ver" = "opencode-rune $OPENCODE_RUNE_VERSION ($OPENCODE_RUNE_BUILD_CHANNEL)" ] || {
    echo "the packaged $EXE_NAME does not run with its libraries in Contents/Frameworks" >&2
    exit 1
  }
fi
echo "$APP"
