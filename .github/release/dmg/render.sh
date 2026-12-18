#!/bin/sh
set -eu

# Regenerates the installer window's committed files from background.html and
# layout.py, for each channel: background.tiff and DS_Store (OpenCode), and
# background-dev.tiff and DS_Store-dev (OpenCode Dev). The release only copies
# them into the DMG, so run this on macOS whenever either source changes, then
# open a DMG in Finder (light and dark mode) before committing.
# Needs macOS, a Chromium-family browser (CHROME, else Google Chrome or Brave)
# and uv.
here=$(CDPATH="" cd -- "$(dirname -- "$0")" && pwd)
[ "$(uname -s)" = Darwin ] || { echo "render.sh needs macOS (tiffutil, hdiutil)." >&2; exit 1; }
chrome=${CHROME:-}
for candidate in "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" \
  "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser"; do
  [ -n "$chrome" ] || { [ -x "$candidate" ] && chrome=$candidate; } || true
done
[ -n "$chrome" ] || { echo "Set CHROME to a Chromium-family browser." >&2; exit 1; }
work=$(mktemp -d "${TMPDIR:-/tmp}/opencode-dmg.XXXXXX")
trap 'hdiutil detach -quiet "$work/mnt" 2>/dev/null || true; rm -rf "$work"' EXIT HUP INT TERM

render() { # <volume name> <file suffix>
  name=$1 suffix=$2
  query=$(printf %s "$name" | sed 's/ /%20/g')
  for scale in 1 2; do
    "$chrome" --headless --disable-gpu --hide-scrollbars --user-data-dir="$work/profile" \
      --force-device-scale-factor="$scale" --window-size=660,400 \
      --screenshot="$work/background@${scale}x.png" "file://$here/background.html?app=$query" 2>/dev/null
  done
  tiffutil -cathidpicheck "$work/background@1x.png" "$work/background@2x.png" \
    -out "$here/background$suffix.tiff" >/dev/null 2>&1

  rm -rf "$work/stage"
  mkdir -p "$work/stage/$name.app"
  uv run --quiet --python 3.12 --with dmgbuild==1.6.7 dmgbuild -s "$here/layout.py" \
    -D app="$work/stage/$name.app" -D background="$here/background$suffix.tiff" "$name" "$work/layout.dmg"
  hdiutil attach -quiet -nobrowse -readonly -mountpoint "$work/mnt" "$work/layout.dmg"
  cp "$work/mnt/.DS_Store" "$here/DS_Store$suffix"
  hdiutil detach -quiet "$work/mnt"
  rm -f "$work/layout.dmg"
}

render OpenCode ""
render "OpenCode Dev" -dev
