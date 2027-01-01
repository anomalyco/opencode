#!/usr/bin/env bash
# Installs the pinned Blood compiler from the public anomalyco/blood release
# (see scripts/blood-rev), verifies its SHA-256 digest, and fetches the locked
# first-party packages declared in package.lock.
#
# Usage: bash scripts/install-toolchain.sh
#   Prints the directory holding the `blood` binary on stdout.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck disable=SC1091
source "$ROOT_DIR/scripts/blood-rev"

: "${BLOOD_REPO:?missing BLOOD_REPO in scripts/blood-rev}"
: "${BLOOD_TAG:?missing BLOOD_TAG in scripts/blood-rev}"

case "$(uname -s)-$(uname -m)" in
    Linux-x86_64) PLATFORM=linux-x86_64; SHA="$TOOLCHAIN_LINUX_X86_64_SHA256" ;;
    Linux-aarch64) PLATFORM=linux-arm64; SHA="$TOOLCHAIN_LINUX_ARM64_SHA256" ;;
    Darwin-arm64) PLATFORM=macos-arm64; SHA="$TOOLCHAIN_MACOS_ARM64_SHA256" ;;
    *) echo "error: no Blood toolchain for $(uname -s)-$(uname -m)" >&2; exit 1 ;;
esac

COMPILER="blood-${BLOOD_TAG#v}-$PLATFORM.tar.gz"
URL="https://github.com/${BLOOD_REPO}/releases/download/${BLOOD_TAG}/${COMPILER}"
DEST="${RUNNER_TEMP:-$ROOT_DIR/.build}/blood-toolchain/${BLOOD_TAG}-$PLATFORM"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

verify() {
    if command -v sha256sum >/dev/null 2>&1; then
        printf '%s  %s\n' "$1" "$2" | sha256sum -c - >/dev/null
    else
        printf '%s  %s\n' "$1" "$2" | shasum -a 256 -c - >/dev/null
    fi
}

curl -fsSL --retry 3 --retry-delay 2 "$URL" -o "$TMP_DIR/$COMPILER"
verify "$SHA" "$TMP_DIR/$COMPILER"

chmod -R u+w "$DEST" 2>/dev/null || true
rm -rf "$DEST"
mkdir -p "$DEST"
tar -xzf "$TMP_DIR/$COMPILER" -C "$DEST"

BLOOD_BIN="$(find "$DEST" -type f -name blood -perm -u+x | head -n 1)"
if [[ -z "$BLOOD_BIN" ]]; then
    echo "error: blood binary not found in $COMPILER" >&2
    exit 1
fi

(cd "$ROOT_DIR" && "$BLOOD_BIN" --no-color pkg fetch) >&2

echo "installed Blood $BLOOD_TAG ($PLATFORM) from $BLOOD_REPO and fetched package.lock deps" >&2
dirname "$BLOOD_BIN"
