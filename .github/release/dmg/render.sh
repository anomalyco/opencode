#!/bin/sh
set -eu

# Redraws background.png and background@2x.png from background.html.
# Needs a Chromium-family browser: CHROME, else Google Chrome or chromium on PATH.
# CHROME_FLAGS adds flags, such as --no-sandbox in a container.
here=$(CDPATH="" cd -- "$(dirname -- "$0")" && pwd)
chrome=${CHROME:-}
for candidate in "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" chromium chromium-browser; do
  [ -n "$chrome" ] || { command -v "$candidate" >/dev/null 2>&1 && chrome=$candidate; } || true
done
[ -n "$chrome" ] || { echo "Set CHROME to a Chromium-family browser." >&2; exit 1; }
profile=$(mktemp -d "${TMPDIR:-/tmp}/opencode-dmg.XXXXXX")
trap 'rm -rf "$profile"' EXIT HUP INT TERM

for scale in 1 2; do
  suffix=$([ "$scale" = 1 ] && echo "" || echo "@${scale}x")
  "$chrome" ${CHROME_FLAGS:-} --headless --disable-gpu --hide-scrollbars --user-data-dir="$profile" \
    --force-device-scale-factor="$scale" --window-size=660,400 \
    --screenshot="$here/background$suffix.png" "file://$here/background.html" 2>/dev/null
done
