#!/usr/bin/env bash
# sign-browser-engine-macos.sh [--component combined|cef|wrapper] <unsigned.zip> <out dir> [arch]:
# Verifies an unsigned macOS browser engine / CEF bundle against an exact Mach-O and bundle
# allowlist, signs it inside-out with Developer ID identity from build.keychain (hardened runtime,
# secure timestamp), notarizes (and staples .app bundles), and writes:
#   combined: <out dir>/OpenCode-Browser-Engine-<ENGINE_VERSION>-macos-<arch>.zip
#   cef:      <out dir>/OpenCode-Browser-CEF-<CEF_VERSION>-macos-<arch>.zip
#   wrapper:  <out dir>/OpenCode-Browser-Engine-Wrapper-<ENGINE_VERSION>-macos-<arch>.zip
# Dry runs sign ad-hoc and skip notarization and stapling.
. "$(dirname "$0")/lib.sh"

component="combined"
while [ $# -gt 0 ]; do
  case "$1" in
    --component)
      [ $# -ge 2 ] || die "--component requires a value (combined, cef, or wrapper)."
      component=$2
      shift 2
      ;;
    --component=*)
      component=${1#--component=}
      shift
      ;;
    --)
      shift
      break
      ;;
    -*)
      die "Unknown option: $1"
      ;;
    *)
      break
      ;;
  esac
done

case "$component" in
  combined | cef | wrapper) ;;
  *) die "Unsupported component '$component' (expected combined, cef, or wrapper)." ;;
esac

input=${1:?Usage: sign-browser-engine-macos.sh [--component combined|cef|wrapper] <unsigned.zip> <out dir> [arch]}
out=${2:?Usage: sign-browser-engine-macos.sh [--component combined|cef|wrapper] <unsigned.zip> <out dir> [arch]}
arch=${3:-arm64}

[[ "$arch" = arm64 || "$arch" = x64 ]] || die "Unsupported macOS engine architecture '$arch'."
expected_cpu=$([ "$arch" = arm64 ] && echo arm64 || echo x86_64)

if [ "$component" = cef ]; then
  [[ "${CEF_VERSION:-}" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] ||
    die "CEF_VERSION must be X.Y.Z, got '${CEF_VERSION:-}'."
else
  [[ "${ENGINE_VERSION:-}" =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ ]] ||
    die "ENGINE_VERSION must be X.Y.Z.R, got '${ENGINE_VERSION:-}'."
fi

entitlements="$release_dir/entitlements/browser-engine.plist"
[ -f "$entitlements" ] || die "Missing engine entitlements at $entitlements."

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

expected_root=$([ "$component" = cef ] && echo "Chromium Embedded Framework.framework" || echo "OpenCode Browser Engine.app")
python3 - "$input" "$expected_root" <<'PY' || die "Refusing unsafe macOS browser-engine archive: $input"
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

check_tree_safety() {
  local root_dir=$1
  local special
  special=$(find "$root_dir" ! -type d ! -type f ! -type l)
  [ -z "$special" ] || die "Bundle contains unexpected special file types: $special"
  python3 - "$root_dir" <<'PY' || die "Bundle contains an absolute, broken, or escaping symlink."
import os, sys

root = os.path.realpath(sys.argv[1])
bad = []
for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
    for name in dirnames + filenames:
        path = os.path.join(dirpath, name)
        if os.path.islink(path):
            raw = os.readlink(path)
            if os.path.isabs(raw):
                bad.append(f"{path} -> {raw} (absolute)")
                continue
            target = os.path.realpath(path)
            if not os.path.exists(target):
                bad.append(f"{path} -> {raw} (broken)")
                continue
            if os.path.commonpath([root, target]) != root:
                bad.append(f"{path} -> {raw} (escapes bundle)")
if bad:
    for line in bad:
        print(line, file=sys.stderr)
    sys.exit(1)
PY
}

check_macho_allowlist() {
  local root_dir=$1 expected=$2
  local found diff_out rel actual_cpu
  found=$(
    cd "$root_dir" || exit 1
    find . -type f -print0 | while IFS= read -r -d '' f; do
      if file -b "$f" | grep -q 'Mach-O'; then
        printf '%s\n' "${f#./}"
      fi
    done | LC_ALL=C sort
  )
  if [ "$found" != "$expected" ]; then
    diff_out=$(diff <(printf '%s\n' "$expected") <(printf '%s\n' "$found") || true)
    die "Unexpected Mach-O code in $(basename "$root_dir"): $diff_out"
  fi
  while IFS= read -r rel; do
    actual_cpu=$(lipo -archs "$root_dir/$rel")
    [ "$actual_cpu" = "$expected_cpu" ] ||
      die "$rel has Mach-O architecture '$actual_cpu', expected '$expected_cpu' for macos-$arch."
  done <<< "$expected"
}

identity=-
sign_args=(--timestamp=none)
notary_key=""
init_creds() {
  if dry_run; then
    return 0
  fi
  identity=$(security find-identity -v -p codesigning build.keychain | sed -n 's/.*"\(Developer ID Application:.*\)"/\1/p' | head -n 1)
  [ -n "$identity" ] || die "Developer ID Application identity not found in build.keychain."
  [ -n "${APPLE_NOTARY_KEY_ID:-}" ] || die "APPLE_NOTARY_KEY_ID is required to notarize the macOS browser engine."
  [ -n "${APPLE_NOTARY_ISSUER_ID:-}" ] || die "APPLE_NOTARY_ISSUER_ID is required to notarize the macOS browser engine."
  [ -n "${APPLE_NOTARY_KEY:-}" ] || die "APPLE_NOTARY_KEY is required to notarize the macOS browser engine."
  notary_key="$work/notary.p8"
  (umask 077 && printf '%s\n' "$APPLE_NOTARY_KEY" > "$notary_key")
  sign_args=(--timestamp --keychain build.keychain)
}

sign() {
  codesign --force --options runtime "${sign_args[@]}" --sign "$identity" "$@"
}

submit_notary() {
  if dry_run; then return 0; fi
  local archive=$1 out_json="$work/notary.json" id status
  xcrun notarytool submit "$archive" \
    --key "$notary_key" \
    --key-id "$APPLE_NOTARY_KEY_ID" \
    --issuer "$APPLE_NOTARY_ISSUER_ID" \
    --wait \
    --timeout 45m \
    --output-format json > "$out_json"
  id=$(jq -r '.id // empty' "$out_json")
  status=$(jq -r '.status // empty' "$out_json")
  if [ "$status" != "Accepted" ]; then
    echo "::error::Apple notarization did not accept $(basename "$archive") (status='$status', id='$id')." >&2
    if [ -n "$id" ]; then
      xcrun notarytool log "$id" \
        --key "$notary_key" \
        --key-id "$APPLE_NOTARY_KEY_ID" \
        --issuer "$APPLE_NOTARY_ISSUER_ID" >&2 || true
    fi
    die "Apple notarization failed with status '$status'."
  fi
  echo "ok - notarization Accepted for $(basename "$archive") (id=$id)"
}

if [ "$component" = cef ]; then
  fw="$work/unpacked/Chromium Embedded Framework.framework"
  if [ ! -d "$fw" ] || [ -L "$fw" ] || [ "$(find "$work/unpacked" -mindepth 1 -maxdepth 1 | wc -l | tr -d ' ')" != 1 ]; then
    die "The macOS CEF archive must hold exactly Chromium Embedded Framework.framework."
  fi
  check_tree_safety "$fw"
  expected_macho=$(printf '%s\n' \
    'Chromium Embedded Framework' \
    'Libraries/libcef_sandbox.dylib' | LC_ALL=C sort)
  check_macho_allowlist "$fw" "$expected_macho"
  echo "ok - verified Chromium Embedded Framework.framework $CEF_VERSION ($arch; 2 allowlisted Mach-O files)"

  init_creds
  sign "$fw/Libraries/libcef_sandbox.dylib"
  sign "$fw"
  codesign --verify --deep --strict --verbose=2 "$fw"

  mkdir -p "$out"
  zip="$out/OpenCode-Browser-CEF-$CEF_VERSION-macos-$arch.zip"
  rm -f "$zip"
  /usr/bin/ditto -c -k --norsrc --keepParent "$fw" "$zip"
  # Notarize the signed framework zip with Apple (flat non-versioned frameworks cannot be stapled).
  submit_notary "$zip"
  ls -lh "$zip"
  exit 0
fi

app="$work/unpacked/OpenCode Browser Engine.app"
if [ ! -d "$app" ] || [ -L "$app" ] || [ "$(find "$work/unpacked" -mindepth 1 -maxdepth 1 | wc -l | tr -d ' ')" != 1 ]; then
  die "The macOS engine build archive must hold exactly OpenCode Browser Engine.app."
fi

check_plist() {
  local plist=$1 expected_id=$2 expected_exe=$3
  [ -f "$plist" ] && [ ! -L "$plist" ] || die "Missing Info.plist: $plist"
  [ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$plist")" = "$expected_id" ] ||
    die "$plist has unexpected CFBundleIdentifier (expected $expected_id)."
  [ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$plist")" = "$expected_exe" ] ||
    die "$plist has unexpected CFBundleExecutable (expected $expected_exe)."
  [ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleVersion' "$plist")" = "$ENGINE_VERSION" ] ||
    die "$plist CFBundleVersion is not $ENGINE_VERSION."
  [ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$plist")" = "$ENGINE_VERSION" ] ||
    die "$plist CFBundleShortVersionString is not $ENGINE_VERSION."
}

check_plist "$app/Contents/Info.plist" "co.anomaly.opencode.browser-engine" "opencode-browser-engine"
check_tree_safety "$app"

expected_helpers=$(printf '%s\n' \
  'Contents/Frameworks/opencode-browser-engine Helper (Alerts).app' \
  'Contents/Frameworks/opencode-browser-engine Helper (GPU).app' \
  'Contents/Frameworks/opencode-browser-engine Helper (Plugin).app' \
  'Contents/Frameworks/opencode-browser-engine Helper (Renderer).app' \
  'Contents/Frameworks/opencode-browser-engine Helper.app' | LC_ALL=C sort)
found_helpers=$(
  cd "$app" || exit 1
  find . -mindepth 1 -name '*.app' -print | sed 's|^\./||' | LC_ALL=C sort
)
if [ "$found_helpers" != "$expected_helpers" ]; then
  diff_out=$(diff <(printf '%s\n' "$expected_helpers") <(printf '%s\n' "$found_helpers") || true)
  die "Unexpected nested .app bundles in OpenCode Browser Engine.app: $diff_out"
fi

check_helper() {
  local suffix=$1 id_suffix=$2
  local hname="opencode-browser-engine $suffix"
  local happ="$app/Contents/Frameworks/$hname.app"
  [ -d "$happ" ] && [ ! -L "$happ" ] || die "Missing helper bundle: $hname.app"
  check_plist "$happ/Contents/Info.plist" "co.anomaly.opencode.browser-engine.$id_suffix" "$hname"
  [ -f "$happ/Contents/MacOS/$hname" ] && [ ! -L "$happ/Contents/MacOS/$hname" ] ||
    die "Missing helper executable: $hname"
}

check_helper "Helper" "helper"
check_helper "Helper (GPU)" "helper-gpu"
check_helper "Helper (Renderer)" "helper-renderer"
check_helper "Helper (Plugin)" "helper-plugin"
check_helper "Helper (Alerts)" "helper-alerts"

if [ "$component" = wrapper ]; then
  [ ! -e "$app/Contents/Frameworks/Chromium Embedded Framework.framework" ] ||
    die "Wrapper bundle must not contain Chromium Embedded Framework.framework."
  expected_macho=$(printf '%s\n' \
    'Contents/Frameworks/opencode-browser-engine Helper (Alerts).app/Contents/MacOS/opencode-browser-engine Helper (Alerts)' \
    'Contents/Frameworks/opencode-browser-engine Helper (GPU).app/Contents/MacOS/opencode-browser-engine Helper (GPU)' \
    'Contents/Frameworks/opencode-browser-engine Helper (Plugin).app/Contents/MacOS/opencode-browser-engine Helper (Plugin)' \
    'Contents/Frameworks/opencode-browser-engine Helper (Renderer).app/Contents/MacOS/opencode-browser-engine Helper (Renderer)' \
    'Contents/Frameworks/opencode-browser-engine Helper.app/Contents/MacOS/opencode-browser-engine Helper' \
    'Contents/MacOS/opencode-browser-engine' | LC_ALL=C sort)
  check_macho_allowlist "$app" "$expected_macho"
  echo "ok - verified OpenCode Browser Engine.app wrapper $ENGINE_VERSION ($arch; 6 allowlisted Mach-O files, 5 helper bundles)"
else
  expected_macho=$(printf '%s\n' \
    'Contents/Frameworks/Chromium Embedded Framework.framework/Chromium Embedded Framework' \
    'Contents/Frameworks/Chromium Embedded Framework.framework/Libraries/libcef_sandbox.dylib' \
    'Contents/Frameworks/opencode-browser-engine Helper (Alerts).app/Contents/MacOS/opencode-browser-engine Helper (Alerts)' \
    'Contents/Frameworks/opencode-browser-engine Helper (GPU).app/Contents/MacOS/opencode-browser-engine Helper (GPU)' \
    'Contents/Frameworks/opencode-browser-engine Helper (Plugin).app/Contents/MacOS/opencode-browser-engine Helper (Plugin)' \
    'Contents/Frameworks/opencode-browser-engine Helper (Renderer).app/Contents/MacOS/opencode-browser-engine Helper (Renderer)' \
    'Contents/Frameworks/opencode-browser-engine Helper.app/Contents/MacOS/opencode-browser-engine Helper' \
    'Contents/MacOS/opencode-browser-engine' | LC_ALL=C sort)
  check_macho_allowlist "$app" "$expected_macho"
  echo "ok - verified OpenCode Browser Engine.app $ENGINE_VERSION ($arch; 8 allowlisted Mach-O files, 5 helper bundles)"
fi

init_creds

if [ "$component" = combined ]; then
  fw="$app/Contents/Frameworks/Chromium Embedded Framework.framework"
  sign "$fw/Libraries/libcef_sandbox.dylib"
  sign "$fw"
fi
for suffix in "Helper" "Helper (GPU)" "Helper (Renderer)" "Helper (Plugin)" "Helper (Alerts)"; do
  sign --entitlements "$entitlements" "$app/Contents/Frameworks/opencode-browser-engine $suffix.app"
done
sign --entitlements "$entitlements" "$app"
codesign --verify --deep --strict --verbose=2 "$app"

if ! dry_run; then
  /usr/bin/ditto -c -k --norsrc --keepParent "$app" "$work/notarize.zip"
  submit_notary "$work/notarize.zip"
  xcrun stapler staple "$app"
  xcrun stapler validate "$app"
fi

mkdir -p "$out"
if [ "$component" = wrapper ]; then
  zip="$out/OpenCode-Browser-Engine-Wrapper-$ENGINE_VERSION-macos-$arch.zip"
else
  zip="$out/OpenCode-Browser-Engine-$ENGINE_VERSION-macos-$arch.zip"
fi
rm -f "$zip"
/usr/bin/ditto -c -k --norsrc --keepParent "$app" "$zip"
ls -lh "$zip"
