#!/bin/sh
# Stills of Prototypes › Justified text (ragged and justified at the Comfortable and Focused
# measures) and a clip of a reply streaming in with Justified text on, then off.
# A debug build (release has no playground). `capture-justified.sh [OUT]`.
set -eu
# Renders headlessly, but never on the desk Mac: it keeps its screen and cores.
case "$(hostname)" in *Studio*) echo "refusing on $(hostname)" >&2; exit 75;; esac
OUT=${1:-captures/justified}
mkdir -p "$OUT"
cargo build --locked -p opencode-desktop
TARGET=$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
BIN="$TARGET/debug/opencode-desktop"
run() { "$BIN" --fixture apps/desktop/assets/fixture.json --playground 'Prototypes/Justified text' --size 1100x1000 --scale 2 --theme dark "$@"; }
for v in "Ragged · 560:ragged-560" "Justified · 560:justified-560" "Ragged · 440:ragged-440" "Justified · 440:justified-440"; do
  run --variant "${v%%:*}" --at 2 --snap "$OUT/${v##*:}.png"
done
for t in 1.6 2.4 3.2; do
  run --variant "Justified · streaming" --at "$t" --snap "$OUT/streaming-$t.png"
done
run --variant "Justified · streaming" --frames 480 --fps 60 --video "$OUT/streaming-justified.mp4"
run --variant "Ragged · streaming" --frames 480 --fps 60 --video "$OUT/streaming-ragged.mp4"
ls -la "$OUT"