#!/bin/sh
# Records Timeline › Status traces (four real runs, retimed and scrubbed) before and after the
# status line held steady: "before" sets Status settle and Status dwell to 0, which for these
# traces (no shell calls) is the old line. Each at 120 fps, a quarter-speed cut, and a strip of
# frames around each flash. A debug build (release has no playground).
# `capture-status-traces.sh [OUT]`.
set -eu
OUT=${1:-captures/status-traces}
mkdir -p "$OUT"
cargo build --locked -p opencode-desktop
TARGET=$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
BIN="$TARGET/debug/opencode-desktop"
run() { # variant tag theme seconds [extra...]
  v=$1; tag=$2; theme=$3; secs=$4; shift 4
  if [ "$tag" = before ]; then
    set -- --knob "Status settle=0" --knob "Status dwell=0" "$@"
  fi
  "$BIN" --fixture apps/desktop/assets/fixture.json --playground 'Timeline/Status traces' --variant "$v" \
    --size 900x560 --scale "${SCALE:-2}" --theme "$theme" "$@"
}
for spec in "Empty thoughts:a:30" "Thought, words, thought:b:28" "Mixed:c:21" "Short thought:d:8"; do
  v=${spec%%:*}; rest=${spec#*:}; id=${rest%%:*}; secs=${rest#*:}
  frames=$((secs * 120))
  for tag in before after; do
    run "$v" "$tag" dark "$secs" --fps 120 --frames "$frames" --video "$OUT/$id-$tag-dark.mp4"
    ffmpeg -y -loglevel error -i "$OUT/$id-$tag-dark.mp4" -vf "setpts=4*PTS" -r 60 "$OUT/$id-$tag-dark-quarter.mp4"
    run "$v" "$tag" light "$secs" --fps 120 --frames "$frames" --video "$OUT/$id-$tag-light.mp4"
  done
done
# Strips: 0.5 s at 120 fps around a flash, every other frame.
strip() { # variant id start
  for tag in before after; do
    SCALE=1 run "$1" "$tag" dark 1 --fps 120 --start "$3" --frames 60 --every 2 --cols 10 --strip "$OUT/$2-$tag-strip-$3.png"
  done
}
strip "Empty thoughts" a 2.3
strip "Empty thoughts" a 4.25
strip "Thought, words, thought" b 3.85
strip "Mixed" c 7.3
strip "Mixed" c 10.55
strip "Short thought" d 4.1
strip "Short thought" d 6.5
ls -la "$OUT"
