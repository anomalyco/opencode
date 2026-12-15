#!/usr/bin/env bash
# sign-macos-bundle.sh: preflights, signs inside-out with Developer ID (or ad-hoc on dry-run), notarizes,
# staples, and packs a macOS .app or .framework zip with --norsrc. Reusable by sidecar engines and desktop.
. "$(dirname "$0")/lib.sh"

_keychain_lock_held=0
_cleanup_paths=()
_child_pids=()

acquire_keychain_lock() {
  [ -n "${OPENCODE_KEYCHAIN_LOCK:-}" ] || return 0
  local spins=0
  while ! mkdir "$OPENCODE_KEYCHAIN_LOCK" 2>/dev/null; do
    spins=$((spins + 1))
    [ "$spins" -lt 3000 ] || die "Timed out waiting for keychain lock"
    sleep 0.1
  done
  _keychain_lock_held=1
}

release_keychain_lock() {
  if [ "$_keychain_lock_held" = 1 ] && [ -n "${OPENCODE_KEYCHAIN_LOCK:-}" ]; then
    rmdir "$OPENCODE_KEYCHAIN_LOCK" 2>/dev/null || true
    _keychain_lock_held=0
  fi
}

cleanup_sign_state() {
  local p
  for p in ${_child_pids[@]+"${_child_pids[@]}"}; do
    kill "$p" 2>/dev/null || true
  done
  _child_pids=()
  release_keychain_lock
  for p in ${_cleanup_paths[@]+"${_cleanup_paths[@]}"}; do
    rm -rf "$p" 2>/dev/null || true
  done
  _cleanup_paths=()
}

trap 'cleanup_sign_state' EXIT
trap 'release_keychain_lock' ERR
trap 'cleanup_sign_state; exit 130' INT
trap 'cleanup_sign_state; exit 143' TERM

run_codesign_locked() {
  local rc=0
  acquire_keychain_lock
  codesign "$@" || rc=$?
  release_keychain_lock
  return "$rc"
}

if [ "${1:-}" = --sign-engines-all ]; then
  in_root=${2:?} out_root=${3:?}
  lock_parent=$(mktemp -d)
  _cleanup_paths+=("$lock_parent")
  export OPENCODE_KEYCHAIN_LOCK="$lock_parent/keychain.lock"
  bash "$0" --sign-engines arm64 "$in_root/build-engines-macos-arm64" "$out_root/arm64" &
  pid_arm=$!
  bash "$0" --sign-engines x64 "$in_root/build-engines-macos-x64" "$out_root/x64" &
  pid_x64=$!
  _child_pids=("$pid_arm" "$pid_x64")
  rc=0
  wait "$pid_arm" || rc=$?
  wait "$pid_x64" || rc=$?
  _child_pids=()
  [ "$rc" = 0 ] || exit "$rc"
  exit 0
fi

if [ "${1:-}" = --sign-engines ]; then
  arch=${2:?} in=${3:?} out=${4:?}
  mkdir -p "$out"
  if [ -z "${OPENCODE_KEYCHAIN_LOCK:-}" ] && [ "${BROWSER_ENGINE:-false}" = true ] && [ "${OFFICE_ENGINE:-false}" = true ]; then
    lock_parent=$(mktemp -d)
    _cleanup_paths+=("$lock_parent")
    export OPENCODE_KEYCHAIN_LOCK="$lock_parent/keychain.lock"
  fi
  cef_zip="$out/OpenCode-Browser-CEF-$CEF_VERSION-macos-$arch.zip"
  if [ "${BROWSER_CEF:-false}" = true ]; then
    bash "$0" --input "$in/unsigned-browser-cef-macos-$arch.zip" --bundle "Chromium Embedded Framework.framework" \
      --arch "$arch" --out "$cef_zip" --macho-allowlist "$(printf '%s\n' 'Chromium Embedded Framework' 'Libraries/libcef_sandbox.dylib')"
  fi
  sign_browser_engine() {
    local b_cef_zip=$cef_zip
    if [ "${BROWSER_CEF:-false}" != true ]; then
      b_cef_zip="$RUNNER_TEMP/live-cef-$arch.zip"
      bash "$release_dir/engine-feed.sh" --resolve-cef "macos-$arch-cef" --cef-version "$CEF_VERSION" --download "$b_cef_zip" > /dev/null
    fi
    bash "$0" --input "$in/unsigned-browser-wrapper-macos-$arch.zip" --bundle "OpenCode Browser Engine.app" \
      --arch "$arch" --bundle-id co.anomaly.opencode.browser-engine --version "$BROWSER_VERSION" \
      --entitlements "$release_dir/entitlements/browser-engine.plist" --embed-framework "$b_cef_zip" \
      --out "$out/OpenCode-Browser-Engine-$BROWSER_VERSION-macos-$arch.zip" \
      --split-wrapper-out "$out/OpenCode-Browser-Engine-Wrapper-$BROWSER_VERSION-macos-$arch.zip" \
      --macho-allowlist "$(printf '%s\n' 'Contents/MacOS/opencode-browser-engine' \
        'Contents/Frameworks/opencode-browser-engine Helper.app/Contents/MacOS/opencode-browser-engine Helper' \
        'Contents/Frameworks/opencode-browser-engine Helper (GPU).app/Contents/MacOS/opencode-browser-engine Helper (GPU)' \
        'Contents/Frameworks/opencode-browser-engine Helper (Renderer).app/Contents/MacOS/opencode-browser-engine Helper (Renderer)' \
        'Contents/Frameworks/opencode-browser-engine Helper (Plugin).app/Contents/MacOS/opencode-browser-engine Helper (Plugin)' \
        'Contents/Frameworks/opencode-browser-engine Helper (Alerts).app/Contents/MacOS/opencode-browser-engine Helper (Alerts)')"
  }
  sign_office_engine() {
    bash "$0" --input "$in/unsigned-office-macos-$arch.zip" --bundle "OpenCode Office Engine.app" \
      --arch "$arch" --bundle-id co.anomaly.opencode.office-engine --version "$OFFICE_VERSION" \
      --out "$out/OpenCode-Office-Engine-$OFFICE_VERSION-macos-$arch.zip" --macho-allowlist "Contents/MacOS/opencode-office-engine"
  }
  if [ "${BROWSER_ENGINE:-false}" = true ] && [ "${OFFICE_ENGINE:-false}" = true ]; then
    sign_browser_engine &
    pid_browser=$!
    sign_office_engine &
    pid_office=$!
    _child_pids=("$pid_browser" "$pid_office")
    rc=0
    wait "$pid_browser" || rc=$?
    wait "$pid_office" || rc=$?
    _child_pids=()
    [ "$rc" = 0 ] || exit "$rc"
  elif [ "${BROWSER_ENGINE:-false}" = true ]; then
    sign_browser_engine
  elif [ "${OFFICE_ENGINE:-false}" = true ]; then
    sign_office_engine
  fi
  exit 0
fi

if [ "${1:-}" = --sign-desktop-all ]; then
  in_root=${2:?} out_root=${3:?}
  command -v zstd > /dev/null || brew install zstd
  lock_parent=$(mktemp -d)
  _cleanup_paths+=("$lock_parent")
  export OPENCODE_KEYCHAIN_LOCK="$lock_parent/keychain.lock"
  bash "$0" --sign-desktop arm64 "$in_root/build-desktop-macos-arm64" "$out_root/arm64" &
  pid_arm=$!
  bash "$0" --sign-desktop x64 "$in_root/build-desktop-macos-x64" "$out_root/x64" &
  pid_x64=$!
  _child_pids=("$pid_arm" "$pid_x64")
  rc=0
  wait "$pid_arm" || rc=$?
  wait "$pid_x64" || rc=$?
  _child_pids=()
  [ "$rc" = 0 ] || exit "$rc"
  exit 0
fi

if [ "${1:-}" = --sign-desktop ]; then
  arch=${2:?} in=${3:?} out=${4:?}
  mkdir -p "$out"
  if [ "${OPENCODE_CHANNEL:-dev}" = latest ]; then
    app_name="OpenCode" bundle_id="ai.opencode.desktop"
    desktop_macho_allowlist=$(printf '%s\n' \
      "Contents/MacOS/$app_name" \
      'Contents/Resources/opencode-cli' \
      'Contents/Frameworks/Squirrel.framework/Versions/A/Squirrel' \
      'Contents/Frameworks/Squirrel.framework/Versions/A/Resources/ShipIt')
  else
    app_name="OpenCode Dev" bundle_id="ai.opencode.desktop.dev"
    desktop_macho_allowlist=$(printf '%s\n' \
      "Contents/MacOS/$app_name" \
      'Contents/MacOS/opencode-desktop' \
      'Contents/Resources/opencode-cli' \
      'Contents/Frameworks/Squirrel.framework/Versions/A/Squirrel' \
      'Contents/Frameworks/Squirrel.framework/Versions/A/Resources/ShipIt')
  fi
  command -v zstd > /dev/null || brew install zstd
  bash "$0" --input "$in/unsigned-desktop-macos-$arch.zip" --bundle "$app_name.app" \
    --arch "$arch" --bundle-id "$bundle_id" --executable "$app_name" --version "$OPENCODE_VERSION" \
    --entitlements "$release_dir/entitlements/desktop.plist" \
    --cli-entitlements "$release_dir/entitlements/desktop-cli.plist" \
    --macho-allowlist "$desktop_macho_allowlist" \
    --out "$out/opencode-desktop-mac-$arch.zip" \
    --tar-zst-out "$out/opencode-desktop-mac-$arch.tar.zst" \
    --dmg-out "$out/opencode-desktop-mac-$arch.dmg"
  exit 0
fi

input="" bundle="" arch="" out="" tar_zst_out="" dmg_out="" bundle_id="" executable="" version="" entitlements="" cli_entitlements=""
embed_framework="" split_wrapper_out="" macho_allowlist=""
while [ $# -gt 0 ]; do
  case "$1" in
    --input) input=$2; shift 2 ;;
    --bundle) bundle=$2; shift 2 ;;
    --arch) arch=$2; shift 2 ;;
    --out) out=$2; shift 2 ;;
    --tar-zst-out) tar_zst_out=$2; shift 2 ;;
    --dmg-out) dmg_out=$2; shift 2 ;;
    --bundle-id) bundle_id=$2; shift 2 ;;
    --executable) executable=$2; shift 2 ;;
    --version) version=$2; shift 2 ;;
    --entitlements) entitlements=$2; shift 2 ;;
    --cli-entitlements) cli_entitlements=$2; shift 2 ;;
    --embed-framework) embed_framework=$2; shift 2 ;;
    --split-wrapper-out) split_wrapper_out=$2; shift 2 ;;
    --macho-allowlist) macho_allowlist=$2; shift 2 ;;
    *) die "Unknown sign-macos-bundle.sh option: $1" ;;
  esac
done

[ -n "$input" ] && [ -f "$input" ] || die "Missing --input zip: $input"
[ -n "$bundle" ] && [ -n "$out" ] || die "Missing --bundle or --out"
[[ "$arch" = arm64 || "$arch" = x64 ]] || die "Unsupported --arch '$arch' (expected arm64 or x64)"
expected_cpu=$([ "$arch" = arm64 ] && echo arm64 || echo x86_64)
work=$(mktemp -d)
_cleanup_paths+=("$work")

check_zip_safety() {
  python3 - "$1" "$2" <<'PY' || die "Unsafe zip archive: $1"
import posixpath, sys, zipfile
zpath, root = sys.argv[1], sys.argv[2].rstrip("/")
with zipfile.ZipFile(zpath) as zf:
    infos = zf.infolist()
    if not infos:
        sys.exit("empty zip")
    for info in infos:
        fn = info.filename
        if fn.startswith("__MACOSX/") or fn == "__MACOSX":
            continue
        if "\\" in fn or fn.startswith("/"):
            sys.exit(f"unsafe path: {fn}")
        norm = fn.rstrip("/")
        parts = norm.split("/")
        if any(p in ("", ".", "..") for p in parts):
            sys.exit(f"unsafe segment: {fn}")
        if norm != root and not norm.startswith(root + "/"):
            sys.exit(f"outside bundle root '{root}': {fn}")
        ftype = (info.external_attr >> 16) & 0o170000
        if ftype not in (0, 0o100000, 0o040000, 0o120000):
            sys.exit(f"disallowed file type {oct(ftype)}: {fn}")
        if ftype == 0o120000:
            target = zf.read(info).decode("utf-8", "strict")
            if target.startswith("/") or ".framework/" not in norm + "/":
                sys.exit(f"disallowed symlink: {fn} -> {target}")
            resolved = posixpath.normpath(posixpath.join(posixpath.dirname(norm), target))
            if resolved != root and not resolved.startswith(root + "/"):
                sys.exit(f"escaping symlink: {fn} -> {target}")
PY
}

check_tree_safety() {
  local root_dir=$1 special
  special=$(find "$root_dir" ! -type d ! -type f ! -type l)
  [ -z "$special" ] || die "Unexpected special files in $root_dir: $special"
  python3 - "$root_dir" <<'PY' || die "Broken or escaping symlink in $root_dir"
import os, sys
root = os.path.realpath(sys.argv[1])
for dp, dns, fns in os.walk(root, followlinks=False):
    for n in dns + fns:
        p = os.path.join(dp, n)
        if os.path.islink(p):
            raw = os.readlink(p)
            tgt = os.path.realpath(p)
            if os.path.isabs(raw) or not os.path.exists(tgt) or os.path.commonpath([root, tgt]) != root:
                sys.exit(f"bad symlink: {p} -> {raw}")
PY
}

check_macho() {
  local root_dir=$1 allow=$2 found expected rel cpu
  found=$(cd "$root_dir" && find . -type f -print0 | while IFS= read -r -d '' f; do
    if file -b "$f" | grep -q 'Mach-O'; then printf '%s\n' "${f#./}"; fi
  done | LC_ALL=C sort)
  if [ -n "$allow" ]; then
    expected=$(printf '%s\n' "$allow" | sed '/^[[:space:]]*$/d' | LC_ALL=C sort)
    [ "$found" = "$expected" ] || die "Mach-O allowlist mismatch in $(basename "$root_dir"): expected=[$expected] found=[$found]"
  fi
  while IFS= read -r rel; do
    [ -n "$rel" ] || continue
    cpu=$(lipo -archs "$root_dir/$rel")
    [ "$cpu" = "$expected_cpu" ] || die "$rel has arch '$cpu', expected '$expected_cpu'"
  done <<< "$found"
}

check_plist() {
  local plist=$1 eid=$2 eexe=$3 ever=$4 ebuild=${5:-}
  [ -f "$plist" ] && [ ! -L "$plist" ] || die "Missing Info.plist: $plist"
  [ -z "$eid" ] || [ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$plist")" = "$eid" ] || die "$plist CFBundleIdentifier != $eid"
  [ -z "$eexe" ] || [ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$plist")" = "$eexe" ] || die "$plist CFBundleExecutable != $eexe"
  [ -z "$ever" ] || [ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$plist")" = "$ever" ] || die "$plist CFBundleShortVersionString != $ever"
  if [ -n "$ebuild" ]; then
    [ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleVersion' "$plist")" = "$ebuild" ] || die "$plist CFBundleVersion != $ebuild"
  elif [ -n "$ever" ]; then
    [ -n "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleVersion' "$plist")" ] || die "$plist CFBundleVersion is empty"
  fi
}

check_zip_safety "$input" "$bundle"
mkdir -p "$work/in"
/usr/bin/ditto -x -k --norsrc "$input" "$work/in"
rm -rf "$work/in/__MACOSX"
target="$work/in/$bundle"
[ -d "$target" ] && [ ! -L "$target" ] && [ "$(find "$work/in" -mindepth 1 -maxdepth 1 | wc -l | tr -d ' ')" = 1 ] ||
  die "Archive $input must contain exactly one top-level directory '$bundle'"
check_tree_safety "$target"

if [ "$bundle" = "OpenCode Browser Engine.app" ]; then
  check_plist "$target/Contents/Info.plist" "${bundle_id:-co.anomaly.opencode.browser-engine}" "opencode-browser-engine" "$version" "$version"
  expected_helpers=$(printf '%s\n' \
    'Contents/Frameworks/opencode-browser-engine Helper (Alerts).app' \
    'Contents/Frameworks/opencode-browser-engine Helper (GPU).app' \
    'Contents/Frameworks/opencode-browser-engine Helper (Plugin).app' \
    'Contents/Frameworks/opencode-browser-engine Helper (Renderer).app' \
    'Contents/Frameworks/opencode-browser-engine Helper.app' | LC_ALL=C sort)
  found_helpers=$(cd "$target" && find . -mindepth 1 -name '*.app' -print | sed 's|^\./||' | LC_ALL=C sort)
  [ "$found_helpers" = "$expected_helpers" ] || die "Helper .app mismatch: $found_helpers"
  for pair in "Helper:helper" "Helper (GPU):helper-gpu" "Helper (Renderer):helper-renderer" "Helper (Plugin):helper-plugin" "Helper (Alerts):helper-alerts"; do
    hsuf=${pair%%:*} hid=${pair#*:} hname="opencode-browser-engine $hsuf"
    happ="$target/Contents/Frameworks/$hname.app"
    check_plist "$happ/Contents/Info.plist" "co.anomaly.opencode.browser-engine.$hid" "$hname" "$version" "$version"
    [ -f "$happ/Contents/MacOS/$hname" ] && [ ! -L "$happ/Contents/MacOS/$hname" ] || die "Missing helper binary: $hname"
  done
  [ -z "$embed_framework" ] || [ ! -e "$target/Contents/Frameworks/Chromium Embedded Framework.framework" ] ||
    die "Wrapper bundle must not already contain Chromium Embedded Framework.framework"
elif [ "$bundle" = "OpenCode Office Engine.app" ]; then
  check_plist "$target/Contents/Info.plist" "${bundle_id:-co.anomaly.opencode.office-engine}" "opencode-office-engine" "$version" "$version"
  [ -z "$(find "$target" ! -type d ! -type f)" ] || die "Office engine bundle must not contain symlinks"
  found_files=$(cd "$target" && find . -type f -print | sed 's|^\./||' | LC_ALL=C sort)
  [ "$found_files" = "$(printf 'Contents/Info.plist\nContents/MacOS/opencode-office-engine')" ] || die "Unexpected files in Office Engine: $found_files"
elif [ -n "$bundle_id" ] || [ -n "$executable" ] || [ -n "$version" ]; then
  check_plist "$target/Contents/Info.plist" "$bundle_id" "$executable" "$version"
  if [ -d "$target/Contents/Frameworks/Squirrel.framework" ]; then
    check_plist "$target/Contents/Frameworks/Squirrel.framework/Versions/A/Resources/Info.plist" \
      "${bundle_id:+$bundle_id.squirrel-bridge}" "Squirrel" "1.0" "1"
  fi
fi
check_macho "$target" "$macho_allowlist"

embedded_dest="" fw_src=""
if [ -n "$embed_framework" ]; then
  [ -f "$embed_framework" ] || die "Missing --embed-framework zip: $embed_framework"
  fw_name="Chromium Embedded Framework.framework"
  check_zip_safety "$embed_framework" "$fw_name"
  mkdir -p "$work/fw_in"
  /usr/bin/ditto -x -k --norsrc "$embed_framework" "$work/fw_in"
  rm -rf "$work/fw_in/__MACOSX"
  fw_src="$work/fw_in/$fw_name"
  [ -d "$fw_src" ] && [ ! -L "$fw_src" ] && [ "$(find "$work/fw_in" -mindepth 1 -maxdepth 1 | wc -l | tr -d ' ')" = 1 ] ||
    die "Embedded framework zip must hold exactly $fw_name"
  check_tree_safety "$fw_src"
  check_macho "$fw_src" "$(printf 'Chromium Embedded Framework\nLibraries/libcef_sandbox.dylib')"
  if ! dry_run; then codesign --verify --deep --strict --verbose=2 "$fw_src"; fi
  embedded_dest="$target/Contents/Frameworks/$fw_name"
  mkdir -p "$target/Contents/Frameworks"
  /usr/bin/ditto "$fw_src" "$embedded_dest"
fi

identity=- timestamp=--timestamp=none keychain_args=()
if ! dry_run; then
  identity=$(security find-identity -v -p codesigning build.keychain | sed -n 's/.*"\(Developer ID Application:.*\)"/\1/p' | head -n 1)
  [ -n "$identity" ] || die "Developer ID Application identity not found in build.keychain"
  timestamp=--timestamp
  keychain_args=(--keychain build.keychain)
fi

do_sign() {
  local path=$1 ent=${2:-}
  if [ -n "$ent" ]; then
    run_codesign_locked --force "$timestamp" --options runtime ${keychain_args[@]+"${keychain_args[@]}"} --entitlements "$ent" --sign "$identity" "$path"
  else
    run_codesign_locked --force "$timestamp" --options runtime ${keychain_args[@]+"${keychain_args[@]}"} --sign "$identity" "$path"
  fi
}

submit_notary() {
  local archive=$1 tag key out_json id status
  tag=$(basename "$archive")
  key="$work/notary-$tag.p8"
  out_json="$work/notary-$tag.json"
  [ -n "${APPLE_NOTARY_KEY:-}" ] && [ -n "${APPLE_NOTARY_KEY_ID:-}" ] && [ -n "${APPLE_NOTARY_ISSUER_ID:-}" ] ||
    die "APPLE_NOTARY_KEY, APPLE_NOTARY_KEY_ID, and APPLE_NOTARY_ISSUER_ID are required"
  (umask 077; printf '%s\n' "$APPLE_NOTARY_KEY" > "$key")
  xcrun notarytool submit "$archive" --key "$key" --key-id "$APPLE_NOTARY_KEY_ID" --issuer "$APPLE_NOTARY_ISSUER_ID" \
    --wait --timeout 45m --output-format json > "$out_json"
  id=$(jq -r '.id // empty' "$out_json") status=$(jq -r '.status // empty' "$out_json")
  if [ "$status" != Accepted ]; then
    [ -z "$id" ] || xcrun notarytool log "$id" --key "$key" --key-id "$APPLE_NOTARY_KEY_ID" --issuer "$APPLE_NOTARY_ISSUER_ID" >&2 || true
    rm -f "$key"
    die "Apple notarization failed for $(basename "$archive") (status=$status id=$id)"
  fi
  rm -f "$key"
  echo "ok - notarized $(basename "$archive") (id=$id)"
}

if [[ "$bundle" == *.framework ]]; then
  main_fw_bin="$target/${bundle%.framework}"
  find "$target" -type f -print0 | while IFS= read -r -d '' f; do
    if [ "$f" != "$main_fw_bin" ] && file -b "$f" | grep -q 'Mach-O'; then do_sign "$f"; fi
  done
  do_sign "$target"
  codesign --verify --deep --strict --verbose=2 "$target"
  mkdir -p "$(dirname "$out")"; rm -f "$out"
  /usr/bin/ditto -c -k --norsrc --keepParent "$target" "$out"
  if ! dry_run; then submit_notary "$out"; fi
  exit 0
fi

# Sign .app deepest-first while leaving an already-signed embedded framework untouched.
# Defined as a function so macOS /bin/bash 3.2 does not misparse `case ...)` inside `< <(...)`.
list_sign_items() {
  local prune_path="${embedded_dest:-/__none__}" f app_dir app_exe fw_parent fw_ver_dir fw_bundle
  {
    find "$target/Contents" \( -path "$prune_path" -prune \) -o -type f -print0 | while IFS= read -r -d '' f; do
      case "$f" in
        *.app/Contents/MacOS/*)
          app_dir=${f%/Contents/MacOS/*}
          app_exe=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$app_dir/Contents/Info.plist" 2>/dev/null || true)
          if [ -n "$app_exe" ] && [ "$f" = "$app_dir/Contents/MacOS/$app_exe" ]; then
            continue
          fi
          ;;
        *.framework/Versions/*/*)
          fw_parent=${f%/*}; fw_ver_dir=${fw_parent%/*}; fw_bundle=${fw_ver_dir%/*}
          if [ "${fw_ver_dir##*/}" = Versions ] && [ "${fw_bundle##*/}" = "${f##*/}.framework" ]; then
            continue
          fi
          ;;
      esac
      if file -b "$f" | grep -q 'Mach-O'; then printf '%s\n' "$f"; fi
    done
    find "$target/Contents" \( -path "$prune_path" -prune \) -o -type d \( -name '*.app' -o -name '*.framework' \) -print
  } | awk -F/ '{ print NF "\t" $0 }' | sort -t "$(printf '\t')" -k1,1nr | cut -f2-
}
while IFS= read -r item; do
  [ -n "$item" ] || continue
  if [ "$item" = "$target/Contents/Resources/opencode-cli" ] && [ -n "$cli_entitlements" ]; then
    do_sign "$item" "$cli_entitlements"
  elif [[ "$item" == *.app ]]; then
    do_sign "$item" "$entitlements"
  else
    do_sign "$item"
  fi
done < <(list_sign_items)
do_sign "$target" "$entitlements"
codesign --verify --deep --strict --verbose=2 "$target"

if ! dry_run; then
  /usr/bin/ditto -c -k --norsrc --keepParent "$target" "$work/notarize.zip"
  submit_notary "$work/notarize.zip"
  xcrun stapler staple "$target"
  xcrun stapler validate "$target"
  spctl --assess --type execute --verbose=2 "$target"
fi

dmg_notary_pid=""
if [ -n "$dmg_out" ]; then
  mkdir -p "$(dirname "$dmg_out")" "$work/dmg"; rm -f "$dmg_out"
  cp -cR "$target" "$work/dmg/$bundle" 2>/dev/null || /usr/bin/ditto "$target" "$work/dmg/$bundle"
  ln -s /Applications "$work/dmg/Applications"
  hdiutil create -quiet -fs APFS -format ULFO -volname "${bundle%.app}" -srcfolder "$work/dmg" -ov "$dmg_out"
  if ! dry_run; then
    run_codesign_locked --force --timestamp ${keychain_args[@]+"${keychain_args[@]}"} --sign "$identity" "$dmg_out"
    ( submit_notary "$dmg_out" ) &
    dmg_notary_pid=$!
    _child_pids+=("$dmg_notary_pid")
  fi
fi

mkdir -p "$(dirname "$out")"; rm -f "$out"
/usr/bin/ditto -c -k --norsrc --keepParent "$target" "$out"

if [ -n "$tar_zst_out" ]; then
  mkdir -p "$(dirname "$tar_zst_out")"; rm -f "$tar_zst_out"
  zstd_level=$([ "${OPENCODE_CHANNEL:-dev}" = latest ] && echo 19 || echo 3)
  COPYFILE_DISABLE=1 /usr/bin/tar --format paxr --no-xattrs --no-mac-metadata -C "$work/in" -cf - "$bundle" | zstd -T0 -"$zstd_level" -q -o "$tar_zst_out"
fi

if [ -n "$dmg_notary_pid" ]; then
  wait "$dmg_notary_pid"
  _child_pids=()
  xcrun stapler staple "$dmg_out"
  xcrun stapler validate "$dmg_out"
fi

if [ -n "$split_wrapper_out" ]; then
  [ -n "$embedded_dest" ] || die "--split-wrapper-out requires --embed-framework"
  rm -rf "$embedded_dest"
  grep -Fq '<key>Frameworks/Chromium Embedded Framework.framework</key>' "$target/Contents/_CodeSignature/CodeResources" ||
    die "Wrapper CodeResources does not seal Frameworks/Chromium Embedded Framework.framework"
  mkdir -p "$(dirname "$split_wrapper_out")"; rm -f "$split_wrapper_out"
  /usr/bin/ditto -c -k --norsrc --keepParent "$target" "$split_wrapper_out"
  # Rejoin sanity check: cloning cached CEF back into the split wrapper must verify identically.
  mkdir -p "$work/rejoin"
  /usr/bin/ditto -x -k --norsrc "$split_wrapper_out" "$work/rejoin"
  cp -cR "$fw_src" "$work/rejoin/$bundle/Contents/Frameworks/Chromium Embedded Framework.framework" 2>/dev/null ||
    /usr/bin/ditto "$fw_src" "$work/rejoin/$bundle/Contents/Frameworks/Chromium Embedded Framework.framework"
  codesign --verify --deep --strict "$work/rejoin/$bundle"
  if ! dry_run; then xcrun stapler validate "$work/rejoin/$bundle"; fi
  echo "ok - verified split wrapper rejoin ($bundle, $arch)"
fi