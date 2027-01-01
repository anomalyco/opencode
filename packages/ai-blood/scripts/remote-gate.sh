#!/usr/bin/env bash
# Sync workspace (including staged pkg/) to a remote Linux build host
# and run a blood command. Configure BLOOD_REMOTE_HOST in the environment or gitignored .env.local.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck disable=SC1091
source "$ROOT/scripts/pins.env"

_ENV_HOST="${BLOOD_REMOTE_HOST-}"
_ENV_DIR_SET="${BLOOD_REMOTE_DIR+x}"
_ENV_DIR="${BLOOD_REMOTE_DIR-}"
_ENV_BIN="${BLOOD_REMOTE_BIN-}"
_ENV_CPU="${BLOOD_CPU-}"
_ENV_LEGACY_B2_CPU="${B2_CPU-}"
_ENV_LOCK_TIMEOUT="${BLOOD_REMOTE_LOCK_TIMEOUT-}"
_ENV_REC_SET="${BLOOD_REMOTE_RECORDINGS_DIR+x}"
_ENV_REC="${BLOOD_REMOTE_RECORDINGS_DIR-}"
# shellcheck disable=SC1091
[ -f "$ROOT/.env.local" ] && source "$ROOT/.env.local"

REMOTE_HOST="${_ENV_HOST:-${BLOOD_REMOTE_HOST:-}}"
: "${REMOTE_HOST:?set BLOOD_REMOTE_HOST in env or .env.local}"
if [ -n "$_ENV_DIR_SET" ]; then
  REMOTE_DIR="$_ENV_DIR"
elif [ -n "${BLOOD_REMOTE_DIR+x}" ]; then
  REMOTE_DIR="$BLOOD_REMOTE_DIR"
else
  REMOTE_DIR='$HOME/work/blood-ai'
fi
REMOTE_BIN="${_ENV_BIN:-${BLOOD_REMOTE_BIN:-blood}}"
if [ -n "${_ENV_LEGACY_B2_CPU:-${B2_CPU:-}}" ]; then
  echo "remote-gate.sh: B2_CPU was removed in Blood v0.0.17; set BLOOD_CPU instead." >&2
  exit 2
fi
BLOOD_CPU="${_ENV_CPU:-${BLOOD_CPU:-x86-64-v3}}"
LOCK_TIMEOUT="${_ENV_LOCK_TIMEOUT:-${BLOOD_REMOTE_LOCK_TIMEOUT:-300}}"
if [ -n "$_ENV_REC_SET" ]; then
  REMOTE_REC_DIR="$_ENV_REC"
else
  REMOTE_REC_DIR="${BLOOD_REMOTE_RECORDINGS_DIR:-}"
fi

case "$LOCK_TIMEOUT" in
  ''|*[!0-9]*)
    echo "remote-gate.sh: BLOOD_REMOTE_LOCK_TIMEOUT='$LOCK_TIMEOUT' must be a non-negative integer." >&2
    exit 1
    ;;
esac

if [ -z "$REMOTE_DIR" ]; then
  echo "remote-gate.sh: BLOOD_REMOTE_DIR must not be empty." >&2
  exit 1
fi

if (LC_ALL=C; case "$REMOTE_DIR" in *[[:space:][:cntrl:]]*) exit 0 ;; *) exit 1 ;; esac); then
  echo "remote-gate.sh: refusing BLOOD_REMOTE_DIR containing whitespace or control characters." >&2
  exit 1
fi

case "/$REMOTE_DIR/" in
  */../*)
    echo "remote-gate.sh: refusing BLOOD_REMOTE_DIR containing '..': $REMOTE_DIR" >&2
    exit 1
    ;;
esac

normalize_dir() {
  local p
  p="$(printf '%s' "$1" | tr -s '/')"
  while [[ "$p" == */./* ]]; do
    p="$(printf '%s' "$p" | sed 's|/\./|/|g')"
  done
  while :; do
    if [[ "$p" != "/" && "$p" == */ ]]; then
      p="${p%/}"
    elif [[ "$p" == */. ]]; then
      p="${p%/.}"
      [ -n "$p" ] || p="/"
    elif [[ "$p" == "./"* ]]; then
      p="${p#./}"
    else
      break
    fi
  done
  printf '%s' "$p"
}

NORM_DIR="$(normalize_dir "$REMOTE_DIR")"
case "$NORM_DIR" in
  ''|'.'|'/'|'~'|'$HOME'|'${HOME}'|'/home'|'/Users'|'/tmp'|'/private/tmp')
    echo "remote-gate.sh: refusing unsafe BLOOD_REMOTE_DIR '$REMOTE_DIR'." >&2
    exit 1
    ;;
esac

case "$NORM_DIR" in
  '$HOME/'*) DIR_REST="${NORM_DIR#\$HOME/}" ;;
  '${HOME}/'*) DIR_REST="${NORM_DIR#\$\{HOME\}/}" ;;
  *) DIR_REST="$NORM_DIR" ;;
esac
if [ -z "$DIR_REST" ] || (LC_ALL=C; case "$DIR_REST" in *[!A-Za-z0-9._/-]*) exit 0 ;; *) exit 1 ;; esac); then
  echo "remote-gate.sh: refusing BLOOD_REMOTE_DIR containing disallowed characters: $REMOTE_DIR" >&2
  exit 1
fi

EXPECTED_REF="${BLOOD_REF_OVERRIDE:-$BLOOD_REF}"
EXPECTED_PIN="$(printf 'blood=%s\npkgs=pkg/html,pkg/http,pkg/schedule,pkg/tls,pkg/verify' "$EXPECTED_REF")"
if [ ! -f "$ROOT/pkg/.pin" ] || [ "$(cat "$ROOT/pkg/.pin")" != "$EXPECTED_PIN" ]; then
  echo "remote-gate.sh: ./pkg/.pin missing or out of date; run ./scripts/bootstrap.sh first." >&2
  exit 1
fi

expand_home() {
  local val="$1"
  local home_dir="$2"
  case "$val" in
    '$HOME') printf '%s' "$home_dir" ;;
    '$HOME/'*) printf '%s' "$home_dir/${val#\$HOME/}" ;;
    '${HOME}') printf '%s' "$home_dir" ;;
    '${HOME}/'*) printf '%s' "$home_dir/${val#\$\{HOME\}/}" ;;
    *) printf '%s' "$val" ;;
  esac
}

RHOME=""
NEED_RHOME=0
case "$NORM_DIR" in '$HOME'|'$HOME/'*|'${HOME}'|'${HOME}/'*) NEED_RHOME=1 ;; esac
case "$REMOTE_BIN" in '$HOME'|'$HOME/'*|'${HOME}'|'${HOME}/'*) NEED_RHOME=1 ;; esac
case "$REMOTE_REC_DIR" in '$HOME'|'$HOME/'*|'${HOME}'|'${HOME}/'*) NEED_RHOME=1 ;; esac
if [ "$NEED_RHOME" -eq 1 ]; then
  RHOME="$(ssh "$REMOTE_HOST" 'printf %s "$HOME"')"
  while [[ "$RHOME" != "/" && "$RHOME" == */ ]]; do
    RHOME="${RHOME%/}"
  done
  if [ -z "$RHOME" ] || [ "$RHOME" = "/" ]; then
    echo "remote-gate.sh: could not determine a valid remote HOME on $REMOTE_HOST." >&2
    exit 1
  fi
fi

RPATH="$(normalize_dir "$(expand_home "$NORM_DIR" "$RHOME")")"
case "$RPATH" in
  ''|'.'|'/'|'/home'|'/Users'|'/tmp'|'/private/tmp')
    echo "remote-gate.sh: refusing unsafe resolved REMOTE_DIR '$REMOTE_DIR'." >&2
    exit 1
    ;;
esac
if [ -n "$RHOME" ] && [ "$RPATH" = "$RHOME" ]; then
  echo "remote-gate.sh: refusing REMOTE_DIR equal to remote HOME '$REMOTE_DIR'." >&2
  exit 1
fi

RPARENT="$(dirname -- "$RPATH")"
RBASE="$(basename -- "$RPATH")"
if [ -z "$RBASE" ] || [ "$RBASE" = "." ] || [ "$RBASE" = ".." ] || [ "$RBASE" = "/" ]; then
  echo "remote-gate.sh: refusing unsafe resolved REMOTE_DIR '$REMOTE_DIR'." >&2
  exit 1
fi
if [ "$RPARENT" = "/" ]; then
  RLOCK="/.${RBASE}.lock"
else
  RLOCK="${RPARENT}/.${RBASE}.lock"
fi

RBIN="$(expand_home "$REMOTE_BIN" "$RHOME")"
RREC=""
if [ -n "$REMOTE_REC_DIR" ]; then
  RREC="$(expand_home "$REMOTE_REC_DIR" "$RHOME")"
fi

Q_RPATH="$(printf '%q' "$RPATH")"
Q_RPARENT="$(printf '%q' "$RPARENT")"
Q_RLOCK="$(printf '%q' "$RLOCK")"
Q_RBIN="$(printf '%q' "$RBIN")"
Q_RREC="$(printf '%q' "$RREC")"
Q_CPU="$(printf '%q' "$BLOOD_CPU")"
TOKEN="$(uname -n | tr -cd 'A-Za-z0-9._-')-$$-$(date -u +%Y%m%dT%H%M%SZ)"
Q_TOKEN="$(printf '%q' "$TOKEN")"

LOCK_HELD=0
release_lock() {
  if [ "$LOCK_HELD" -eq 1 ]; then
    LOCK_HELD=0
    ssh "$REMOTE_HOST" "if [ -f $Q_RLOCK/owner ] && [ \"\$(cat -- $Q_RLOCK/owner 2>/dev/null)\" = $Q_TOKEN ]; then rm -rf -- $Q_RLOCK; fi" || true
  fi
}
trap 'exit 130' INT
trap 'exit 143' TERM
trap release_lock EXIT

LOCK_HELD=1
ssh "$REMOTE_HOST" "sh -s -- $Q_RPATH $Q_RPARENT $Q_RLOCK $Q_TOKEN $LOCK_TIMEOUT $Q_RREC" <<'EOF'
set -eu

rpath="$1"
rparent="$2"
rlock="$3"
token="$4"
lock_timeout="$5"
rrec="${6-}"
marker_name=".blood-ai-remote-workspace"
lock_owned=0

cleanup_lock() {
  if [ "$lock_owned" -eq 1 ]; then
    if [ -f "$rlock/owner" ] && [ "$(cat -- "$rlock/owner" 2>/dev/null || true)" = "$token" ]; then
      rm -rf -- "$rlock" || true
    fi
    lock_owned=0
  fi
}

fail() {
  printf 'remote-gate.sh: %s\n' "$1" >&2
  cleanup_lock
  exit "${2:-1}"
}

nl='
'

has_cntrl() {
  case "$1" in
    *"$nl"*) return 0 ;;
  esac
  (LC_ALL=C; export LC_ALL; case "$1" in *[[:cntrl:]]*) exit 0 ;; *) exit 1 ;; esac)
}

resolve_path() {
  p="$1"
  if command -v realpath >/dev/null 2>&1 && out="$(realpath -m -- "$p" 2>/dev/null && printf x)"; then
    out="${out%x}"
    out="${out%"$nl"}"
    if has_cntrl "$out"; then
      return 1
    fi
    printf '%s' "$out"
    return 0
  fi
  if command -v readlink >/dev/null 2>&1 && out="$(readlink -f -n -- "$p" 2>/dev/null && printf x)"; then
    out="${out%x}"
    if has_cntrl "$out"; then
      return 1
    fi
    printf '%s' "$out"
    return 0
  fi
  cur="$p"
  suffix=""
  while [ ! -d "$cur" ]; do
    if [ -e "$cur" ] || [ -L "$cur" ]; then
      return 1
    fi
    base="$(basename -- "$cur")"
    parent="$(dirname -- "$cur")"
    if [ "$parent" = "$cur" ]; then
      return 1
    fi
    if [ -z "$suffix" ]; then
      suffix="$base"
    else
      suffix="$base/$suffix"
    fi
    cur="$parent"
  done
  base_real="$(cd -- "$cur" && pwd -P && printf x)" || return 1
  base_real="${base_real%x}"
  base_real="${base_real%"$nl"}"
  if has_cntrl "$base_real"; then
    return 1
  fi
  if [ -z "$suffix" ]; then
    printf '%s' "$base_real"
  elif [ "$base_real" = "/" ]; then
    printf '/%s' "$suffix"
  else
    printf '%s/%s' "$base_real" "$suffix"
  fi
}

if [ -z "${HOME:-}" ]; then
  fail "remote HOME is unset or empty."
fi
real_home="$(resolve_path "$HOME")" || fail "could not resolve remote HOME."

is_forbidden() {
  case "$1" in
    ''|'/'|'/home'|'/Users'|'/tmp'|'/private/tmp'|"$HOME"|"$real_home") return 0 ;;
    *) return 1 ;;
  esac
}

lex_norm_abs() {
  old_ifs="$IFS"
  IFS=/
  set -f
  out=""
  for seg in $1; do
    case "$seg" in
      ''|'.') ;;
      '..')
        case "$out" in
          */*) out="${out%/*}" ;;
          *) out="" ;;
        esac
        ;;
      *) out="$out/$seg" ;;
    esac
  done
  set +f
  IFS="$old_ifs"
  if [ -z "$out" ]; then
    printf '/'
  else
    printf '%s' "$out"
  fi
}

is_unsafe_in_ws() {
  cand="$1"
  ws="$2"
  case "$cand" in
    "$ws/fixtures/recordings"|"$ws/fixtures/recordings/"*) return 1 ;;
    "$ws"|"$ws/"*) return 0 ;;
    *) return 1 ;;
  esac
}

# Reject a recordings path pointing inside, resolving inside, or traversing any unprotected entry
# (including intermediate symlinks reached via an external alias) of the remote workspace outside
# the protected fixtures/recordings subtree, before rsync --delete.
check_one_rec_dir() {
  ws_abs="$1"
  ws_real="$2"
  rec_spec="$3"
  rec_label="$4"
  case "$rec_spec" in
    /*)
      rec_raw="$rec_spec"
      rec_lex="$(lex_norm_abs "$rec_spec")"
      ;;
    *)
      rec_raw="$ws_abs/$rec_spec"
      rec_lex="$(lex_norm_abs "$ws_abs/$rec_spec")"
      ;;
  esac
  if is_unsafe_in_ws "$rec_lex" "$ws_abs" || is_unsafe_in_ws "$rec_lex" "$ws_real"; then
    fail "refusing $rec_label inside remote workspace (rsync --delete only protects fixtures/recordings): $rec_spec"
  fi
  walk_cur=""
  walk_rem="$rec_raw"
  walk_hops=0
  while [ -n "$walk_rem" ]; do
    case "$walk_rem" in
      /*)
        walk_rem="${walk_rem#/}"
        continue
        ;;
      */*)
        walk_seg="${walk_rem%%/*}"
        walk_rem="${walk_rem#*/}"
        ;;
      *)
        walk_seg="$walk_rem"
        walk_rem=""
        ;;
    esac
    case "$walk_seg" in
      ''|'.') continue ;;
      '..')
        case "$walk_cur" in
          */*) walk_cur="${walk_cur%/*}" ;;
          *) walk_cur="" ;;
        esac
        continue
        ;;
    esac
    walk_entry="$walk_cur/$walk_seg"
    if [ "$walk_entry" = "$ws_real/fixtures" ]; then
      if [ -L "$walk_entry" ]; then
        fail "refusing $rec_label traversing symlinked fixtures directory inside remote workspace: $rec_spec"
      fi
    elif [ "$walk_entry" != "$ws_real" ] && is_unsafe_in_ws "$walk_entry" "$ws_real"; then
      fail "refusing $rec_label inside remote workspace (rsync --delete only protects fixtures/recordings): $rec_spec"
    fi
    if [ -L "$walk_entry" ]; then
      walk_hops=$((walk_hops + 1))
      if [ "$walk_hops" -gt 40 ]; then
        fail "could not resolve $rec_label (too many symlink levels): $rec_spec"
      fi
      # Use -n with a sentinel: BSD/macOS readlink omits its delimiter when the target
      # already ends in a newline, and command substitution strips trailing newlines.
      walk_link="$(readlink -n -- "$walk_entry" && printf x)" || fail "could not read symlink while resolving $rec_label: $rec_spec"
      walk_link="${walk_link%x}"
      [ -n "$walk_link" ] || fail "could not resolve empty symlink for $rec_label: $rec_spec"
      if has_cntrl "$walk_link"; then
        fail "refusing $rec_label with symlink target containing newline or control characters: $rec_spec"
      fi
      case "$walk_link" in
        /*) walk_cur="" ;;
      esac
      if [ -n "$walk_rem" ]; then
        walk_rem="$walk_link/$walk_rem"
      else
        walk_rem="$walk_link"
      fi
    else
      walk_cur="$walk_entry"
    fi
  done
  if [ -z "$walk_cur" ]; then
    walk_final="/"
  else
    walk_final="$walk_cur"
  fi
  if is_unsafe_in_ws "$walk_final" "$ws_real"; then
    fail "refusing $rec_label resolving inside remote workspace (rsync --delete only protects fixtures/recordings): $rec_spec"
  fi
}

check_rec_dir() {
  ws_raw="$1"
  ws_real="$2"
  case "$ws_raw" in
    /*) ws_abs="$(lex_norm_abs "$ws_raw")" ;;
    *) ws_abs="$(lex_norm_abs "$HOME/$ws_raw")" ;;
  esac
  if [ -n "$rrec" ]; then
    check_one_rec_dir "$ws_abs" "$ws_real" "$rrec" "BLOOD_REMOTE_RECORDINGS_DIR"
  fi
  check_one_rec_dir "$ws_abs" "$ws_real" "fixtures/recordings" "default fixtures/recordings"
}

if [ -L "$rpath" ] && [ ! -d "$rpath" ]; then
  fail "refusing symlink target that does not resolve to a directory: $rpath"
fi
if [ -e "$rpath" ] && [ ! -d "$rpath" ]; then
  fail "refusing target path that exists and is not a directory: $rpath"
fi
resolved="$(resolve_path "$rpath")" || fail "could not resolve target directory: $rpath"
if is_forbidden "$rpath" || is_forbidden "$resolved"; then
  fail "refusing to sync with --delete into protected directory: $resolved"
fi
check_rec_dir "$rpath" "$resolved"

mkdir -p -- "$rparent"
i=0
while ! mkdir -- "$rlock" 2>/dev/null; do
  if [ "$i" -ge "$lock_timeout" ]; then
    fail "timed out waiting for $rlock" 73
  fi
  i=$((i + 1))
  sleep 1
done
lock_owned=1
printf '%s\n' "$token" > "$rlock/owner"

if [ -L "$rpath" ] && [ ! -d "$rpath" ]; then
  fail "refusing symlink target that does not resolve to a directory: $rpath"
fi
if [ -e "$rpath" ] && [ ! -d "$rpath" ]; then
  fail "refusing target path that exists and is not a directory: $rpath"
fi
resolved="$(resolve_path "$rpath")" || fail "could not resolve target directory: $rpath"
if is_forbidden "$rpath" || is_forbidden "$resolved"; then
  fail "refusing to sync with --delete into protected directory: $resolved"
fi
check_rec_dir "$rpath" "$resolved"

marker="$rpath/$marker_name"
if [ -d "$rpath" ]; then
  if [ -f "$marker" ] && [ ! -L "$marker" ]; then
    :
  elif [ -L "$marker" ] || [ -e "$marker" ]; then
    fail "ownership marker exists but is not a regular file: $marker"
  else
    entries="$(ls -A -- "$rpath" && printf x)" || fail "could not list target directory: $resolved"
    if [ "$entries" = "x" ]; then
      touch -- "$marker"
    else
      fail "refusing to sync with --delete into non-empty directory without $marker_name: $resolved. Point BLOOD_REMOTE_DIR at a dedicated empty directory, or verify the contents and run 'touch \"$resolved/$marker_name\"' on the remote host if it is an existing blood-ai workspace."
    fi
  fi
else
  mkdir -p -- "$rpath"
  resolved="$(resolve_path "$rpath")" || fail "could not resolve created directory: $rpath"
  if is_forbidden "$resolved"; then
    fail "refusing to sync with --delete into protected directory: $resolved"
  fi
  touch -- "$marker"
fi
EOF

RSYNC_ARGS=(-az --checksum --delete)
RSYNC_DST="$Q_RPATH"
case "$(rsync --help 2>&1 || true)" in
  *--secluded-args*|*--protect-args*)
    RSYNC_ARGS+=(-s)
    RSYNC_DST="$RPATH"
    ;;
esac

rsync "${RSYNC_ARGS[@]}" \
  --filter='P .blood-ai-remote-workspace' \
  --filter='P /fixtures' \
  --filter='P /fixtures/recordings' \
  --filter='P /fixtures/recordings/**' \
  --exclude '/fixtures/recordings' \
  --exclude '.git' \
  --exclude '.env.local' \
  --exclude '.blood' \
  --exclude '.build' \
  --exclude '.pkg.lock' \
  --exclude '.pkg.tmp.*' \
  --exclude '.pkg.old.*' \
  --exclude 'target' \
  --exclude '__pycache__' \
  --exclude '*.pyc' \
  --exclude '*.db' \
  --exclude '*.db-wal' \
  --exclude '*.db-shm' \
  --exclude '*.db.lock' \
  "$ROOT/" "$REMOTE_HOST:$RSYNC_DST/"

if [ "$#" -eq 0 ]; then
  exit 0
fi

EXPECTED_VER="${BLOOD_TAG#v}"
VER_LINE="$(ssh "$REMOTE_HOST" "$Q_RBIN --version" | head -n 1 | tr -d '\r')"
ACTUAL_VER=""
if [[ "$VER_LINE" =~ ^blood[[:space:]]+v?([0-9A-Za-z._-]+)([[:space:]]|$) ]]; then
  ACTUAL_VER="${BASH_REMATCH[1]}"
fi
if [ "$ACTUAL_VER" != "$EXPECTED_VER" ]; then
  echo "remote-gate.sh: compiler version mismatch on $REMOTE_HOST: expected $EXPECTED_VER, got '$VER_LINE'." >&2
  exit 1
fi

REMOTE_ENV="BLOOD_CPU=$Q_CPU"
if [ -n "$RREC" ]; then
  REMOTE_ENV+=" BLOOD_AI_RECORDINGS_DIR=$(printf '%q' "$RREC")"
fi
CMD="cd -- $Q_RPATH && $REMOTE_ENV $Q_RBIN --db .blood/store --no-color"
for arg in "$@"; do
  CMD+=" $(printf '%q' "$arg")"
done
ssh "$REMOTE_HOST" "$CMD"
