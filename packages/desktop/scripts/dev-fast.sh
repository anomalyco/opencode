#!/usr/bin/env bash
# Fast edit-compile-run loop for OpenCode (Rune) on macOS/Linux.
# Uses the `dev-fast` profile (no DWARF, 64 codegen units), skips optional stories and
# the office feature crate via `--no-default-features --features knobs`, and enables plugin hot reload.
#
# Usage:
#   scripts/dev-fast.sh [app args...]
#   OPENCODE_DEV_OFFICE=1 scripts/dev-fast.sh [app args...]
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

FEATURES="knobs"
if [ "${OPENCODE_DEV_OFFICE:-0}" = "1" ]; then
  FEATURES="knobs,office"
fi

exec cargo run \
  --profile dev-fast \
  -p opencode-desktop \
  --no-default-features \
  --features "$FEATURES" \
  -- --live --plugin-hot "$@"
