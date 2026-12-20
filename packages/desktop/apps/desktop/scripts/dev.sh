#!/usr/bin/env bash
# One-command dev build and install of "OpenCode Dev.app" into ~/Applications.
#   apps/desktop/scripts/dev.sh              build (dev-fast profile), install, relaunch with --live
#   apps/desktop/scripts/dev.sh --release    same with the release profile
# Skips the relaunch when the binary is unchanged.
set -uo pipefail
export PATH="$HOME/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../../.." && pwd)"
APP_NAME=${OPENCODE_RUNE_APP_NAME:-OpenCode Dev}
APP="$HOME/Applications/$APP_NAME.app"
INSTALLED="$APP/Contents/MacOS/opencode-desktop"
STAMP="$HOME/.cache/opencode-rune-build-sha"
PROFILE=dev-fast; CARGO_FLAGS=(--profile dev-fast)
for a in "$@"; do
  case "$a" in
    --release) PROFILE=release; CARGO_FLAGS=(--release) ;;
    *) echo "unknown argument: $a" >&2; exit 2 ;;
  esac
done
if [ "$PROFILE" = dev-fast ] \
  && [ "${OPENCODE_RUNE_PACKAGED:-}" != 1 ] \
  && [ "${OPENCODE_RUNE_BUILD_CHANNEL:-local}" = local ]; then
  # Skip `embed-plugins` (host-side `.psbc` precompilation) in local `dev-fast` builds unless an
  # env override forces embedding; `build.rs` emits `disk_builtins` and loads `plugins/` from disk.
  if [ "${OPENCODE_RUNE_EMBED_PLUGINS:-}" != 1 ]; then
    CARGO_FLAGS+=(--no-default-features --features knobs,office,perf-monitor,stories)
  fi
  # Keep English embedded and load the other locales on demand via `OPENCODE_I18N_DEV_DIR`
  # (`OUT_DIR/i18n`, matching `scripts/dev-fast.sh`) without enabling `apps/desktop`'s macOS
  # font-bundle `cfg(bundle_assets)` (~8 MiB less `.rodata` per relink; set `=0` to embed all).
  if [ "${OPENCODE_RUNE_BUNDLE_ASSETS:-}" != 1 ]; then
    export OPENCODE_RUNE_BUNDLE_I18N="${OPENCODE_RUNE_BUNDLE_I18N:-1}"
  fi
fi

# Enable compact unwind tables and cross-crate generic sharing on Apple Silicon when no wrapper
# (such as sccache) is configured via env.
if [ "$(uname -sm)" = "Darwin arm64" ] \
  && [ -z "${RUSTC_WRAPPER+x}" ] \
  && [ -z "${CARGO_BUILD_RUSTC_WRAPPER+x}" ] \
  && { [ "${OPENCODE_RUNE_COMPACT_UNWIND:-1}" = "1" ] || [ "${OPENCODE_RUNE_SHARE_GENERICS:-1}" = "1" ]; }; then
  export RUSTC_WRAPPER="$ROOT/apps/desktop/scripts/rustc-compact-unwind.sh"
fi

say() { echo "$(date '+%F %T') $*"; }
pids() { local p; for p in $(pgrep -x opencode-desktop); do ps -o command= -p "$p" | grep -qF "$INSTALLED" && echo "$p"; done | sort | tr '\n' ' '; }
overlaps() { local p; for p in $1; do case " $2 " in *" $p "*) return 0;; esac; done; return 1; }

start=$SECONDS
bin="$ROOT/target/$PROFILE/opencode-desktop"
( cd "$ROOT" && cargo build -p opencode-desktop ${CARGO_FLAGS[@]+"${CARGO_FLAGS[@]}"} ) || { say "build failed"; exit 1; }
test -x "$bin" || { say "no binary at $bin after build"; exit 1; }
sha=$(shasum "$bin" | cut -d" " -f1)
if [ "$(cat "$STAMP" 2>/dev/null)" = "$sha" ] && [ -n "$(pids)" ]; then
  say "binary unchanged, not relaunching ($((SECONDS - start))s)"
  exit 0
fi
before="$(pids)"
"$ROOT/apps/desktop/scripts/bundle.sh" "$bin" --live >/dev/null || { say "bundle.sh failed"; exit 1; }
mkdir -p "$(dirname "$STAMP")"; echo "$sha" > "$STAMP"
after=""
for _ in $(seq 1 50); do
  after="$(pids)"
  if [ -n "$after" ] && ! overlaps "$before" "$after"; then
    say "relaunched: pid ${before:-none} -> $after ($((SECONDS - start))s)"
    echo "done in ${SECONDS}s"
    exit 0
  fi
  sleep 0.2
done
say "FAILED: running pid did not change after relaunch (before: ${before:-none}, now: ${after:-none})"
exit 1
