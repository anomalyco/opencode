#!/usr/bin/env bash
# Builds and assembles `OpenCode Office Engine.app` for macOS (arm64 or x64).
#
#   package-macos.sh [--arch arm64|x64] [--assemble-only] <out-zip-or-dir>
set -euo pipefail

engine=$(cd "$(dirname "$0")/.." && pwd)
repo=$(cd "$engine/../.." && pwd)
arch=""
assemble_only=0
out=""

while [ $# -gt 0 ]; do
  case "$1" in
    --arch) arch=$2; shift 2 ;;
    --arch=*) arch=${1#--arch=}; shift ;;
    --assemble-only) assemble_only=1; shift ;;
    *) out=$1; shift ;;
  esac
done

host_machine=$(uname -m)
if [ -z "$arch" ]; then
  case "$host_machine" in
    arm64 | aarch64) arch=arm64 ;;
    x86_64) arch=x64 ;;
    *) echo "Unsupported macOS machine '$host_machine'" >&2; exit 1 ;;
  esac
fi

case "$arch" in
  arm64) triple=aarch64-apple-darwin ;;
  x64) triple=x86_64-apple-darwin ;;
  *) echo "Unsupported macOS architecture '$arch' (expected arm64 or x64)" >&2; exit 1 ;;
esac

bo_ver=$(grep -A1 '^name = "betteroffice-opc"$' "$engine/Cargo.lock" | sed -n 's/^version = "\(.*\)"$/\1/p')
revision=$(sed -n 's/^pub const OFFICE_ENGINE_REVISION: u32 = \([0-9][0-9]*\);$/\1/p' "$repo/features/office/src/engine/installer.rs")
[[ "$bo_ver" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "Could not parse betteroffice-opc version" >&2; exit 1; }
[[ "$revision" =~ ^[0-9]+$ ]] || { echo "Could not parse OFFICE_ENGINE_REVISION" >&2; exit 1; }
version="$bo_ver.$revision"
release_version="$bo_ver-$revision"

OPENCODE_OFFICE_ENGINE_VERSION="$version" cargo build --release --locked --manifest-path "$engine/Cargo.toml" --target "$triple"
bin="$engine/target/$triple/release/opencode-office-engine"
[ -x "$bin" ] || { echo "Missing built binary $bin" >&2; exit 1; }
strip -x "$bin"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
app="$work/OpenCode Office Engine.app"
mkdir -p "$app/Contents/MacOS"
cp "$bin" "$app/Contents/MacOS/opencode-office-engine"
chmod 755 "$app/Contents/MacOS/opencode-office-engine"

cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleExecutable</key>
  <string>opencode-office-engine</string>
  <key>CFBundleIdentifier</key>
  <string>co.anomaly.opencode.office-engine</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>OpenCode Office Engine</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>$version</string>
  <key>CFBundleVersion</key>
  <string>$version</string>
  <key>LSBackgroundOnly</key>
  <true/>
</dict>
</plist>
EOF

if [ "$assemble_only" = 1 ]; then
  [ -n "$out" ] || { echo "Missing output zip path for --assemble-only" >&2; exit 1; }
  mkdir -p "$(dirname "$out")"
  rm -f "$out"
  /usr/bin/ditto -c -k --sequesterRsrc --keepParent "$app" "$out"
  echo "Assembled unsigned macOS $arch office engine at $out"
  exit 0
fi

out=${out:-"$engine/dist"}
mkdir -p "$out"
codesign --force --sign - "$app"
name="OpenCode-Office-Engine-$version-macos-$arch.zip"
zip="$out/$name"
rm -f "$zip"
/usr/bin/ditto -c -k --sequesterRsrc --keepParent "$app" "$zip"
size=$(stat -f %z "$zip")
sha=$(shasum -a 256 "$zip" | awk '{print $1}')
printf '{"release":{"version":"%s","targets":{"macos-%s":{"url":"%s","size":%s,"sha256":"%s"}}}}\n' \
  "$release_version" "$arch" "$name" "$size" "$sha" > "$out/index.json"
echo "Packaged $zip ($size bytes, sha256 $sha)"
