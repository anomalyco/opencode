#!/bin/sh
# Records Sidebar › Archive out (an archive takes a side tab away, ⌘Z brings it back; then three,
# then ⌘Z) at 60 fps, and shoots Sidebar › Archived sessions' placements.
# `capture-archive-out.sh [OUT]`.
set -eu
OUT=${1:-captures/archive-out}
mkdir -p "$OUT"
cargo build -p opencode-desktop
TARGET=$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
BIN="$TARGET/debug/opencode-desktop"
COMMON="--fixture apps/desktop/assets/fixture.json --size 1400x460 --scale 2 --theme dark"
"$BIN" $COMMON --playground "Sidebar/Archive out" --variant "Archive one, then Undo" --fps 60 --duration 3.4 --video "$OUT/archive-out-one.mp4"
"$BIN" $COMMON --playground "Sidebar/Archive out" --variant "Burst of three, then Undo" --fps 60 --duration 5.2 --video "$OUT/archive-out-burst.mp4"
for v in "A · Archived row:a" "A · Opened:a-opened" "B · Search filter:b" "C · Inbox fold:c"; do
  "$BIN" --fixture apps/desktop/assets/fixture.json --size 1100x700 --scale 2 --theme dark \
    --playground "Sidebar/Archived sessions" --variant "${v%%:*}" --at 0.8 --snap "$OUT/archived-home-${v##*:}.png"
done
