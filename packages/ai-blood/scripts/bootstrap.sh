#!/usr/bin/env bash
# Stage gitignored upstream pkg/* trees (from Blood at scripts/pins.env) for ai_replay
# (http.SseParser) and the optional ai_http adapter (http.HttpStream and transitive deps).
# Replay tests read cassettes directly from BLOOD_AI_RECORDINGS_DIR
# (or fixtures/recordings/<rel> when unset).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
source "$ROOT/scripts/pins.env"

BLOOD_REF="${BLOOD_REF_OVERRIDE:-$BLOOD_REF}"
BLOOD_SRC="${BLOOD_REPO:-$ROOT/../blood}"

for arg in "$@"; do
  case "$arg" in
    -h|--help)
      echo "usage: $0"
      echo "  BLOOD_REPO  path to Blood git checkout (default: ../blood)"
      exit 0
      ;;
    *)
      echo "bootstrap.sh: unknown option: $arg" >&2
      exit 2
      ;;
  esac
done

PKGS=(
  pkg/html
  pkg/http
  pkg/schedule
  pkg/tls
  pkg/verify
)

stage_pkg() {
  : "${BLOOD_REF:?BLOOD_REF is empty in scripts/pins.env}"
  if [ ! -e "$BLOOD_SRC/.git" ]; then
    echo "bootstrap.sh: missing Blood git checkout at $BLOOD_SRC (set BLOOD_REPO)." >&2
    exit 1
  fi
  local tmp="$ROOT/.pkg.tmp.$$"
  local old="$ROOT/.pkg.old.$$"
  rm -rf "$tmp" "$old"
  mkdir -p "$tmp"
  if ! (
    set -o pipefail
    git -C "$BLOOD_SRC" archive "$BLOOD_REF" "${PKGS[@]}" | tar -x -C "$tmp" &&
      printf 'blood=%s\npkgs=%s\n' "$BLOOD_REF" "$(IFS=,; printf '%s' "${PKGS[*]}")" > "$tmp/pkg/.pin"
  ); then
    rm -rf "$tmp" "$old"
    exit 1
  fi
  if [ -e "$ROOT/pkg" ]; then
    mv "$ROOT/pkg" "$old"
  fi
  if ! mv "$tmp/pkg" "$ROOT/pkg"; then
    [ -e "$old" ] && mv "$old" "$ROOT/pkg" || true
    rm -rf "$tmp"
    exit 1
  fi
  rm -rf "$old" "$tmp"
  echo "bootstrap.sh: staged ${#PKGS[@]} pkg/* trees at $BLOOD_REF ($BLOOD_TAG)."
}

stage_pkg
