#!/usr/bin/env bash
# sign-office-engine-macos.sh <unsigned.zip> <out dir> [arch]:
# Verifies an unsigned `OpenCode Office Engine.app` bundle against an exact regular-file and
# Mach-O allowlist, signs it with Developer ID identity from build.keychain (hardened runtime,
# secure timestamp), notarizes and staples it, and writes:
#   <out dir>/OpenCode-Office-Engine-<OFFICE_VERSION>-macos-<arch>.zip
# Dry runs sign ad-hoc and skip notarization and stapling.
. "$(dirname "$0")/lib.sh"

input=${1:?Usage: sign-office-engine-macos.sh <unsigned.zip> <out dir> [arch]}
out=${2:?Usage: sign-office-engine-macos.sh <unsigned.zip> <out dir> [arch]}
arch=${3:-arm64}

[[ "$arch" = arm64 || "$arch" = x64 ]] || die "Unsupported macOS office engine architecture '$arch'."
expected_cpu=$([ "$arch" = arm64 ] && echo arm64 || echo x86_64)
[[ "${OFFICE_VERSION:-}" =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ ]] ||
  die "OFFICE_VERSION must be X.Y.Z.R, got '${OFFICE_VERSION:-}'."

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

python3 - "$input" "OpenCode Office Engine.app" <<'PY' || die "Refusing unsafe macOS office-engine archive: $input"
import sys, zipfile

archive, root_name = sys.argv[1], sys.argv[2]
prefix = root_name + "/"
with zipfile.ZipFile(archive, "r") as zf:
    infos = zf.infolist()
    if not infos:
        raise SystemExit("empty zip archive")
    for info in infos:
        name = info.filename
        if not name or name.startswith("/") or "\\" in name or ".." in name.split("/"):
            raise SystemExit(f"unsafe zip entry path: {name!r}")
        if (info.external_attr >> 16) & 0o170000 == 0o120000:
            raise SystemExit(f"disallowed symlink zip entry: {name!r}")
        if (
            name != prefix
            and not name.startswith(prefix)
            and name != "__MACOSX/"
            and name != "__MACOSX/._" + root_name
            and not name.startswith("__MACOSX/" + prefix)
        ):
            raise SystemExit(f"unexpected zip entry outside {root_name}: {name!r}")
PY

/usr/bin/ditto -x -k --norsrc "$input" "$work/unpacked"
rm -rf "$work/unpacked/__MACOSX"
app="$work/unpacked/OpenCode Office Engine.app"
if [ ! -d "$app" ] || [ -L "$app" ] || [ "$(find "$work/unpacked" -mindepth 1 -maxdepth 1 | wc -l | tr -d ' ')" != 1 ]; then
  die "The macOS office engine build archive must hold exactly OpenCode Office Engine.app."
fi

plist="$app/Contents/Info.plist"
[ -f "$plist" ] && [ ! -L "$plist" ] || die "Missing Info.plist: $plist"
[ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$plist")" = "co.anomaly.opencode.office-engine" ] ||
  die "$plist has unexpected CFBundleIdentifier."
[ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$plist")" = "opencode-office-engine" ] ||
  die "$plist has unexpected CFBundleExecutable."
[ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$plist")" = "$OFFICE_VERSION" ] ||
  die "$plist CFBundleShortVersionString is not $OFFICE_VERSION."
[ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleVersion' "$plist")" = "$OFFICE_VERSION" ] ||
  die "$plist CFBundleVersion is not $OFFICE_VERSION."

special=$(find "$app" ! -type d ! -type f)
[ -z "$special" ] || die "Bundle contains unexpected links or special files: $special"

expected_files=$(printf '%s\n' 'Contents/Info.plist' 'Contents/MacOS/opencode-office-engine' | LC_ALL=C sort)
found_files=$(
  cd "$app" || exit 1
  find . -type f -print | sed 's|^\./||' | LC_ALL=C sort
)
if [ "$found_files" != "$expected_files" ]; then
  diff_out=$(diff <(printf '%s\n' "$expected_files") <(printf '%s\n' "$found_files") || true)
  die "Unexpected file set in OpenCode Office Engine.app: $diff_out"
fi

expected_macho="Contents/MacOS/opencode-office-engine"
found_macho=$(
  cd "$app" || exit 1
  find . -type f -print0 | while IFS= read -r -d '' f; do
    if file -b "$f" | grep -q 'Mach-O'; then
      printf '%s\n' "${f#./}"
    fi
  done | LC_ALL=C sort
)
[ "$found_macho" = "$expected_macho" ] || die "Unexpected Mach-O code in OpenCode Office Engine.app: $found_macho"
actual_cpu=$(lipo -archs "$app/$expected_macho")
[ "$actual_cpu" = "$expected_cpu" ] || die "$expected_macho has arch '$actual_cpu', expected '$expected_cpu'."
echo "ok - verified OpenCode Office Engine.app $OFFICE_VERSION ($arch; 2 allowlisted files, 1 Mach-O)"

identity=-
sign_args=(--timestamp=none)
notary_key=""
if ! dry_run; then
  identity=$(security find-identity -v -p codesigning build.keychain | sed -n 's/.*"\(Developer ID Application:.*\)"/\1/p' | head -n 1)
  [ -n "$identity" ] || die "Developer ID Application identity not found in build.keychain."
  [ -n "${APPLE_NOTARY_KEY_ID:-}" ] || die "APPLE_NOTARY_KEY_ID is required to notarize the macOS office engine."
  [ -n "${APPLE_NOTARY_ISSUER_ID:-}" ] || die "APPLE_NOTARY_ISSUER_ID is required to notarize the macOS office engine."
  [ -n "${APPLE_NOTARY_KEY:-}" ] || die "APPLE_NOTARY_KEY is required to notarize the macOS office engine."
  notary_key="$work/notary.p8"
  (umask 077 && printf '%s\n' "$APPLE_NOTARY_KEY" > "$notary_key")
  sign_args=(--timestamp --keychain build.keychain)
fi

codesign --force --options runtime "${sign_args[@]}" --sign "$identity" "$app"
codesign --verify --deep --strict --verbose=2 "$app"

if ! dry_run; then
  /usr/bin/ditto -c -k --norsrc --keepParent "$app" "$work/notarize.zip"
  xcrun notarytool submit "$work/notarize.zip" \
    --key "$notary_key" \
    --key-id "$APPLE_NOTARY_KEY_ID" \
    --issuer "$APPLE_NOTARY_ISSUER_ID" \
    --wait \
    --timeout 45m --output-format json > "$work/notary.json"
  cat "$work/notary.json"
  [ "$(jq -r '.status // empty' "$work/notary.json")" = Accepted ] || die "Apple notarization for office engine was not Accepted."
  xcrun stapler staple "$app"
  xcrun stapler validate "$app"
fi

mkdir -p "$out"
zip="$out/OpenCode-Office-Engine-$OFFICE_VERSION-macos-$arch.zip"
rm -f "$zip"
/usr/bin/ditto -c -k --norsrc --keepParent "$app" "$zip"
ls -lh "$zip"
