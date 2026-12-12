#!/bin/sh
# Launches a packaged OpenCode (Rune).app with a throwaway HOME and an unreachable --server port
# for a few seconds and fails if it exits early. Verifies headless snapshot rendering first when
# OPENCODE_RUNE_SMOKE_HEADLESS=1 (for CI runners with no GUI WindowServer session).
#   apps/desktop/scripts/smoke-app.sh "<OpenCode (Rune).app>"
set -eu

[ "$#" -eq 1 ] || { echo "Usage: $0 <OpenCode (Rune).app>" >&2; exit 1; }
bundle=$1
seconds=${OPENCODE_RUNE_SMOKE_SECONDS:-10}
home=$(mktemp -d "${TMPDIR:-/tmp}/opencode-rune-smoke.XXXXXX")
pid=
trap '[ -z "$pid" ] || kill -KILL "$pid" 2>/dev/null || true; rm -rf "$home"' EXIT HUP INT TERM

exe="$bundle/Contents/MacOS/opencode-desktop"
[ -x "$exe" ] || { echo "Missing executable $exe" >&2; exit 1; }

if [ "${OPENCODE_RUNE_SMOKE_HEADLESS:-0}" = "1" ]; then
  HOME="$home" "$exe" --server http://127.0.0.1:9 --scene no-server --snap "$home/no-server.png" > "$home/headless.log" 2>&1 || {
    cat "$home/headless.log" >&2 || true
    echo "OpenCode (Rune) headless snapshot smoke failed" >&2
    exit 1
  }
  [ -s "$home/no-server.png" ] || { echo "Expected non-empty $home/no-server.png" >&2; exit 1; }
  echo "OpenCode (Rune) rendered headless snapshot from $bundle."
  # Headless motion-gate check on timeline disclosures (thinking toggle + tool row fold).
  run_motion_gate() {
    name=$1
    story=$2
    variant=$3
    dur=$4
    gate="$home/motion-$name.gate.txt"
    tree="$home/motion-$name.tree.json"
    log="$home/motion-$name.log"
    if [ -n "$variant" ]; then
      RUNE_MOTION_GATE="$gate" HOME="$home" "$exe" --server http://127.0.0.1:9 \
        --playground "$story" --variant "$variant" --size 1280x800 --fps 60 --duration "$dur" --tree "$tree" \
        > "$log" 2>&1 || {
          cat "$log" >&2 || true
          echo "OpenCode (Rune) headless motion gate ($story / $variant) failed" >&2
          exit 1
        }
    else
      RUNE_MOTION_GATE="$gate" HOME="$home" "$exe" --server http://127.0.0.1:9 \
        --playground "$story" --size 1280x800 --fps 60 --duration "$dur" --tree "$tree" \
        > "$log" 2>&1 || {
          cat "$log" >&2 || true
          echo "OpenCode (Rune) headless motion gate ($story) failed" >&2
          exit 1
        }
    fi
    [ -f "$gate" ] || { echo "Expected $gate from $story" >&2; exit 1; }
    if [ -s "$gate" ]; then
      echo "Motion gate summary for $story:"
      cat "$gate"
      bad="$home/motion-$name.fail.txt"
      awk -v story_name="$name" '
        {
          kind = $1
          elem = $2
          frame = -1
          if (match($0, /@[0-9]+/)) {
            frame = substr($0, RSTART + 1, RLENGTH - 1) + 0
          }
          if (kind == "pixel-jitter" ||
              kind == "pinned-tail-jitter" ||
              kind == "fold-header-overlap" ||
              kind == "reversal" ||
              kind == "never-settles") {
            print
            next
          }
          if (kind == "scroll-fight") {
            # Allow programmatic open->close pinned-offset-reversed on tool-fold until the next Rune
            # pin lands the motion_gate/check/scroll.rs last-move-frame fix; always fail against max.
            if (!(story_name == "tool-fold" && index($0, "pinned offset reversed") > 0)) {
              print
            }
            next
          }
          if (frame >= 10 && kind == "ink-overlap" && index($0, "label/sheen") == 0) {
            print
            next
          }
          if (frame >= 10 && kind == "jump" && elem !~ /\.reel$/ && elem !~ /\/words$/) {
            print
            next
          }
        }
      ' "$gate" > "$bad"
      if [ -s "$bad" ]; then
        echo "OpenCode (Rune) motion gate regressions for $story:" >&2
        cat "$bad" >&2
        exit 1
      fi
    fi
  }
  run_motion_gate thinking "Timeline/Thinking toggle" "Fold above prompt" 3.6
  run_motion_gate tool-fold "Timeline/Tool row fold" "" 5.2
  echo "OpenCode (Rune) headless motion gate passed (Timeline/Thinking toggle, Timeline/Tool row fold)."
  # Check the lazy office-engine configuration (or installed sidecar handshake).
  HOME="$home" "$exe" --office-check > "$home/office.log" 2>&1 || {
    cat "$home/office.log" >&2 || true
    echo "OpenCode (Rune) office-check failed" >&2
    exit 1
  }
  cat "$home/office.log"
  # A panic unwinds and is caught, a panicking thread ends alone (the app relies on both).
  HOME="$home" "$exe" --unwind-check || {
    echo "OpenCode (Rune) does not unwind a panic as it must" >&2
    exit 1
  }
  exit 0
fi

HOME="$home" "$exe" --server http://127.0.0.1:9 > "$home/output.log" 2>&1 &
pid=$!
sleep "$seconds"
if ! kill -0 "$pid" 2>/dev/null; then
  status=0
  wait "$pid" || status=$?
  pid=
  cat "$home/output.log" >&2 || true
  echo "OpenCode (Rune) smoke test failed: exited with status $status within $seconds seconds" >&2
  exit 1
fi
kill -TERM "$pid"
waited=0
while kill -0 "$pid" 2>/dev/null && [ "$waited" -lt 10 ]; do
  sleep 1
  waited=$((waited + 1))
done
if kill -0 "$pid" 2>/dev/null; then
  echo "OpenCode (Rune) was still running 10 seconds after SIGTERM; killed it." >&2
fi
echo "OpenCode (Rune) ran for $seconds seconds from $bundle."
