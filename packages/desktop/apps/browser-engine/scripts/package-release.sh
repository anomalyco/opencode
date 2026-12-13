#!/usr/bin/env bash
# Builds, trims, Developer ID signs (hardened runtime + secure timestamp), notarizes and staples
# macOS browser engine artifacts (arm64 or x64):
#   --component combined (default): OpenCode Browser Engine.app (wrapper + CEF framework)
#   --component cef:                Chromium Embedded Framework.framework (no Cargo build)
#   --component wrapper:            OpenCode Browser Engine.app (main binary + 5 helper .apps, no CEF framework)
#
# Modes:
#   package-release.sh [--arch arm64|x64] [--component combined|cef|wrapper] <out-dir>
#   package-release.sh [--arch arm64|x64] [--component combined|cef|wrapper] --assemble-only <unsigned.zip>
#   package-release.sh [--arch arm64|x64] [--component combined|cef|wrapper] --sign-zip <unsigned.zip> <out-dir>
#
# CEF is our own prebuilt minimal distribution (anomalyco/cef-builds) with the proprietary
# codecs (H.264, AAC, HEVC) the official builds leave out, fetched once and checked against the
# SHA-256 pinned below; cef-dll-sys in Cargo.lock must name the same CEF build. CEF_DIST_BASE_URL
# overrides the release. Bump the pin with apps/browser-engine/scripts/bump-cef.sh <release-tag>;
# it verifies every archive's SHA-256 and updates these pins.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ENGINE_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
CEF_BUILD="$(grep -A1 '^name = "cef-dll-sys"$' "$ENGINE_DIR/Cargo.lock" | sed -n 's/^version = ".*+\(.*\)"$/\1/p')"
ENGINE_REVISION="$(sed -n 's/^pub const ENGINE_REVISION: u32 = \([0-9]*\);$/\1/p' "$ENGINE_DIR/../../crates/browser-pane/src/installer.rs")"
[[ -n "$CEF_BUILD" && -n "$ENGINE_REVISION" ]] || { echo "CEF build or ENGINE_REVISION not found" >&2; exit 1; }
ENGINE_VERSION="$CEF_BUILD.$ENGINE_REVISION"
MANIFEST="$ENGINE_DIR/Cargo.toml"
ENTITLEMENTS="$ENGINE_DIR/entitlements.plist"

CEF_FULL_VERSION="158.0.7+g8900448+chromium-158.0.8127.108"
CEF_DIST_BASE_URL="${CEF_DIST_BASE_URL:-https://github.com/anomalyco/cef-builds/releases/download/158.0.7+g8900448+chromium-158.0.8127.108}"
if [ "$CEF_BUILD" != "${CEF_FULL_VERSION%%+*}" ]; then
  echo "Cargo.lock's cef-dll-sys is CEF $CEF_BUILD, not ${CEF_FULL_VERSION%%+*}: update CEF_FULL_VERSION and the pinned SHA-256s in package-release.sh." >&2
  exit 1
fi

ARCH="arm64"
COMPONENT="combined"
MODE="all"
ARGS=()
while [ $# -gt 0 ]; do
  case "$1" in
    --arch)
      [ $# -ge 2 ] || { echo "--arch requires a value (arm64 or x64)" >&2; exit 1; }
      ARCH="$2"
      shift 2
      ;;
    --arch=*)
      ARCH="${1#--arch=}"
      shift
      ;;
    --component)
      [ $# -ge 2 ] || { echo "--component requires a value (combined, cef, or wrapper)" >&2; exit 1; }
      COMPONENT="$2"
      shift 2
      ;;
    --component=*)
      COMPONENT="${1#--component=}"
      shift
      ;;
    --assemble-only)
      MODE="assemble-only"
      shift
      ;;
    --sign-zip)
      MODE="sign-zip"
      shift
      ;;
    --)
      shift
      while [ $# -gt 0 ]; do
        ARGS+=("$1")
        shift
      done
      ;;
    -*)
      echo "Unknown option: $1" >&2
      exit 1
      ;;
    *)
      ARGS+=("$1")
      shift
      ;;
  esac
done

case "$COMPONENT" in
  combined | cef | wrapper) ;;
  *)
    echo "Unsupported component '$COMPONENT' (expected combined, cef, or wrapper)" >&2
    exit 1
    ;;
esac

case "$ARCH" in
  arm64 | aarch64)
    ARCH="arm64"
    RUST_TARGET="aarch64-apple-darwin"
    CEF_PLATFORM="macosarm64"
    CEF_DIR_NAME="cef_macos_aarch64"
    CEF_SHA256="cdf694e055f7158de553ce39f71d65f69cba7f315092114ae72fa6dba66a72da"
    ;;
  x64 | x86_64)
    ARCH="x64"
    RUST_TARGET="x86_64-apple-darwin"
    CEF_PLATFORM="macosx64"
    CEF_DIR_NAME="cef_macos_x86_64"
    CEF_SHA256="6298cc61ccd8778ab3a9ac5e7b7727ccb4db05133f3f3fe7aff8c48c80e51b87"
    ;;
  *)
    echo "Unsupported macOS architecture '$ARCH' (expected arm64 or x64)" >&2
    exit 1
    ;;
esac

# cef-dll-sys downloads Spotify's stock build of this CEF version into the same folder when a build
# runs without this script first. Its archive can carry the same filename as ours, so the SHA-256
# recorded in archive.json is what tells them apart; anything else has no codecs and must not be
# packaged in place of the pin.
pinned_sha256() { # <cef dir>
  [ -f "$1/archive.json" ] && grep -Eq "\"sha256\"[[:space:]]*:[[:space:]]*\"$CEF_SHA256\"" "$1/archive.json"
}

prepare_cef() {
  local archive_name="cef_binary_${CEF_FULL_VERSION}_${CEF_PLATFORM}_minimal.tar.bz2"
  local versioned_dir="$CEF_PATH/$CEF_BUILD"
  local cef_dir="$versioned_dir/$CEF_DIR_NAME"

  if [ ! -d "$versioned_dir" ] && [ -f "$CEF_PATH/archive.json" ] &&
     [ -d "$CEF_PATH/Chromium Embedded Framework.framework" ] &&
     pinned_sha256 "$CEF_PATH"; then
    printf '%s\n' "$CEF_PATH"
    return
  fi

  if [ -f "$cef_dir/archive.json" ] && ! pinned_sha256 "$cef_dir"; then
    echo "Replacing $cef_dir: not the pinned codec build" >&2
    rm -rf "$cef_dir"
  fi

  if [ ! -f "$cef_dir/archive.json" ] || [ ! -d "$cef_dir/Chromium Embedded Framework.framework" ]; then
    local download="$CEF_PATH/$archive_name"
    if [ ! -f "$download" ]; then
      local url_name="${archive_name//+/%2B}"
      echo "Downloading $archive_name" >&2
      curl -fsSL --retry 3 -o "$download.part" "${CEF_DIST_BASE_URL%/}/$url_name"
      mv -f "$download.part" "$download"
    fi
    local sha256
    sha256="$(shasum -a 256 "$download" | awk '{print $1}')"
    if [ "$sha256" != "$CEF_SHA256" ]; then
      rm -f "$download"
      echo "$archive_name has SHA-256 $sha256, not the pinned $CEF_SHA256" >&2
      exit 1
    fi
    local sha1
    sha1="$(shasum -a 1 "$download" | awk '{print $1}')"
    local unpack
    unpack="$(mktemp -d "$CEF_PATH/.unpack.XXXXXXXX")"
    tar -xjf "$download" -C "$unpack"
    local root="$unpack/${archive_name%.tar.bz2}"
    local stage="$unpack/stage"
    mv "$root/Release" "$stage"
    local item
    for item in CMakeLists.txt cmake include libcef_dll CREDITS.html LICENSE.txt; do
      if [ -e "$root/$item" ]; then
        mv "$root/$item" "$stage/"
      fi
    done
    printf '{\n  "type": "minimal",\n  "name": "%s",\n  "sha1": "%s",\n  "sha256": "%s"\n}\n' "$archive_name" "$sha1" "$CEF_SHA256" > "$stage/archive.json"
    mkdir -p "$versioned_dir"
    rm -rf "$cef_dir"
    mv "$stage" "$cef_dir"
    rm -rf "$unpack" "$download"
  fi

  printf '%s\n' "$cef_dir"
}

trim_cef_framework() {
  local src_cef_dir="$1"
  local fw_dest="$2"
  [ -d "$src_cef_dir/Chromium Embedded Framework.framework" ] || {
    echo "Chromium Embedded Framework.framework not found in $src_cef_dir" >&2
    exit 1
  }
  ditto "$src_cef_dir/Chromium Embedded Framework.framework" "$fw_dest"
  # Strip software Vulkan fallback (macOS uses Metal) and unused locale dirs (~41 MiB saved).
  rm -f "$fw_dest/Libraries/libvk_swiftshader.dylib" "$fw_dest/Libraries/vk_swiftshader_icd.json" "$fw_dest/Libraries/libvulkan.dylib"
  find "$fw_dest/Resources" -maxdepth 1 -name '*.lproj' ! -name 'en.lproj' -exec rm -rf {} +
}

assemble_cef() {
  local fw="$1"
  export CEF_PATH="${CEF_PATH:-$HOME/.local/share/cef}"
  mkdir -p "$CEF_PATH"
  local cef_dir
  cef_dir="$(prepare_cef)"
  trim_cef_framework "$cef_dir" "$fw"
}

assemble_app() {
  local app="$1"
  local include_cef="$2"
  export CEF_PATH="${CEF_PATH:-$HOME/.local/share/cef}"
  mkdir -p "$CEF_PATH"
  local cef_dir
  cef_dir="$(prepare_cef)"
  local target_dir="${CARGO_TARGET_DIR:-$(cd "$ENGINE_DIR/../.." && pwd)/target/browser-engine}"

  echo "Building opencode-browser-engine $ENGINE_VERSION (--release, $RUST_TARGET)..."
  cargo build -j 4 --locked --release --target "$RUST_TARGET" --manifest-path "$MANIFEST" --target-dir "$target_dir" --bins

  local main_bin="$target_dir/$RUST_TARGET/release/opencode-browser-engine"
  local helper_bin="$target_dir/$RUST_TARGET/release/opencode-browser-engine-helper"
  local host_arch
  host_arch="$(uname -m)"
  if { [ "$ARCH" = "arm64" ] && [ "$host_arch" = "arm64" ]; } ||
     { [ "$ARCH" = "x64" ] && [ "$host_arch" = "x86_64" ]; }; then
    local printed_cef_dir
    printed_cef_dir="$("$main_bin" --print-cef-dir)"
    if [ -n "$printed_cef_dir" ]; then
      cef_dir="$printed_cef_dir"
    fi
  fi

  mkdir -p "$app/Contents/MacOS" "$app/Contents/Frameworks" "$app/Contents/Resources"
  cp "$main_bin" "$app/Contents/MacOS/opencode-browser-engine"

  cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>opencode-browser-engine</string>
  <key>CFBundleDisplayName</key><string>OpenCode Browser Engine</string>
  <key>CFBundleIdentifier</key><string>co.anomaly.opencode.browser-engine</string>
  <key>CFBundleExecutable</key><string>opencode-browser-engine</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>$ENGINE_VERSION</string>
  <key>CFBundleShortVersionString</key><string>$ENGINE_VERSION</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSUIElement</key><string>1</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSCameraUsageDescription</key><string>OpenCode lets websites you allow in the browser pane use your camera.</string>
  <key>NSMicrophoneUsageDescription</key><string>OpenCode uses your microphone for voice calls and lets websites you allow in the browser pane use it.</string>
  <key>LSEnvironment</key><dict>
    <key>MallocNanoZone</key><string>0</string>
  </dict>
</dict></plist>
PLIST
  /usr/bin/plutil -convert xml1 "$app/Contents/Info.plist"

  if [ "$include_cef" = "true" ]; then
    trim_cef_framework "$cef_dir" "$app/Contents/Frameworks/Chromium Embedded Framework.framework"
  fi

  for suffix in "Helper" "Helper (GPU)" "Helper (Renderer)" "Helper (Plugin)" "Helper (Alerts)"; do
    local hname="opencode-browser-engine $suffix"
    local happ="$app/Contents/Frameworks/$hname.app"
    mkdir -p "$happ/Contents/MacOS"
    cp "$helper_bin" "$happ/Contents/MacOS/$hname"
    local id_suffix
    id_suffix="$(echo "$suffix" | tr ' ()' '-' | tr '[:upper:]' '[:lower:]' | sed 's/--*/-/g; s/-$//')"
    cat > "$happ/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>$hname</string>
  <key>CFBundleDisplayName</key><string>$hname</string>
  <key>CFBundleIdentifier</key><string>co.anomaly.opencode.browser-engine.$id_suffix</string>
  <key>CFBundleExecutable</key><string>$hname</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>$ENGINE_VERSION</string>
  <key>CFBundleShortVersionString</key><string>$ENGINE_VERSION</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSUIElement</key><string>1</string>
  <key>LSEnvironment</key><dict>
    <key>MallocNanoZone</key><string>0</string>
  </dict>
</dict></plist>
PLIST
    /usr/bin/plutil -convert xml1 "$happ/Contents/Info.plist"
  done
}

resolve_notary_creds() {
  local sign_id="$1"
  local providers_json="$HOME/.config/app-store-connect/providers.json"
  NOTARY_KEY_ID="${NOTARY_KEY_ID:-}"
  NOTARY_ISSUER="${NOTARY_ISSUER:-}"
  if [ -z "$NOTARY_KEY_ID" ] && [ -f "$providers_json" ]; then
    local team_id
    team_id="$(echo "$sign_id" | sed -n 's/.*(\([A-Z0-9]*\)).*/\1/p')"
    read -r NOTARY_KEY_ID NOTARY_ISSUER < <(python3 - "$providers_json" "$team_id" <<'PY'
import json, sys
d = json.load(open(sys.argv[1]))
tid = sys.argv[2] or d.get("defaultTeamId", "")
p = d.get("providers", {}).get(tid, {})
print(p.get("keyId", ""), p.get("issuerId", ""))
PY
    ) || true
  fi
  NOTARY_KEY="${NOTARY_KEY:-$HOME/.appstoreconnect/private_keys/AuthKey_${NOTARY_KEY_ID:-none}.p8}"
}

sign_cef_and_notarize() {
  local fw="$1"
  local out_dir="$2"
  local work="$3"
  local sign_id="${MAC_APP_SIGN:?Set MAC_APP_SIGN to a Developer ID Application identity}"
  resolve_notary_creds "$sign_id"

  sign_macho() {
    codesign --force --timestamp --options runtime --sign "$sign_id" "$@"
  }

  echo "Signing nested CEF Mach-O binaries inside-out..."
  while IFS= read -r -d '' f; do
    [ "$(basename "$f")" = "Chromium Embedded Framework" ] && continue
    if file -b "$f" | grep -q "Mach-O"; then
      sign_macho "$f"
    fi
  done < <(find "$fw" -type f -print0)

  sign_macho "$fw"
  codesign --verify --deep --strict --verbose=2 "$fw"

  mkdir -p "$out_dir"
  out_dir="$(cd "$out_dir" && pwd)"
  local zip_name="OpenCode-Browser-CEF-$CEF_BUILD-macos-$ARCH.zip"
  local zip_path="$out_dir/$zip_name"
  rm -f "$zip_path" "$out_dir/SHA256SUMS"
  /usr/bin/ditto -c -k --sequesterRsrc --keepParent "$fw" "$zip_path"

  if [ -n "$NOTARY_KEY_ID" ] && [ -n "$NOTARY_ISSUER" ] && [ -f "$NOTARY_KEY" ]; then
    echo "Submitting CEF framework to Apple Notary Service..."
    local notary_json="$work/notary-cef.json"
    xcrun notarytool submit "$zip_path" \
      --key "$NOTARY_KEY" \
      --key-id "$NOTARY_KEY_ID" \
      --issuer "$NOTARY_ISSUER" \
      --wait \
      --timeout 30m \
      --output-format json > "$notary_json"
    local notary_id notary_status
    notary_id="$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d.get("id",""))' "$notary_json")"
    notary_status="$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d.get("status",""))' "$notary_json")"
    if [ "$notary_status" != "Accepted" ]; then
      echo "Apple notarization failed for $zip_path (status='$notary_status', id='$notary_id')" >&2
      [ -n "$notary_id" ] && xcrun notarytool log "$notary_id" --key "$NOTARY_KEY" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER" >&2 || true
      exit 1
    fi
  else
    echo "No notary credentials found; framework is Developer ID signed without notarization."
  fi

  (cd "$out_dir" && shasum -a 256 "$zip_name" > SHA256SUMS)
  cat "$out_dir/SHA256SUMS"
  stat -f '%z %N' "$zip_path"
  ls -lh "$zip_path"
}

sign_and_notarize() {
  local app="$1"
  local out_dir="$2"
  local work="$3"
  local include_cef="$4"

  local sign_id="${MAC_APP_SIGN:?Set MAC_APP_SIGN to a Developer ID Application identity}"
  resolve_notary_creds "$sign_id"

  sign_macho() {
    codesign --force --timestamp --options runtime --sign "$sign_id" "$@"
  }

  if [ "$include_cef" = "true" ]; then
    local fw="$app/Contents/Frameworks/Chromium Embedded Framework.framework"
    echo "Signing nested CEF Mach-O binaries inside-out..."
    while IFS= read -r -d '' f; do
      [ "$(basename "$f")" = "Chromium Embedded Framework" ] && continue
      if file -b "$f" | grep -q "Mach-O"; then
        if file -b "$f" | grep -q "executable"; then
          sign_macho --entitlements "$ENTITLEMENTS" "$f"
        else
          sign_macho "$f"
        fi
      fi
    done < <(find "$fw" -type f -print0)
    sign_macho "$fw"
  fi

  for suffix in "Helper" "Helper (GPU)" "Helper (Renderer)" "Helper (Plugin)" "Helper (Alerts)"; do
    sign_macho --entitlements "$ENTITLEMENTS" "$app/Contents/Frameworks/opencode-browser-engine $suffix.app"
  done

  sign_macho --entitlements "$ENTITLEMENTS" "$app"
  codesign --verify --deep --strict --verbose=2 "$app"

  if [ -n "$NOTARY_KEY_ID" ] && [ -n "$NOTARY_ISSUER" ] && [ -f "$NOTARY_KEY" ]; then
    echo "Submitting to Apple Notary Service..."
    /usr/bin/ditto -c -k --sequesterRsrc --keepParent "$app" "$work/notarize.zip"
    local notary_json="$work/notary-app.json"
    xcrun notarytool submit "$work/notarize.zip" \
      --key "$NOTARY_KEY" \
      --key-id "$NOTARY_KEY_ID" \
      --issuer "$NOTARY_ISSUER" \
      --wait \
      --timeout 30m \
      --output-format json > "$notary_json"
    local notary_id notary_status
    notary_id="$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d.get("id",""))' "$notary_json")"
    notary_status="$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d.get("status",""))' "$notary_json")"
    if [ "$notary_status" != "Accepted" ]; then
      echo "Apple notarization failed for $app (status='$notary_status', id='$notary_id')" >&2
      [ -n "$notary_id" ] && xcrun notarytool log "$notary_id" --key "$NOTARY_KEY" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER" >&2 || true
      exit 1
    fi
    xcrun stapler staple "$app"
    xcrun stapler validate "$app"
    spctl -a -vvv -t exec "$app"
  else
    echo "No notary credentials found; bundle is Developer ID signed without notarization."
  fi

  mkdir -p "$out_dir"
  out_dir="$(cd "$out_dir" && pwd)"
  local zip_name
  if [ "$include_cef" = "true" ]; then
    zip_name="OpenCode-Browser-Engine-$ENGINE_VERSION-macos-$ARCH.zip"
  else
    zip_name="OpenCode-Browser-Engine-Wrapper-$ENGINE_VERSION-macos-$ARCH.zip"
  fi
  local zip_path="$out_dir/$zip_name"
  rm -f "$zip_path" "$out_dir/SHA256SUMS"
  /usr/bin/ditto -c -k --sequesterRsrc --keepParent "$app" "$zip_path"
  (cd "$out_dir" && shasum -a 256 "$zip_name" > SHA256SUMS)
  cat "$out_dir/SHA256SUMS"
  stat -f '%z %N' "$zip_path"
  ls -lh "$zip_path"
}

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

if [ "$MODE" = "assemble-only" ]; then
  [ "${#ARGS[@]}" -eq 1 ] || { echo "Usage: package-release.sh [--arch arm64|x64] [--component combined|cef|wrapper] --assemble-only <unsigned.zip>" >&2; exit 1; }
  UNSIGNED_ZIP="${ARGS[0]}"
  mkdir -p "$(dirname "$UNSIGNED_ZIP")"
  rm -f "$UNSIGNED_ZIP"
  if [ "$COMPONENT" = "cef" ]; then
    FW="$WORK/Chromium Embedded Framework.framework"
    assemble_cef "$FW"
    /usr/bin/ditto -c -k --sequesterRsrc --keepParent "$FW" "$UNSIGNED_ZIP"
  else
    APP="$WORK/OpenCode Browser Engine.app"
    assemble_app "$APP" "$([ "$COMPONENT" = "combined" ] && echo true || echo false)"
    /usr/bin/ditto -c -k --sequesterRsrc --keepParent "$APP" "$UNSIGNED_ZIP"
  fi
  ls -lh "$UNSIGNED_ZIP"
  exit 0
fi

if [ "$MODE" = "sign-zip" ]; then
  [ "${#ARGS[@]}" -eq 2 ] || { echo "Usage: package-release.sh [--arch arm64|x64] [--component combined|cef|wrapper] --sign-zip <unsigned.zip> <out-dir>" >&2; exit 1; }
  UNSIGNED_ZIP="${ARGS[0]}"
  OUT_DIR="${ARGS[1]}"
  /usr/bin/ditto -x -k "$UNSIGNED_ZIP" "$WORK/unpacked"
  if [ "$COMPONENT" = "cef" ]; then
    sign_cef_and_notarize "$WORK/unpacked/Chromium Embedded Framework.framework" "$OUT_DIR" "$WORK"
  else
    sign_and_notarize "$WORK/unpacked/OpenCode Browser Engine.app" "$OUT_DIR" "$WORK" "$([ "$COMPONENT" = "combined" ] && echo true || echo false)"
  fi
  exit 0
fi

[ "${#ARGS[@]}" -eq 1 ] || { echo "Usage: package-release.sh [--arch arm64|x64] [--component combined|cef|wrapper] <out-dir>" >&2; exit 1; }
OUT_DIR="${ARGS[0]}"
if [ "$COMPONENT" = "cef" ]; then
  FW="$WORK/Chromium Embedded Framework.framework"
  assemble_cef "$FW"
  sign_cef_and_notarize "$FW" "$OUT_DIR" "$WORK"
else
  APP="$WORK/OpenCode Browser Engine.app"
  INCLUDE_CEF="$( [ "$COMPONENT" = "combined" ] && echo true || echo false )"
  assemble_app "$APP" "$INCLUDE_CEF"
  sign_and_notarize "$APP" "$OUT_DIR" "$WORK" "$INCLUDE_CEF"
fi
