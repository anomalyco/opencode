#!/usr/bin/env bash
# stage-windows-helpers.sh <download dir> <work dir>: validates the exact allowlisted set of Windows
# helper executables from build-windows-helpers and copies them into <work dir> for Authenticode signing.
. "$(dirname "$0")/lib.sh"

in=$(posix "$1") work=$(posix "$2")
src="$in/build-windows-helpers"
[ -d "$src" ] || die "Missing build-windows-helpers artifact"

expected=$(cat <<'EOF'
opencode-pty/win32-arm64/opencode-pty.exe
opencode-pty/win32-x64/opencode-pty.exe
ripgrep/win32-arm64/rg.exe
ripgrep/win32-x64/rg.exe
EOF
)

if [ -n "$(find "$src" -type l)" ]; then
  die "build-windows-helpers must not contain symlinks"
fi

actual=$(cd "$src" && find . -type f ! -name SHA256SUMS | sed 's|^\./||' | LC_ALL=C sort)
[ "$actual" = "$expected" ] || die "Unexpected files in build-windows-helpers: $actual"

rm -rf "$work"
mkdir -p "$work"
while IFS= read -r rel; do
  file="$src/$rel"
  test -s "$file" || die "Empty helper executable: $rel"
  magic=$(od -An -tx1 -N2 "$file" | tr -d ' \n')
  [ "$magic" = "4d5a" ] || die "Not a Windows PE executable: $rel (magic=$magic)"
  mkdir -p "$work/$(dirname "$rel")"
  cp "$file" "$work/$rel"
done <<< "$expected"
