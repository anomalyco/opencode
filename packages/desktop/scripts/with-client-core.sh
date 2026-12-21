#!/usr/bin/env bash
# Run Cargo against the pinned private anomalyco/client-core-rs checkout without putting a git
# dependency in the public manifests. Cargo's `paths` override swaps the local
# opencode-client-core placeholder for the pinned checkout; build scripts enable the
# `opencode_client_core` cfg when OPENCODE_CLIENT_CORE is set.
#
# Usage:
#   scripts/with-client-core.sh <cargo args...>
#   OPENCODE_CLIENT_CORE_DIR=/path/to/client-core-rs scripts/with-client-core.sh check -p opencode-runtime
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd -P)"
REV_FILE="$ROOT/scripts/client-core.rev"
if [ ! -f "$REV_FILE" ]; then
  echo "with-client-core: missing $REV_FILE" >&2
  exit 1
fi
REV="$(tr -d '[:space:]' < "$REV_FILE")"
if [ -z "$REV" ]; then
  echo "with-client-core: empty $REV_FILE" >&2
  exit 1
fi
if [ "$#" -eq 0 ]; then
  echo "usage: scripts/with-client-core.sh <cargo args...>" >&2
  exit 2
fi

CORE_DIR="${OPENCODE_CLIENT_CORE_DIR:-}"
if [ -z "$CORE_DIR" ]; then
  sibling="$ROOT/../../../client-core-rs"
  if [ -d "$sibling/.git" ] && [ -f "$sibling/crates/core/Cargo.toml" ]; then
    CORE_DIR="$sibling"
  fi
fi
if [ -z "$CORE_DIR" ]; then
  cache="${XDG_CACHE_HOME:-$HOME/.cache}/opencode/client-core-rs/$REV"
  if [ ! -f "$cache/crates/core/Cargo.toml" ]; then
    mkdir -p "$cache"
    if [ ! -d "$cache/.git" ]; then
      git init -q "$cache"
      git -C "$cache" remote add origin https://github.com/anomalyco/client-core-rs.git
    fi
    if ! git -C "$cache" fetch --depth 1 origin "$REV"; then
      git -C "$cache" fetch origin
      git -C "$cache" checkout -q --detach "$REV"
    else
      git -C "$cache" checkout -q --detach FETCH_HEAD
    fi
  fi
  CORE_DIR="$cache"
fi
CORE_DIR="$(cd "$CORE_DIR" && pwd -P)"
if [ ! -f "$CORE_DIR/crates/core/Cargo.toml" ]; then
  echo "with-client-core: $CORE_DIR is not a client-core-rs checkout" >&2
  exit 1
fi
HEAD_REV="$(git -C "$CORE_DIR" rev-parse HEAD 2>/dev/null || true)"
if [ "$HEAD_REV" != "$REV" ]; then
  echo "with-client-core: checkout $CORE_DIR is at $HEAD_REV, expected pinned $REV (see scripts/client-core.rev)" >&2
  exit 1
fi
if [ -n "$(git -C "$CORE_DIR" status --porcelain 2>/dev/null || true)" ]; then
  echo "with-client-core: note: $CORE_DIR has local changes on pinned rev $REV" >&2
fi

tmp="$(mktemp -d "${TMPDIR:-/tmp}/opencode-client-core.XXXXXX")"
lock="$ROOT/Cargo.lock"
if [ -f "$lock" ]; then
  cp "$lock" "$tmp/Cargo.lock"
fi
cleanup() {
  if [ -f "$tmp/Cargo.lock" ]; then
    cp "$tmp/Cargo.lock" "$lock"
  fi
  rm -rf "$tmp"
}
trap cleanup EXIT

escaped="$(printf '%s' "$CORE_DIR/crates/core" | sed 's/\\/\\\\/g; s/"/\\"/g')"
printf 'paths = ["%s"]\n' "$escaped" > "$tmp/client-core.toml"

export OPENCODE_CLIENT_CORE=1
export CARGO_TARGET_DIR="${OPENCODE_CLIENT_CORE_TARGET_DIR:-$ROOT/target/client-core}"
cd "$ROOT"
cargo --config "$tmp/client-core.toml" "$@"
