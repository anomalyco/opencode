#!/usr/bin/env bash
# Trains a macOS profile (`apps/desktop/pgo/<triple>-<profile>.{profdata,txt}`) and optionally
# the link order (`apps/desktop/pgo/startup-order.txt`) on a Mac, from an instrumented training
# `.app` built with the matching target and Cargo profile (`OPENCODE_RUNE_PROFILE`, e.g.
# `release-thin` or `release`). No build on the Mac; about four minutes.
#
#   OPENCODE_RUNE_PROFILE=release-thin apps/desktop/scripts/pgo-train-macos.sh <the training .app> [<server URL>]
#
# The app is built with `OPENCODE_RUNE_PGO_TRAIN=1` (or the PR artifact of a draft pull request
# from a branch with "order-train" in its name, plus "thin-build" for `release-thin`), unzipped.
# Run this from a checkout of that commit: the fixture and the input scripts are read from this
# tree, and the stamp names its commit. Never install that build.
#
# Environment:
#   OPENCODE_RUNE_PROFILE             Cargo profile of the training app (default: "release"; set
#                                     "release-thin" to train the dev channel's thin-LTO build)
#   OPENCODE_RUNE_TARGET              optional target triple (default: detected from the exe via lipo)
#   OPENCODE_RUNE_PGO_OUT             optional output stem (without .profdata) to stage a candidate
#                                     profile outside apps/desktop/pgo/ for A/B comparison
#   OPENCODE_RUNE_UPDATE_ORDER        1 updates apps/desktop/pgo/startup-order.txt (default: 1 when
#                                     writing into apps/desktop/pgo/, 0 when OPENCODE_RUNE_PGO_OUT is set)
#   OPENCODE_RUNE_PGO_COVERAGE_REPORT optional JSON path for scripts/pgo-rekey.mjs coverage diagnostics
#   OPENCODE_RUNE_TRAIN_LAUNCH        optional launcher replacing `open`:
#                                       <command> <app> <K=V> ... -- <app arguments>
#   OPENCODE_RUNE_TRAIN_RAW           keeps the raw .profraw files in this folder (default: temp dir)
#   LLVM_PROFDATA                     explicit llvm-profdata path (must match rustc's LLVM; Xcode's cannot read raw profiles)
#
# What it runs, each part a process of its own in a scratch root (your own profile, settings and
# saved windows are not read or written):
#   with a window (5 processes):
#     first        the first launch of a new profile, to its content
#     again 1, 2   later launches of that profile, to their content
#     input 1, 2   a launch, then the window replays pgo-train-window.json (--window-script): wheel
#                  scrolls and flings in the timeline, a line typed into the composer, undo, redo,
#                  select all, delete, the model picker opened and filtered, the pointer over the
#                  sidebar. Nothing is sent.
#     With a server URL these open an OpenCode server's sessions (--server; its password in
#     OPENCODE_SERVER_PASSWORD); without one, the fixture's session scene.
#   headless (14 processes, no window), on the fixture, in English and German: Home, a session
#     typed in (undo-redo.json) and scrolled (scroll.json), the demo (an agent turn streams),
#     the queue, Settings, tab badges.
# Office previews, the terminal and the browser pane are not in it: they build as cold code.
set -euo pipefail
[ $# -ge 1 ] || { sed -n '2,10p' "$0" >&2; exit 2; }
APP=$(cd "$1" && pwd)
SERVER=${2:-}
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
EXE_NAME=$(/usr/libexec/PlistBuddy -c "Print :CFBundleExecutable" "$APP/Contents/Info.plist" 2>/dev/null || printf 'opencode-desktop')
EXE="$APP/Contents/MacOS/$EXE_NAME"
# rustc is the repository's (rust-toolchain.toml), whatever folder this is called from.
cd "$ROOT"
[ -x "$EXE" ] || { echo "no exe at $EXE" >&2; exit 1; }

PROFILE=${OPENCODE_RUNE_PROFILE:-release}
if [ -n "${OPENCODE_RUNE_TARGET:-}" ]; then
  target_triple=$OPENCODE_RUNE_TARGET
elif command -v lipo >/dev/null 2>&1; then
  exe_arch=$(lipo -archs "$EXE")
  case "$exe_arch" in
    arm64) target_triple=aarch64-apple-darwin ;;
    x86_64) target_triple=x86_64-apple-darwin ;;
    *) echo "unsupported arch '$exe_arch' in $EXE (set OPENCODE_RUNE_TARGET)" >&2; exit 1 ;;
  esac
else
  target_triple=$(rustc -vV | sed -n 's/^host: //p')
fi

profdata=${LLVM_PROFDATA:-$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/llvm-profdata}
[ -x "$profdata" ] || { echo "no llvm-profdata at $profdata: rustup component add llvm-tools, or set LLVM_PROFDATA" >&2; exit 1; }
codesign --verify --deep --strict "$APP" || { echo "$APP does not pass codesign --verify: macOS would refuse to open it" >&2; exit 1; }

work=$(mktemp -d -t pgo-train)
trap 'rm -rf "$work"' EXIT
raw=${OPENCODE_RUNE_TRAIN_RAW:-$work/raw}
rm -rf "$raw"
mkdir -p "$raw"
scripts=$ROOT/apps/desktop/scripts

# Every folder the app writes is under <root>.
sealed() {
  local r=$1
  mkdir -p "$r/home" "$r/tmp" "$r/xdg/config/opencode" "$r/xdg/state" "$r/xdg/data" "$r/xdg/cache"
  SEAL=(RUNE_DIRS_ROOT="$r" OPENCODE_RUNE_HOME="$r" HOME="$r/home" TMPDIR="$r/tmp" XDG_CONFIG_HOME="$r/xdg/config"
    XDG_STATE_HOME="$r/xdg/state" XDG_DATA_HOME="$r/xdg/data" XDG_CACHE_HOME="$r/xdg/cache"
    OPENCODE_CONFIG_DIR="$r/xdg/config/opencode" OPENCODE_RUNE_OTEL=0 OPENCODE_BROWSER_MOCK_KEYCHAIN=1
    OPENCODE_RUNE_HOLD_UPDATER_DORMANT=1 PATH=/usr/bin:/bin:/usr/sbin:/sbin)
  [ -z "${OPENCODE_SERVER_PASSWORD:-}" ] || SEAL+=(OPENCODE_SERVER_PASSWORD="$OPENCODE_SERVER_PASSWORD")
}

# window <name> <ms until the app quits by itself> [app arguments]: one windowed part.
window() {
  local name=$1 stay=$2
  shift 2
  sealed "$work/window"
  # `%m` avoids collisions across code-layered dylibs; `%p` separates processes.
  local env=("${SEAL[@]}" LLVM_PROFILE_FILE="$raw/$name-%m-%p.profraw")
  local args=(--launch-trace "$work/window/trace-$name.jsonl" --launch-trace-quit "$stay" "$@")
  if [ -n "$SERVER" ]; then
    args=(--server "$SERVER" "${args[@]}")
  else
    args=(--fixture "$ROOT/apps/desktop/assets/fixture.json" --scene session "${args[@]}")
  fi
  if [ -n "${OPENCODE_RUNE_TRAIN_LAUNCH:-}" ]; then
    $OPENCODE_RUNE_TRAIN_LAUNCH "$APP" "${env[@]}" -- "${args[@]}"
  else
    local flags=()
    for e in "${env[@]}"; do flags+=(--env "$e"); done
    open -n -W -a "$APP" "${flags[@]}" --args "${args[@]}"
  fi
  ls "$raw/$name"-*.profraw > /dev/null 2>&1 || { echo "$name wrote no profile" >&2; exit 1; }
  echo "$name: done" >&2
}

# headless <name> <scene> <language> [<input script> [<seconds>]]: one part without a window.
headless() {
  local name=$1 scene=$2 lang=$3 script=${4:-} at=${5:-4}
  sealed "$work/headless/$name"
  local args=(--fixture assets/fixture.json --scene "$scene" --language "$lang" --size 1280x800 --scale 1 --theme light --snap "$work/headless/$name/snap.png")
  if [ -n "$script" ]; then args+=(--script "$scripts/$script" --at "$at"); else args+=(--at 2); fi
  (cd "$ROOT/apps/desktop" && env -i "${SEAL[@]}" LLVM_PROFILE_FILE="$raw/$name-%m-%p.profraw" "$EXE" "${args[@]}" > "$work/headless/$name/out.txt" 2>&1) ||
    { echo "$name failed:" >&2; tail -5 "$work/headless/$name/out.txt" >&2; exit 1; }
  [ -s "$work/headless/$name/snap.png" ] || { echo "$name drew nothing" >&2; exit 1; }
  echo "$name: done" >&2
}

window first 5000
window again-1 4000
window again-2 4000
window input-1 15000 --window-script "$scripts/pgo-train-window.json"
window input-2 15000 --window-script "$scripts/pgo-train-window.json"
for lang in en de; do
  headless "home-$lang" home "$lang"
  headless "session-type-$lang" session "$lang" undo-redo.json
  headless "session-scroll-$lang" session "$lang" scroll.json
  headless "demo-$lang" demo "$lang" send.json 12
  headless "queue-$lang" queue "$lang" queue.json
  headless "settings-$lang" settings "$lang"
  headless "tabs-$lang" tab-badges "$lang"
done

empty=0
count=0
for f in "$raw"/*.profraw; do
  [ -f "$f" ] || continue
  count=$((count + 1))
  if [ ! -s "$f" ]; then
    echo "empty raw profile: $f" >&2
    empty=$((empty + 1))
  fi
done
[ "$count" -gt 0 ] || { echo "no .profraw files in $raw" >&2; exit 1; }
[ "$empty" -eq 0 ] || { echo "$empty of $count raw profile(s) in $raw were empty" >&2; exit 1; }

where="on the fixture"
[ -z "$SERVER" ] || where="against a server"
if [ -n "${OPENCODE_RUNE_PGO_OUT:-}" ]; then
  out="${OPENCODE_RUNE_PGO_OUT%.profdata}"
  update_order=${OPENCODE_RUNE_UPDATE_ORDER:-0}
else
  out="$ROOT/apps/desktop/pgo/$target_triple-$PROFILE"
  update_order=${OPENCODE_RUNE_UPDATE_ORDER:-1}
fi
mkdir -p "$(dirname "$out")"

# The launch order has its own file (startup-order.txt): the profile carries no traces.
"$profdata" merge --sparse --temporal-profile-trace-reservoir-size=0 -o "$out.profdata" "$raw"/*.profraw
show_out=$("$profdata" show "$out.profdata")
total_line=$(printf '%s\n' "$show_out" | grep -E '^Total functions: ' | head -n 1 || true)
max_line=$(printf '%s\n' "$show_out" | grep -E '^Maximum function count: ' | head -n 1 || true)
printf '%s\n' "$total_line" | grep -Eq '^Total functions: [1-9]' || { echo "merged profile holds no functions: $total_line" >&2; exit 1; }
app_shown=$("$profdata" show --function=opencode_desktop "$out.profdata" | sed -n 's/^Functions shown: *//p' | head -n 1 || true)
[ "${app_shown:-0}" -gt 0 ] || { echo "merged profile contains no opencode_desktop functions" >&2; exit 1; }

coverage_line=""
js_bin=""
if command -v bun >/dev/null 2>&1; then
  js_bin=bun
elif command -v node >/dev/null 2>&1; then
  js_bin=node
fi
if [ -n "$js_bin" ] && [ -f "$ROOT/scripts/pgo-rekey.mjs" ]; then
  report_path=${OPENCODE_RUNE_PGO_COVERAGE_REPORT:-$work/coverage.json}
  mkdir -p "$(dirname "$report_path")"
  if LLVM_PROFDATA="$profdata" "$js_bin" "$ROOT/scripts/pgo-rekey.mjs" \
      --counts "$out.profdata" --names "$EXE" --out "$work/verify-rekey.profdata" \
      --report "$report_path" --min-kept 0 >/dev/null 2>&1; then
    coverage_line=$("$js_bin" -e '
      const fs = require("fs");
      const r = JSON.parse(fs.readFileSync(process.argv[1], "utf8"));
      if (r.new_build_functions > 0) {
        const pct = ((r.kept / r.new_build_functions) * 100).toFixed(2);
        console.log(`matched_functions ${r.kept} / ${r.new_build_functions} (${pct}%, app_functions=${process.argv[2]}, renamed=${r.renamed}, code_changed=${r.code_changed}, missing=${r.no_such_function})`);
      }
    ' "$report_path" "$app_shown" 2>/dev/null || true)
  fi
  rm -f "$work/verify-rekey.profdata"
fi

rune_rev=$(sed -n 's/^rune = .*rev = "\([0-9a-f]*\)".*/\1/p' "$ROOT/Cargo.toml" | head -n 1)
{
  echo "commit $(git -C "$ROOT" rev-parse HEAD)"
  echo "rune $rune_rev"
  echo "rustc $(rustc -V)"
  echo "target $target_triple"
  echo "profile $PROFILE"
  echo "processes $count"
  echo "parts 5 with a window (the first launch, two later launches, two with scrolling and typing; $where), 14 headless (Home, session typing and scrolling, demo, queue, Settings, tab badges; English and German)"
  echo "$total_line"
  [ -z "$max_line" ] || echo "$max_line"
  if [ -n "$coverage_line" ]; then
    echo "$coverage_line"
  else
    echo "matched_functions $(printf '%s' "$total_line" | sed 's/^Total functions: *//') (app_functions=$app_shown)"
  fi
} > "$out.txt"
cat "$out.txt" >&2

# The link order, from the launches alone (skipped by default when staging a candidate via
# OPENCODE_RUNE_PGO_OUT so thin-vs-thin A/B holds startup-order.txt constant).
if [ "$update_order" = 1 ]; then
  OPENCODE_RUNE_TRAINED_AT=$(git -C "$ROOT" rev-parse HEAD) LLVM_PROFDATA=$profdata "$scripts/startup-order.sh" "$raw"/first-*.profraw "$raw"/again-*.profraw
fi
