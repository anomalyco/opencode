#!/usr/bin/env bash
# Builds OpenCode (Rune).app (anomaly.opencode-rune by default) into OUT, ad-hoc signed, for the
# OpenCode (Rune) release and PR workflows. opencode-rune-sign-macos.sh signs it with the
# Developer ID afterwards. Local dev installs (anomaly.opencode-rune.dev) use
# apps/desktop/scripts/bundle.sh and are never touched here.
#
#   apps/desktop/scripts/build-app.sh OUT
#
# Environment:
#   OPENCODE_RUNE_VERSION        (stamped into apps/desktop/Cargo.toml first)
#   OPENCODE_RUNE_BUILD_CHANNEL  (compiled in; `opencode-desktop --version` prints both)
#   OPENCODE_RUNE_APP_NAME       (default: "OpenCode (Rune)")
#   OPENCODE_RUNE_BUNDLE_ID      (default: "anomaly.opencode-rune")
#   OPENCODE_RUNE_ICON           (default: "$ROOT/apps/desktop/assets/icon.icns")
#   OPENCODE_RUNE_URL_SCHEME     (default: "opencode-rune")
#   OPENCODE_RUNE_TARGET         (optional Cargo target triple, e.g. x86_64-apple-darwin)
#   OPENCODE_RUNE_PROFILE        (default: "release"; e.g. "release-thin" for faster dev CI; a pull request
#                                 from a branch with "thin-build" in its name builds release-thin)
#   OPENCODE_RUNE_SYMBOLS        (folder for opencode-desktop.dSYM.zip; default: $RUNNER_TEMP/macos, else OUT)
#   OPENCODE_RUNE_KEEP_SYMBOLS   (1 ships the exe with its symbol names and writes no dSYM)
#   OPENCODE_RUNE_BUNDLE_CLI     (0 skips bundling Contents/Resources/opencode-cli + opencode-cli.version from npm;
#                                 default 1, matching official Desktop)
#   OPENCODE_RUNE_LAYERS         (1 ships part of the app's code as a library in Contents/Frameworks beside a
#                                 smaller exe (apps/desktop/layers/layers.txt), so the first launch of a new
#                                 build waits for the largest file and not for all the code; so does a pull
#                                 request from a branch with "code-layers" in its name. 0 until the release's
#                                 signing step signs every Contents/Frameworks/*.dylib.)
#   OPENCODE_RUNE_COMPACT_UNWIND (0 keeps a DWARF unwind entry per function; see rustc-compact-unwind.sh)
#   OPENCODE_RUNE_LINK_ORDER     (0 links without apps/desktop/pgo/startup-order.txt; see link-order.sh)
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
set -euo pipefail
OUT=${1:?usage: build-app.sh OUT}
: "${OPENCODE_RUNE_VERSION:?Set OPENCODE_RUNE_VERSION}"
: "${OPENCODE_RUNE_BUILD_CHANNEL:?Set OPENCODE_RUNE_BUILD_CHANNEL}"
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
APP_NAME=${OPENCODE_RUNE_APP_NAME:-OpenCode (Rune)}
BUNDLE_ID=${OPENCODE_RUNE_BUNDLE_ID:-anomaly.opencode-rune}
ICON_PATH=${OPENCODE_RUNE_ICON:-$ROOT/apps/desktop/assets/icon.icns}
URL_SCHEME=${OPENCODE_RUNE_URL_SCHEME:-opencode-rune}
PROFILE=${OPENCODE_RUNE_PROFILE:-release}
# A pull request from a branch with "thin-build" in its name is built as the dev channel builds
# (release-thin), so a change can be sized and timed as that channel ships it.
case "${GITHUB_HEAD_REF:-}" in *thin-build*) PROFILE=release-thin ;; esac
# The fonts and sounds are files in the bundle, not bytes in the exe (apps/desktop/build.rs:
# cfg(bundle_assets); src/workspace/system/bundle.rs): macOS reads a new exe whole before its
# first run, and a file in Resources only when the app opens it.
export OPENCODE_RUNE_BUNDLE_ASSETS=1

case "$OPENCODE_RUNE_VERSION" in
  0.0.0-dev-[0-9]*) BUILD=${OPENCODE_RUNE_VERSION#0.0.0-dev-} ;;
  0.0.0-pr-[0-9]*-[0-9]*) BUILD=${OPENCODE_RUNE_VERSION##*-} ;;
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
keyed_profile="$ROOT/apps/desktop/pgo/$target_triple-$PROFILE.profdata"
legacy_profile="$ROOT/apps/desktop/pgo/$target_triple.profdata"
pgo_mode=off
profile_path=""
stamp_path=""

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

# Apple silicon: functions unwind by the linker's compact table instead of a DWARF entry each
# (rustc-compact-unwind.sh): the exe loses its __eh_frame, 9.5 MiB of a thin-LTO build. Measured
# and checked there (`--unwind-check` in smoke-app.sh); an Intel build keeps its entries.
# OPENCODE_RUNE_COMPACT_UNWIND=0 builds as before.
if [ "${OPENCODE_RUNE_COMPACT_UNWIND:-1}" = 1 ] && [ "$target_triple" = aarch64-apple-darwin ]; then
  export RUSTC_WRAPPER="$ROOT/apps/desktop/scripts/rustc-compact-unwind.sh"
fi

# Keep named `--target` identical across training, profiled use, and unprofiled off builds so
# Cargo produces matching crate/symbol hashes and BIN derives from the exact same target/profile.
use_named_target=0
if [ -n "${OPENCODE_RUNE_TARGET:-}" ] || [ "$LAYERS" = 1 ] || [ "$target_triple" = aarch64-apple-darwin ] || [ "$pgo_mode" != off ] || [ "$PGO_USE" != 1 ]; then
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
      total_fns="?"
      if [ -f "$stamp_path" ]; then
        stamp_commit=$(sed -n 's/^commit //p' "$stamp_path" | head -n 1 | cut -c1-12 || true)
        stamp_rune=$(sed -n 's/^rune //p' "$stamp_path" | head -n 1 | cut -c1-8 || true)
        total_fns=$(sed -n 's/^Total functions: *//p' "$stamp_path" | head -n 1 || true)
      fi
      profdata_tool=${LLVM_PROFDATA:-$(rustc --print sysroot)/lib/rustlib/$host_triple/bin/llvm-profdata}
      fn_src="stamp"
      if [ -x "$profdata_tool" ]; then
        llvm_fns=$("$profdata_tool" show "$profile_path" 2>/dev/null | sed -n 's/^Total functions: *//p' | head -n 1 || true)
        if [ -n "$llvm_fns" ]; then
          total_fns="$llvm_fns"
          fn_src="llvm-profdata"
        fi
      fi
      echo "profile-guided: mode=use target=$target_triple profile=$PROFILE file=$profile_path commit=${stamp_commit:-?} rune=${stamp_rune:-?} total_functions=${total_fns:-?}($fn_src)" >&2
      # rustc for a dependency may run in that dependency's directory, so profile_path is absolute.
      export "$target_flags_var=${!target_flags_var:+${!target_flags_var} }-Cprofile-use=$profile_path -Cllvm-args=-no-pgo-warn-mismatch"
    else
      echo "profile-guided: mode=off target=$target_triple profile=$PROFILE (${off_reason:-unprofiled})" >&2
    fi

    cargo_args=(build --profile "$PROFILE" --locked -p opencode-desktop --manifest-path "$ROOT/Cargo.toml")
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

mkdir -p "$OUT"
APP="$OUT/$APP_NAME.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/opencode-desktop"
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
  strip "$APP/Contents/MacOS/opencode-desktop" 2>&1 | grep -v 'will invalidate the code signature' >&2 || true
  [ "$(stat -f %z "$APP/Contents/MacOS/opencode-desktop")" -lt "$(stat -f %z "$BIN")" ] || {
    echo "strip left opencode-desktop as large as it was" >&2
    exit 1
  }
  echo "opencode-desktop: $(stat -f %z "$BIN") -> $(stat -f %z "$APP/Contents/MacOS/opencode-desktop") bytes without symbol names; they are in $SYMBOLS/opencode-desktop.dSYM.zip" >&2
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
  for file in "$APP/Contents/MacOS/opencode-desktop" "${libraries[@]/#/$APP/Contents/Frameworks/}"; do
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
  echo "code libraries: ${#libraries[@]} beside an exe of $(stat -f %z "$APP/Contents/MacOS/opencode-desktop") bytes" >&2
fi
cp "$ICON_PATH" "$APP/Contents/Resources/icon.icns"
if [ "${OPENCODE_RUNE_BUNDLE_CLI:-1}" != "0" ]; then
  cli_target=$([ "$target_triple" = "x86_64-apple-darwin" ] && echo darwin-x64 || echo darwin-arm64)
  bash "$ROOT/scripts/guardrails/run-js.sh" "$ROOT/scripts/fetch-cli.mjs" \
    --target "$cli_target" --dest "$APP/Contents/Resources" --channel "$OPENCODE_RUNE_BUILD_CHANNEL"
fi
cp -R "$ROOT/apps/desktop/assets/fonts" "$ROOT/apps/desktop/assets/sounds" "$APP/Contents/Resources/"
# Every language but English: the i18n crate's build wrote them beside the exe (crates/opencode-i18n/build.rs).
rm -rf "$APP/Contents/Resources/i18n"
cp -R "$(dirname "$BIN")/i18n" "$APP/Contents/Resources/i18n"
ls "$APP/Contents/Resources/i18n"/*.spans > /dev/null || { echo "no language files in $(dirname "$BIN")/i18n" >&2; exit 1; }
cp "$ROOT/LICENSE" "$APP/Contents/Resources/LICENSE"
cp "$ROOT/THIRD_PARTY_NOTICES.md" "$APP/Contents/Resources/THIRD_PARTY_NOTICES.md"

xml_escape() {
  printf '%s' "$1" | sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g'
}
ESC_NAME=$(xml_escape "$APP_NAME")
ESC_ID=$(xml_escape "$BUNDLE_ID")
ESC_SCHEME=$(xml_escape "$URL_SCHEME")

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>$ESC_NAME</string>
  <key>CFBundleDisplayName</key><string>$ESC_NAME</string>
  <key>CFBundleIdentifier</key><string>$ESC_ID</string>
  <key>CFBundleExecutable</key><string>opencode-desktop</string>
  <key>CFBundleIconFile</key><string>icon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$OPENCODE_RUNE_VERSION</string>
  <key>CFBundleVersion</key><string>$BUILD</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>CFBundleURLTypes</key><array><dict><key>CFBundleURLName</key><string>$ESC_ID</string><key>CFBundleURLSchemes</key><array><string>$ESC_SCHEME</string></array></dict></array>
  <key>NSMicrophoneUsageDescription</key><string>OpenCode (Rune) uses the microphone when you dictate prompts or join voice sessions.</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>NSHumanReadableCopyright</key><string>Copyright © $(date +%Y) OpenCode</string>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
  <key>NSDesktopFolderUsageDescription</key><string>OpenCode (Rune) uses files on your Desktop for projects you open and commands you run there.</string>
  <key>NSDocumentsFolderUsageDescription</key><string>OpenCode (Rune) uses files in your Documents folder for projects you open and commands you run there.</string>
  <key>NSDownloadsFolderUsageDescription</key><string>OpenCode (Rune) uses files in your Downloads folder for projects you open and commands you run there.</string>
  <key>NSNetworkVolumesUsageDescription</key><string>OpenCode (Rune) uses files on network volumes for projects you open and commands you run there.</string>
  <key>NSRemovableVolumesUsageDescription</key><string>OpenCode (Rune) uses files on removable volumes for projects you open and commands you run there.</string>
</dict></plist>
PLIST
plutil -lint "$APP/Contents/Info.plist" >/dev/null
codesign --force --sign - "$APP"
if [ "$LAYERS" = 1 ] && [ "$cross" = "0" ]; then
  # The packaged exe finds its libraries in the bundle (the check above ran it where cargo built it).
  if [ "$pgo_mode" = train ]; then
    smoke_raw=$(mktemp -d "${TMPDIR:-/tmp}/pgo-version.XXXXXX")
    pkg_ver=$(LLVM_PROFILE_FILE="$smoke_raw/version-%m-%p.profraw" "$APP/Contents/MacOS/opencode-desktop" --version)
    rm -rf "$smoke_raw"
  else
    pkg_ver=$("$APP/Contents/MacOS/opencode-desktop" --version)
  fi
  [ "$pkg_ver" = "opencode-rune $OPENCODE_RUNE_VERSION ($OPENCODE_RUNE_BUILD_CHANNEL)" ] || {
    echo "the packaged opencode-desktop does not run with its libraries in Contents/Frameworks" >&2
    exit 1
  }
fi
echo "$APP"
