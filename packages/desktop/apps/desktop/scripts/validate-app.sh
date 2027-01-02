#!/bin/sh
# Checks a signed OpenCode.app / OpenCode Dev.app: its Info.plist, --version output, Developer ID
# signature, URL scheme, local-network usage text, stable's icon assets, signing team, hardened
# runtime, and entitlements.
#   apps/desktop/scripts/validate-app.sh "<App.app>" <version> <channel>
set -eu

[ "$#" -eq 3 ] || { echo "Usage: $0 <App.app> <version> <channel>" >&2; exit 1; }
bundle=$1
version=$2
channel=$3
case "$channel" in
  stable)
    default_name=OpenCode
    default_exe=OpenCode
    default_id=ai.opencode.desktop
    default_scheme=opencode
    default_squirrel=1
    default_legacy_trampoline=0
    ;;
  dev)
    default_name="OpenCode Dev"
    default_exe="OpenCode Dev"
    default_id=ai.opencode.desktop.dev
    default_scheme=opencode
    default_squirrel=1
    default_legacy_trampoline=1
    ;;
  beta)
    default_name="OpenCode (Rune) Beta"
    default_exe=opencode-desktop
    default_id=anomaly.opencode-rune.beta
    default_scheme=opencode-rune-beta
    default_squirrel=0
    default_legacy_trampoline=0
    ;;
  *)
    default_name="OpenCode Dev"
    default_exe=opencode-desktop
    default_id=ai.opencode.desktop.local
    default_scheme=opencode-local
    default_squirrel=0
    default_legacy_trampoline=0
    ;;
esac
expected_name=${OPENCODE_RUNE_APP_NAME:-$default_name}
expected_exe=${OPENCODE_RUNE_EXECUTABLE:-$default_exe}
expected_id=${OPENCODE_RUNE_BUNDLE_ID:-$default_id}
expected_scheme=${OPENCODE_RUNE_URL_SCHEME:-$default_scheme}
expect_squirrel=${OPENCODE_RUNE_SQUIRREL_BRIDGE:-$default_squirrel}
expect_legacy_trampoline=${OPENCODE_RUNE_LEGACY_MACOS_TRAMPOLINE:-$default_legacy_trampoline}
team_id=${SEER_TEAM_ID:?Set SEER_TEAM_ID to the Apple Developer signing team}
plist="$bundle/Contents/Info.plist"

fail() {
  echo "$expected_name.app validation failed: $*" >&2
  exit 1
}

plist_value() {
  /usr/libexec/PlistBuddy -c "Print :$1" "$plist"
}

[ -d "$bundle" ] || fail "$bundle does not exist"
[ "$(basename "$bundle")" = "$expected_name.app" ] || fail "expected $expected_name.app, found $(basename "$bundle")"
[ "$(plist_value CFBundleIdentifier)" = "$expected_id" ] || fail "wrong bundle identifier"
[ "$(plist_value CFBundleExecutable)" = "$expected_exe" ] || fail "wrong executable name"
[ "$(plist_value CFBundleName)" = "$expected_name" ] || fail "wrong bundle name"
[ "$(plist_value CFBundleShortVersionString)" = "$version" ] || fail "wrong version"
plist_value NSMicrophoneUsageDescription > /dev/null || fail "no microphone usage description"
[ -n "$(plist_value NSLocalNetworkUsageDescription 2>/dev/null)" ] || fail "no local network usage description"
plist_value CFBundleURLTypes:0:CFBundleURLSchemes 2>/dev/null | sed 's/^[[:space:]]*//;s/[[:space:]]*$//' | grep -Fxq "$expected_scheme" || fail "URL schemes do not include $expected_scheme"
# Stable's Liquid Glass icon (build-app.sh), unless the build was given another icon.
if [ "$channel" = stable ] && [ -z "${OPENCODE_RUNE_ICON:-}" ]; then
  [ -n "$(plist_value CFBundleIconName 2>/dev/null)" ] || fail "no icon name"
  [ -s "$bundle/Contents/Resources/Assets.car" ] || fail "Assets.car is missing or empty"
fi
exe="$bundle/Contents/MacOS/$expected_exe"
[ -x "$exe" ] || fail "packaged executable is missing"
[ "$(lipo -archs "$exe")" = "$(uname -m)" ] || fail "packaged executable does not match the native verify runner"
[ "$("$exe" --version)" = "opencode-rune $version ($channel)" ] || fail "$expected_exe --version is not $version ($channel)"

codesign --verify --deep --strict --verbose=2 "$bundle"
# Every library of the bundle: the hardened runtime loads one only with the app's own team's signature.
for code in "$bundle"/Contents/Frameworks/*.dylib; do
  [ -f "$code" ] || continue
  [ "$(lipo -archs "$code")" = "$(uname -m)" ] || fail "${code##*/} does not match the native verify runner"
  codesign -d --verbose=4 "$code" 2>&1 | grep -Fq "TeamIdentifier=$team_id" || fail "${code##*/} is not signed by the app's team"
done
squirrel_fw="$bundle/Contents/Frameworks/Squirrel.framework"
if [ "$expect_squirrel" = 1 ]; then
  [ -d "$squirrel_fw" ] || fail "Squirrel.framework is missing"
fi
if [ -d "$squirrel_fw" ]; then
  squirrel_dylib="$squirrel_fw/Versions/A/Squirrel"
  shipit_bin="$squirrel_fw/Versions/A/Resources/ShipIt"
  [ -L "$squirrel_fw/Versions/Current" ] && [ "$(readlink "$squirrel_fw/Versions/Current")" = A ] || fail "Squirrel.framework/Versions/Current symlink is missing or invalid"
  [ -L "$squirrel_fw/Resources" ] && [ "$(readlink "$squirrel_fw/Resources")" = Versions/Current/Resources ] || fail "Squirrel.framework/Resources symlink is missing or invalid"
  [ -L "$squirrel_fw/Squirrel" ] && [ "$(readlink "$squirrel_fw/Squirrel")" = Versions/Current/Squirrel ] || fail "Squirrel.framework/Squirrel symlink is missing or invalid"
  [ -x "$squirrel_dylib" ] || fail "Squirrel.framework binary is missing"
  [ -x "$shipit_bin" ] && [ -x "$squirrel_fw/Resources/ShipIt" ] || fail "Squirrel.framework ShipIt shim is missing"
  [ "$(lipo -archs "$squirrel_dylib")" = "$(uname -m)" ] || fail "Squirrel.framework binary does not match the native verify runner"
  [ "$(lipo -archs "$shipit_bin")" = "$(uname -m)" ] || fail "Squirrel.framework ShipIt does not match the native verify runner"
  codesign --verify --deep --strict --verbose=2 "$squirrel_fw" || fail "Squirrel.framework signature verification failed"
  for mach in "$squirrel_fw" "$shipit_bin"; do
    mach_sig=$(codesign -d --verbose=4 "$mach" 2>&1)
    printf '%s\n' "$mach_sig" | grep -Fq "TeamIdentifier=$team_id" || fail "${mach##*/} is not signed by the app's team"
    printf '%s\n' "$mach_sig" | grep -Fq 'Authority=Developer ID Application:' || fail "${mach##*/} is not signed for Developer ID distribution"
    printf '%s\n' "$mach_sig" | grep -Eq 'flags=.*runtime' || fail "${mach##*/} is not signed with the hardened runtime"
  done
  "$squirrel_fw/Resources/ShipIt" || fail "Squirrel.framework ShipIt no-op probe failed"
  "$squirrel_fw/Resources/ShipIt" not-launch || fail "Squirrel.framework ShipIt non-launch arg probe failed"
  shipit_probe_dir=$(mktemp -d "${TMPDIR:-/tmp}/opencode-shipit-probe.XXXXXX")
  cp "$shipit_bin" "$shipit_probe_dir/ShipIt"
  chmod 0755 "$shipit_probe_dir/ShipIt"
  probe_rc=0
  "$shipit_probe_dir/ShipIt" "___launch___" "file:///System/Applications/Calculator.app" || probe_rc=$?
  rm -rf "$shipit_probe_dir"
  [ "$probe_rc" -eq 1 ] || fail "Squirrel.framework ShipIt untrusted-path probe exited $probe_rc (expected 1)"
fi
legacy_exe="$bundle/Contents/MacOS/opencode-desktop"
if [ "$expect_legacy_trampoline" = 1 ] && [ "$expected_exe" != opencode-desktop ]; then
  [ -f "$legacy_exe" ] && [ ! -L "$legacy_exe" ] && [ -x "$legacy_exe" ] || fail "legacy opencode-desktop trampoline is missing or a symlink"
  [ "$(lipo -archs "$legacy_exe")" = "$(uname -m)" ] || fail "legacy opencode-desktop trampoline does not match the native verify runner"
  legacy_sig=$(codesign -d --verbose=4 "$legacy_exe" 2>&1)
  printf '%s\n' "$legacy_sig" | grep -Fq "TeamIdentifier=$team_id" || fail "legacy opencode-desktop trampoline is not signed by the app's team"
  printf '%s\n' "$legacy_sig" | grep -Fq 'Authority=Developer ID Application:' || fail "legacy opencode-desktop trampoline is not signed for Developer ID distribution"
  printf '%s\n' "$legacy_sig" | grep -Eq 'flags=.*runtime' || fail "legacy opencode-desktop trampoline is not signed with the hardened runtime"
  [ "$("$legacy_exe" --version)" = "opencode-rune $version ($channel)" ] || fail "legacy opencode-desktop trampoline --version did not forward to $expected_exe"
fi
# Bundled opencode-link, when this build ships one: arch matches and signed with hardened runtime.
link_bin="$bundle/Contents/MacOS/opencode-link"
if [ -e "$link_bin" ]; then
  [ -f "$link_bin" ] && [ ! -L "$link_bin" ] && [ -x "$link_bin" ] || fail "bundled opencode-link is not an executable regular file"
  [ "$(lipo -archs "$link_bin")" = "$(uname -m)" ] || fail "bundled opencode-link does not match the native verify runner"
  link_sig=$(codesign -d --verbose=4 "$link_bin" 2>&1)
  printf '%s\n' "$link_sig" | grep -Fq "TeamIdentifier=$team_id" || fail "bundled opencode-link is not signed by the app's team"
  printf '%s\n' "$link_sig" | grep -Fq 'Authority=Developer ID Application:' || fail "bundled opencode-link is not signed for Developer ID distribution"
  printf '%s\n' "$link_sig" | grep -Eq 'flags=.*runtime' || fail "bundled opencode-link is not signed with the hardened runtime"
fi
# Bundled opencode-cli, when this build ships one: arch matches and signed by the app's team.
cli="$bundle/Contents/Resources/opencode-cli"
if [ -e "$cli" ]; then
  [ -x "$cli" ] || fail "bundled opencode-cli is not executable"
  [ "$(lipo -archs "$cli")" = "$(uname -m)" ] || fail "bundled opencode-cli does not match the native verify runner"
  codesign -d --verbose=4 "$cli" 2>&1 | grep -Fq "TeamIdentifier=$team_id" || fail "bundled opencode-cli is not signed by the app's team"
  [ -s "$bundle/Contents/Resources/opencode-cli.version" ] || fail "bundled opencode-cli.version is missing or empty"
fi
signature=$(codesign -d --verbose=4 "$bundle" 2>&1)
printf '%s\n' "$signature" | grep -Fq "Identifier=$expected_id" || fail "code signature has the wrong identifier"
printf '%s\n' "$signature" | grep -Fq "TeamIdentifier=$team_id" || fail "code signature has the wrong team"
printf '%s\n' "$signature" | grep -Fq 'Authority=Developer ID Application:' || fail "not signed for Developer ID distribution"
printf '%s\n' "$signature" | grep -Eq 'flags=.*runtime' || fail "not signed with the hardened runtime"
entitlements=$(codesign -d --entitlements - "$bundle" 2>/dev/null)
printf '%s\n' "$entitlements" | grep -Fq 'com.apple.security.device.audio-input' || fail "microphone entitlement is missing"
if printf '%s\n' "$entitlements" | grep -Fq 'com.apple.security.app-sandbox'; then
  fail "$expected_name must not be sandboxed"
fi

echo "$bundle"
