#!/usr/bin/env bash
# check-cargogit.sh [Cargo.lock] [nix/hashes.json]: fails unless every unique `source = "git+..."`
# revision under [[package]] in packages/desktop/Cargo.lock has a valid, non-fakeHash SRI sha256
# entry in nix/hashes.json's `.desktop.cargoGit`, using the exact ID normalization in
# nix/desktop.nix. Uses bash, grep and jq only.
set -euo pipefail

lock=${1:-packages/desktop/Cargo.lock}
hashes=${2:-nix/hashes.json}
sri_re='^sha256-[A-Za-z0-9+/]{42}[AEIMQUYcgkosw048]=$'
fake_hash='sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA='
rev_re='^[0-9a-f]{40}$'

for f in "$lock" "$hashes"; do
  if [ -L "$f" ] || ! [[ -f "$f" && -r "$f" && -s "$f" ]]; then
    echo "::error::$f: must be a readable, non-empty regular file" >&2
    exit 1
  fi
done

jq -e '.desktop.cargoGit | type == "object"' "$hashes" > /dev/null 2>&1 || {
  echo "::error::$hashes: missing .desktop.cargoGit object" >&2
  exit 1
}

matches_file=$(mktemp)
trap 'rm -f "$matches_file"' EXIT
grep_status=0
grep -nE '^[[:space:]]*(\[|source[[:space:]]*=[[:space:]]*"git\+)' "$lock" > "$matches_file" || grep_status=$?
if [ "$grep_status" -gt 1 ]; then
  echo "::error::$lock: grep failed with exit code $grep_status" >&2
  exit "$grep_status"
fi

# Match nix/desktop.nix: scan [[package]] `source = "git+..."` in file order, group by commit SHA
# (keeping the first entry's normalized URL when multiple spellings share a SHA), and normalize:
# strip `git+`, `#...`, `?...`, then one trailing `/`, then one trailing `.git`.
declare -A seen_rev=()
ids=()
missing=()
bad_hash=()
in_package=0
package_count=0

while IFS=: read -r line_no line; do
  line=${line%$'\r'}
  if [[ "$line" =~ ^[[:space:]]*\[\[package\]\][[:space:]]*$ ]]; then
    in_package=1
    package_count=$((package_count + 1))
    continue
  fi
  if [[ "$line" =~ ^[[:space:]]*\[ ]]; then
    in_package=0
    continue
  fi
  [ "$in_package" -eq 1 ] || continue
  if [[ "$line" =~ ^[[:space:]]*source[[:space:]]*=[[:space:]]*\"(git\+[^\"]+)\"[[:space:]]*$ ]]; then
    source="${BASH_REMATCH[1]}"
    if [[ "$source" != *#* ]]; then
      echo "::error::$lock:$line_no: git source missing #<rev> fragment: $source" >&2
      exit 1
    fi
    rev="${source##*#}"
    if [[ ! "$rev" =~ $rev_re ]]; then
      echo "::error::$lock:$line_no: git source has non-40-hex revision '$rev': $source" >&2
      exit 1
    fi
    if [ -n "${seen_rev[$rev]+x}" ]; then
      continue
    fi
    seen_rev[$rev]=1
    raw="${source#git+}"
    raw="${raw%%#*}"
    raw="${raw%%\?*}"
    repo="${raw%/}"
    repo="${repo%.git}"
    id="${repo}#${rev}"
    ids+=("$id")
    val="$(jq -r --arg id "$id" '.desktop.cargoGit[$id] // empty' "$hashes")"
    if [ -z "$val" ]; then
      missing+=("$id")
    elif [ "$val" = "$fake_hash" ]; then
      bad_hash+=("$id=lib.fakeHash")
    elif [[ ! "$val" =~ $sri_re ]]; then
      bad_hash+=("$id=$val")
    fi
  fi
done < "$matches_file"

if [ "$package_count" -eq 0 ]; then
  echo "::error::$lock: contains no [[package]] entries" >&2
  exit 1
fi

if [ "${#missing[@]}" -gt 0 ] || [ "${#bad_hash[@]}" -gt 0 ]; then
  {
    echo "::error::$hashes is missing fresh .desktop.cargoGit hashes for $lock"
    for id in "${missing[@]}"; do
      echo "  missing: $id"
    done
    for entry in "${bad_hash[@]}"; do
      echo "  invalid SRI hash: $entry"
    done
    echo "Merge the open bot/nix-hashes PR (e.g. #70812) or dispatch .github/workflows/bot-nix-hashes.yml on dev before tagging a release."
  } >&2
  exit 1
fi

echo "$hashes: all ${#ids[@]} desktop cargoGit revision(s) present and valid"
