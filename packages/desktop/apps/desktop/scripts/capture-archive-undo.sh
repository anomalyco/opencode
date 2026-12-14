#!/bin/sh
# Shoots Sidebar › Archive undo offscreen, dark: each variant where it has something to show,
# and the four ⇧⌘S presses as a clip. `capture-archive-undo.sh [OUT]`.
set -eu
OUT=${1:-captures/archive-undo}
mkdir -p "$OUT"
cargo build -p opencode-desktop
TARGET=$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
BIN="$TARGET/debug/opencode-desktop"
story() { "$BIN" --fixture apps/desktop/assets/fixture.json --playground "Sidebar/Archive undo" --size 1100x700 --scale 2 --theme dark "$@"; }
story --variant "Single archive" --at 1.4 --snap "$OUT/single.png"
story --variant "Burst of three" --at 2.2 --snap "$OUT/burst.png"
story --variant "⌘Z, then ⇧⌘Z" --at 4.2 --snap "$OUT/undo.png"
story --variant "⌘Z, then ⇧⌘Z" --at 6.2 --snap "$OUT/redo.png"
story --variant "⇧⌘S four times" --at 4.6 --snap "$OUT/held.png"
story --variant "Search sessions" --at 3.2 --whole-window --snap "$OUT/search.png"
story --variant "Archived sessions" --at 3.2 --whole-window --snap "$OUT/archived.png"
story --variant "⇧⌘S four times" --fps 30 --duration 5.5 --video "$OUT/held.mp4"
