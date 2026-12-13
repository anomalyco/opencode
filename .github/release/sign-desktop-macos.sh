#!/usr/bin/env bash
# sign-desktop-macos.sh <unsigned.app.zip> <out dir> <arch>: validates zip entry safety,
# tree safety (no special files or escaping/broken symlinks), and strict Mach-O allowlist,
# signs OpenCode.app (latest) or OpenCode Dev.app (dev/pr) inside-out with Developer ID
# identity from build.keychain (hardened runtime, secure timestamp, desktop-cli.plist on
# bundled opencode-cli, desktop.plist on the app), notarizes and staples it, then writes:
#   opencode-desktop-mac-<arch>.tar.zst  (preferred auto-updater archive, xattrs stripped)
#   opencode-desktop-mac-<arch>.zip      (Electron/legacy auto-updater archive)
#   opencode-desktop-mac-<arch>.dmg      (APFS ULFO DMG with /Applications link; signed, notarized, stapled)
# Dry runs sign ad-hoc and skip notarization and stapling.
. "$(dirname "$0")/lib.sh"

input=${1:?Usage: sign-desktop-macos.sh <unsigned.app.zip> <out dir> <arch>}
out=${2:?Usage: sign-desktop-macos.sh <unsigned.app.zip> <out dir> <arch>}
arch=${3:?Usage: sign-desktop-macos.sh <unsigned.app.zip> <out dir> <arch>}

[[ "$arch" = arm64 || "$arch" = x64 ]] || die "Unsupported macOS desktop architecture: $arch"
expected_cpu=$([ "$arch" = arm64 ] && echo arm64 || echo x86_64)

case "${OPENCODE_CHANNEL:?Missing OPENCODE_CHANNEL}" in
  latest)
    app_name="OpenCode"
    bundle_id="ai.opencode.desktop"
    ;;
  dev | pr)
    app_name="OpenCode Dev"
    bundle_id="ai.opencode.desktop.dev"
    ;;
  *)
    die "Unsupported OPENCODE_CHANNEL for macOS desktop signing: $OPENCODE_CHANNEL"
    ;;
esac

command -v zstd > /dev/null || die "zstd is required to create opencode-desktop-mac-$arch.tar.zst."
command -v python3 > /dev/null || die "python3 is required to validate $input."

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$out"

zip="$out/opencode-desktop-mac-$arch.zip"
tar_zst="$out/opencode-desktop-mac-$arch.tar.zst"
dmg="$out/opencode-desktop-mac-$arch.dmg"

# Pre-extract zip validation: reject zip-slip, backslashes, symlinks, and entries outside <app_name>.app/.
python3 - "$input" "$app_name.app" <<'PY' || die "Refusing unsafe macOS build archive: $input"
import sys, zipfile

archive, root_app = sys.argv[1], sys.argv[2]
prefix = root_app + "/"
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
            and name != "__MACOSX/._" + root_app
            and not name.startswith("__MACOSX/" + prefix)
        ):
            raise SystemExit(f"unexpected zip entry outside {root_app}: {name!r}")
PY

/usr/bin/ditto -x -k --norsrc "$input" "$work/unpacked"
rm -rf "$work/unpacked/__MACOSX"
app="$work/unpacked/$app_name.app"
if [ ! -d "$app" ] || [ -L "$app" ] || [ "$(find "$work/unpacked" -mindepth 1 -maxdepth 1 | wc -l | tr -d ' ')" != 1 ]; then
  die "The macOS build archive must hold exactly $app_name.app."
fi

# Verify tree safety: no special files, no symlinks (absolute, broken, or escaping).
special=$(find "$app" ! -type d ! -type f)
[ -z "$special" ] || die "$app_name.app contains unexpected symlinks or special files: $special"

[ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$app/Contents/Info.plist")" = "$bundle_id" ] ||
  die "$app_name.app has the wrong bundle identifier (expected $bundle_id)."
[ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$app/Contents/Info.plist")" = "$OPENCODE_VERSION" ] ||
  die "$app_name.app is not version $OPENCODE_VERSION."

# Strict Mach-O allowlist: only the main executable, optional bundled opencode-cli, and direct
# Contents/Frameworks/*.dylib layers. Any unexpected Mach-O aborts the release.
found=$(cd "$app" && find . -type f -exec sh -c 'file -b "$1" | grep -q Mach-O && printf "%s\n" "${1#./}"' _ {} \; | LC_ALL=C sort)
grep -Fxq Contents/MacOS/opencode-desktop <<< "$found" || die "$app_name.app has no Contents/MacOS/opencode-desktop."
dylibs=()
bundled_cli=""
unexpected=""
while IFS= read -r path; do
  case "$path" in
    Contents/MacOS/opencode-desktop) ;;
    Contents/Resources/opencode-cli) bundled_cli="$path" ;;
    Contents/Frameworks/*.dylib)
      if [ "${path#Contents/Frameworks/}" = "${path##*/}" ]; then dylibs+=("$path"); else unexpected+=" $path"; fi
      ;;
    *) unexpected+=" $path" ;;
  esac
done <<< "$found"
[ -z "$unexpected" ] || die "Unexpected Mach-O code in $app_name.app:$unexpected"

while IFS= read -r rel; do
  actual_cpu=$(lipo -archs "$app/$rel")
  [ "$actual_cpu" = "$expected_cpu" ] ||
    die "$rel has Mach-O architecture '$actual_cpu', expected '$expected_cpu' for macos-$arch."
done <<< "$found"

identity=-
sign_args=(--timestamp=none)
notary_key=""
if ! dry_run; then
  identity=$(security find-identity -v -p codesigning build.keychain | sed -n 's/.*"\(Developer ID Application:.*\)"/\1/p' | head -n 1)
  [ -n "$identity" ] || die "Developer ID Application identity not found in build.keychain."
  [ -n "${APPLE_NOTARY_KEY_ID:-}" ] || die "APPLE_NOTARY_KEY_ID is required to notarize macOS desktop."
  [ -n "${APPLE_NOTARY_ISSUER_ID:-}" ] || die "APPLE_NOTARY_ISSUER_ID is required to notarize macOS desktop."
  [ -n "${APPLE_NOTARY_KEY:-}" ] || die "APPLE_NOTARY_KEY is required to notarize macOS desktop."
  notary_key="$work/notary.p8"
  (umask 077 && printf '%s\n' "$APPLE_NOTARY_KEY" > "$notary_key")
  sign_args=(--timestamp --keychain build.keychain)
fi

sign() {
  codesign --force --options runtime "${sign_args[@]}" --sign "$identity" "$@"
}

notarize() {
  if dry_run; then return 0; fi
  local archive=$1 out_json="$work/notary.json" id status
  xcrun notarytool submit "$archive" \
    --key "$notary_key" \
    --key-id "$APPLE_NOTARY_KEY_ID" \
    --issuer "$APPLE_NOTARY_ISSUER_ID" \
    --wait \
    --timeout 45m \
    --output-format json > "$out_json"
  cat "$out_json"
  id=$(jq -r '.id // empty' "$out_json")
  status=$(jq -r '.status // empty' "$out_json")
  if [ "$status" != Accepted ]; then
    if [ -n "$id" ]; then
      xcrun notarytool log "$id" \
        --key "$notary_key" \
        --key-id "$APPLE_NOTARY_KEY_ID" \
        --issuer "$APPLE_NOTARY_ISSUER_ID" >&2 || true
    fi
    die "Apple notarization was not Accepted (status='$status', id='$id')."
  fi
}

# Inside out: every dylib first (no entitlements), then bundled Bun CLI (allow-jit +
# disable-library-validation for bun-pty), then the app itself (audio-input).
for lib in ${dylibs[@]+"${dylibs[@]}"}; do
  sign "$app/$lib"
done
if [ -n "$bundled_cli" ]; then
  sign --entitlements "$release_dir/entitlements/desktop-cli.plist" "$app/$bundled_cli"
fi
sign --entitlements "$release_dir/entitlements/desktop.plist" "$app"
codesign --verify --deep --strict --verbose=2 "$app"

if ! dry_run; then
  /usr/bin/ditto -c -k --norsrc --keepParent "$app" "$work/notarize.zip"
  notarize "$work/notarize.zip"
  xcrun stapler staple "$app"
  xcrun stapler validate "$app"
fi

rm -f "$zip" "$tar_zst" "$dmg"
/usr/bin/ditto -c -k --norsrc --keepParent "$app" "$zip"
# Strip macOS extended attributes / AppleDouble ._ files so codesign --verify --deep --strict
# and xcrun stapler validate stay identical across .tar.zst, .zip, and .dmg.
COPYFILE_DISABLE=1 /usr/bin/tar --format paxr --no-xattrs --no-mac-metadata -C "$work/unpacked" -cf - "$app_name.app" | zstd -T0 -19 -q -o "$tar_zst"

mkdir "$work/staging"
/usr/bin/ditto "$app" "$work/staging/$app_name.app"
ln -s /Applications "$work/staging/Applications"
hdiutil create -quiet -fs APFS -format ULFO -volname "$app_name" -srcfolder "$work/staging" "$dmg"
if ! dry_run; then
  codesign --force --timestamp --keychain build.keychain --sign "$identity" "$dmg"
  notarize "$dmg"
  xcrun stapler staple "$dmg"
  xcrun stapler validate "$dmg"
fi
ls -lh "$out"
