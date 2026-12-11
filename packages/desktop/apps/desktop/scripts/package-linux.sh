#!/usr/bin/env bash
# Package a native release build. All three formats install the same executable.
set -euo pipefail
bin=$(realpath "${1:?usage: package-linux.sh binary output-directory}")
mkdir -p "${2:?missing output directory}"
out=$(realpath "$2")
version=${OPENCODE_RUNE_VERSION:?}
expected="opencode-rune $version (${OPENCODE_RUNE_BUILD_CHANNEL:?})"
[[ $("$bin" --version) == "$expected" ]] || { echo "Expected $expected" >&2; exit 1; }

# The stable channel is the production OpenCode: its name, icons and window class (the app id
# `apps/desktop/src/workspace/lifecycle/launch/boot.rs` sets), not the Rune build's.
if [[ $OPENCODE_RUNE_BUILD_CHANNEL == stable ]]; then
  app_name=OpenCode wm_class=ai.opencode.desktop icon_assets=$(dirname "$0")/../assets/icon-prod
else
  app_name="OpenCode (Rune)" wm_class=opencode-rune icon_assets=$(dirname "$0")/../assets/icon
fi

machine=$(uname -m)
case $machine in
  x86_64) arch=x64 deb_arch=amd64 runtime_asset_id=326011592 runtime_sha=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d ;;
  aarch64) arch=arm64 deb_arch=arm64 runtime_asset_id=326011362 runtime_sha=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444 ;;
  *) echo "Unsupported machine: $machine" >&2; exit 1 ;;
esac
stem="$out/OpenCode-Rune-$version-linux-$arch"
work=$(mktemp -d "$out/.package.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
repo_root=$(realpath "$(dirname "$0")/../../..")
root=$work/root
# Standard hicolor-icon-theme sizes (freedesktop hicolor index.theme stops at 512x512; 1024x1024
# is not listed in index.theme so KDE/GTK icon loaders ignore it).
icon_dir=share/icons/hicolor
icon=$icon_dir/512x512/apps/opencode-rune.png
desktop=share/applications/$wm_class.desktop
doc=share/doc/opencode-rune
# The app's own URL scheme, as the binary has it (`win_install::Product::from_build`): the one
# the build was given, else the channel's. The desktop file claims it, so `xdg-open` and a
# browser hand its links to the app (the OpenCode Console's return after a sign-in is one);
# a running app gets them from the new process (`rune::single_instance`).
scheme=${OPENCODE_RUNE_URL_SCHEME:-}
if [[ -z $scheme ]]; then
  case $OPENCODE_RUNE_BUILD_CHANNEL in
    local) scheme=opencode-rune-dev ;;
    stable | beta) scheme=opencode-rune-$OPENCODE_RUNE_BUILD_CHANNEL ;;
    *) scheme=opencode-rune ;;
  esac
fi
scheme=${scheme,,}
install -Dm755 "$bin" "$root/usr/bin/opencode-rune"
# Strip opencode-rune, removing ~45 MB of .symtab/.strtab while keeping .eh_frame for panic
# unwinding. RPM disables __strip globally so bundled opencode-cli's EOF Bun payload stays intact.
if [ "${OPENCODE_RUNE_KEEP_SYMBOLS:-0}" != "1" ]; then
  if command -v strip >/dev/null 2>&1; then
    strip --strip-unneeded "$root/usr/bin/opencode-rune"
    "$root/usr/bin/opencode-rune" --unwind-check >/dev/null
  else
    echo "package-linux: strip not found; shipping unstripped opencode-rune" >&2
  fi
fi
office_out=$("$root/usr/bin/opencode-rune" --office-check 2>&1) || {
  echo "package-linux: staged --office-check failed: $office_out" >&2
  exit 1
}
echo "package-linux: $office_out" >&2
cli_rpm_files=""
if [ "${OPENCODE_RUNE_BUNDLE_CLI:-1}" != "0" ]; then
  bash "$repo_root/scripts/guardrails/run-js.sh" "$repo_root/scripts/fetch-cli.mjs" \
    --target "linux-$arch" --dest "$root/usr/share/opencode-rune" --channel "$OPENCODE_RUNE_BUILD_CHANNEL"
  cli_rpm_files=$'/usr/share/opencode-rune/opencode-cli\n/usr/share/opencode-rune/opencode-cli.version'
fi
icon_rpm_files=""
for size in 16 22 24 32 48 64 128 256; do
  rel="$icon_dir/${size}x${size}/apps/opencode-rune.png"
  install -Dm644 "$icon_assets/linux/${size}.png" "$root/usr/$rel"
  icon_rpm_files+=$'\n'"/usr/$rel"
done
install -Dm644 "$icon_assets/art-512.png" "$root/usr/$icon"
icon_rpm_files+=$'\n'"/usr/$icon"
icon_rpm_files=${icon_rpm_files#$'\n'}
install -Dm644 "$repo_root/LICENSE" "$root/usr/$doc/LICENSE"
install -Dm644 "$repo_root/THIRD_PARTY_NOTICES.md" "$root/usr/$doc/THIRD_PARTY_NOTICES.md"
# Ubuntu 24.04+ restricts unprivileged user namespaces (`kernel.apparmor_restrict_unprivileged_userns=1`).
# Ship an AppArmor 4.0 profile (loaded in postinst only when apparmor_parser supports abi/4.0,
# matching official Electron's .deb template) so Chromium's Linux sandbox works without --no-sandbox.
apparmor_src=share/opencode-rune/apparmor-profile
mkdir -p "$root/usr/share/opencode-rune"
cat > "$root/usr/$apparmor_src" <<'EOF'
abi <abi/4.0>,
include <tunables/global>

profile opencode-rune-browser-engine "@{HOME}/.local/state/co.anomaly.opencode/browser-engine/[0-9]*/OpenCode Browser Engine/opencode-browser-engine{,-helper}" flags=(unconfined) {
  userns,

  # Site-specific additions and overrides. See local/README for details.
  include if exists <local/opencode-rune-browser-engine>
}
EOF
chmod 0644 "$root/usr/$apparmor_src"
mkdir -p "$root/usr/share/applications"
cat > "$root/usr/$desktop" <<EOF
[Desktop Entry]
Type=Application
Name=$app_name
Exec=opencode-rune %u
Icon=opencode-rune
StartupWMClass=$wm_class
Categories=Development;
Terminal=false
MimeType=x-scheme-handler/$scheme;
EOF

# Type 2 AppImage: a pinned architecture-specific runtime followed by the AppDir as squashfs.
# Reuse a verified cached runtime if present; otherwise retry across the release URL and the GitHub
# REST API asset endpoint (curl's built-in --retry ignores non-standard status codes like HTTP 618).
fetch_appimage_runtime() {
  local dest=$1
  local cache_file=${OPENCODE_RUNE_APPIMAGE_RUNTIME:-"${XDG_CACHE_HOME:-$HOME/.cache}/opencode-rune/appimage-runtime/20251108/runtime-$machine"}
  if [[ -f "$cache_file" ]] && echo "$runtime_sha  $cache_file" | sha256sum --check --status 2>/dev/null; then
    cp "$cache_file" "$dest"
    return 0
  fi

  local release_url="https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-$machine"
  local api_url="https://api.github.com/repos/AppImage/type2-runtime/releases/assets/$runtime_asset_id"
  local token=${GH_TOKEN:-${GITHUB_TOKEN:-}}
  local tmp="$work/runtime.part"
  local err_file="$work/runtime.err"

  try_fetch() {
    local label=$1 url=$2; shift 2
    local attempt http_info http_code eff_url rc size snippet curl_err
    for attempt in 1 2 3; do
      rm -f "$tmp" "$err_file"
      set +e
      http_info=$(curl --silent --show-error --location --max-time 60 \
        --user-agent "opencode-rune-package-linux" "$@" \
        --write-out '%{http_code} %{url_effective}' -o "$tmp" "$url" 2>"$err_file")
      rc=$?
      set -e
      http_code=${http_info%% *}
      eff_url=${http_info#* }
      if [[ $rc -eq 0 && $http_code == "200" ]] && echo "$runtime_sha  $tmp" | sha256sum --check --status 2>/dev/null; then
        mv "$tmp" "$dest"
        if mkdir -p "$(dirname "$cache_file")" 2>/dev/null; then
          cp "$dest" "$cache_file" 2>/dev/null || true
        fi
        return 0
      fi
      snippet=""
      if [[ -s "$tmp" ]]; then
        size=$(stat -c %s "$tmp" 2>/dev/null || echo 9999)
        if [[ $size -le 4096 ]]; then
          snippet=$(tr '\r\n' ' ' <"$tmp" | cut -c1-300)
        fi
      fi
      curl_err=""
      if [[ -s "$err_file" ]]; then
        curl_err=$(tr '\r\n' ' ' <"$err_file" | cut -c1-200)
      fi
      echo "package-linux: runtime fetch ($label, attempt $attempt/3) failed: curl=$rc http=${http_code:-?} url=${eff_url:-$url}${curl_err:+ err=$curl_err}${snippet:+ body=$snippet}" >&2
      sleep $((attempt * 2))
    done
    return 1
  }

  local -a api_headers=(-H "Accept: application/octet-stream")
  if [[ -n "$token" ]]; then
    api_headers+=(-H "Authorization: Bearer $token")
  fi

  try_fetch "release-url" "$release_url" \
    || try_fetch "github-api" "$api_url" "${api_headers[@]}" \
    || try_fetch "release-http1.1" "$release_url" --http1.1 \
    || try_fetch "github-api-http1.1" "$api_url" --http1.1 "${api_headers[@]}"
}

fetch_appimage_runtime "$work/runtime"
echo "$runtime_sha  $work/runtime" | sha256sum --check --status
mkdir "$work/AppDir"
cp -al "$root/usr" "$work/AppDir/"
ln -s usr/bin/opencode-rune "$work/AppDir/AppRun"
ln -s "usr/$icon" "$work/AppDir/opencode-rune.png"
ln -s "usr/$icon" "$work/AppDir/.DirIcon"
ln -s "usr/$desktop" "$work/AppDir/$wm_class.desktop"
# Pinned type2-runtime 20251108 links libzstd statically into squashfuse 0.5.2.
mksquashfs "$work/AppDir" "$work/app.squashfs" -root-owned -noappend -comp zstd -Xcompression-level 19 -no-progress
cat "$work/runtime" "$work/app.squashfs" > "$stem.AppImage"
chmod +x "$stem.AppImage"
[[ $(cd "$work" && "$stem.AppImage" --appimage-extract-and-run --version) == "$expected" ]]
# Tilde sorts prereleases before stable; the run number stays numeric for upgrades.
# deb and rpm versions can't carry '-': 0.0.0-dev-484 is 0.0.0~dev.484, 0.0.0-pr-12-3 is 0.0.0~pr.12.3.
pkg_version=${version/-/\~}
pkg_version=${pkg_version//-/.}
mkdir -p "$work/rpm"
cat > "$work/app.spec" <<EOF
%global __provides_exclude_from ^/usr/lib/opencode-rune/.*$
Name: opencode-rune
Version: $pkg_version
Release: 1
Summary: $app_name desktop client
License: MIT
Requires: libxkbcommon, fontconfig

%description
$app_name native desktop client.

%install
mkdir -p "%{buildroot}"
cp -a "$root/usr" "%{buildroot}/"

%files
/usr/bin/opencode-rune
$icon_rpm_files
/usr/$desktop
/usr/$doc/LICENSE
/usr/$doc/THIRD_PARTY_NOTICES.md
/usr/$apparmor_src
$cli_rpm_files

%post
if command -v apparmor_status >/dev/null 2>&1 && apparmor_status --enabled >/dev/null 2>&1; then
  if command -v apparmor_parser >/dev/null 2>&1 && apparmor_parser --skip-kernel-load --debug /usr/$apparmor_src >/dev/null 2>&1; then
    install -Dm644 /usr/$apparmor_src /etc/apparmor.d/opencode-rune-browser-engine || true
    if ! { [ -x /usr/bin/ischroot ] && /usr/bin/ischroot; }; then
      apparmor_parser --replace --write-cache --skip-read-cache /etc/apparmor.d/opencode-rune-browser-engine || true
    fi
  fi
fi
# The desktop file's scheme and hicolor icons, known to the desktop at once.
if command -v update-desktop-database >/dev/null 2>&1; then update-desktop-database -q /usr/share/applications || true; fi
if [ -d /usr/share/icons/hicolor ]; then
  touch --no-create /usr/share/icons/hicolor || true
  if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
  elif command -v gtk4-update-icon-cache >/dev/null 2>&1; then
    gtk4-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
  fi
fi

%postun
if command -v update-desktop-database >/dev/null 2>&1; then update-desktop-database -q /usr/share/applications || true; fi
if [ -d /usr/share/icons/hicolor ]; then
  touch --no-create /usr/share/icons/hicolor || true
  if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
  elif command -v gtk4-update-icon-cache >/dev/null 2>&1; then
    gtk4-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
  fi
fi
if [ "\$1" = "0" ] && [ -f /etc/apparmor.d/opencode-rune-browser-engine ]; then
  if command -v apparmor_parser >/dev/null 2>&1 && ! { [ -x /usr/bin/ischroot ] && /usr/bin/ischroot; }; then
    apparmor_parser --remove /etc/apparmor.d/opencode-rune-browser-engine >/dev/null 2>&1 || true
  fi
  rm -f /etc/apparmor.d/opencode-rune-browser-engine
fi
EOF
# Keep __strip a no-op: opencode-cli is a Bun single-file executable whose payload sits at EOF.
# Use multi-threaded zstd level 19 payload (RPM 4.14+: Fedora 31+, RHEL 8+, openSUSE, Ubuntu 20.04+).
rpmbuild -bb --define "_topdir $work/rpm" --define 'debug_package %{nil}' --define '__strip /bin/true' --define '_binary_payload w19T0.zstdio' "$work/app.spec"
cp "$work/rpm/RPMS/$machine/"*.rpm "$stem.rpm"
[[ $(rpm -qp --qf '%{PAYLOADCOMPRESSOR}' "$stem.rpm") == zstd ]]
rpm -qp --list "$stem.rpm" | grep -Fx /usr/bin/opencode-rune
for size in 16 22 24 32 48 64 128 256 512; do
  rpm -qp --list "$stem.rpm" | grep -Fx "/usr/$icon_dir/${size}x${size}/apps/opencode-rune.png"
done
mkdir "$root/DEBIAN"
cat > "$root/DEBIAN/control" <<EOF
Package: opencode-rune
Version: $pkg_version
Architecture: $deb_arch
Maintainer: Anomaly <support@opencode.ai>
Depends: libc6, libgcc-s1, libstdc++6, libasound2, libfontconfig1, libxkbcommon0, libwayland-client0, libx11-6
Description: $app_name native desktop client
EOF
cat > "$root/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if [ "${1:-}" = "configure" ]; then
  if command -v apparmor_status >/dev/null 2>&1 && apparmor_status --enabled >/dev/null 2>&1; then
    SRC=/usr/share/opencode-rune/apparmor-profile
    DST=/etc/apparmor.d/opencode-rune-browser-engine
    if command -v apparmor_parser >/dev/null 2>&1 && apparmor_parser --skip-kernel-load --debug "$SRC" >/dev/null 2>&1; then
      install -Dm644 "$SRC" "$DST"
      if ! { [ -x /usr/bin/ischroot ] && /usr/bin/ischroot; }; then
        apparmor_parser --replace --write-cache --skip-read-cache "$DST" || true
      fi
    fi
  fi
  # The desktop file's scheme and hicolor icons, known to the desktop at once.
  if command -v update-desktop-database >/dev/null 2>&1; then update-desktop-database -q /usr/share/applications || true; fi
  if [ -d /usr/share/icons/hicolor ]; then
    touch --no-create /usr/share/icons/hicolor || true
    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
      gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
    elif command -v gtk4-update-icon-cache >/dev/null 2>&1; then
      gtk4-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
    fi
  fi
fi
EOF
cat > "$root/DEBIAN/postrm" <<'EOF'
#!/bin/sh
set -e
if [ "${1:-}" = "remove" ] || [ "${1:-}" = "purge" ]; then
  DST=/etc/apparmor.d/opencode-rune-browser-engine
  if [ -f "$DST" ]; then
    if command -v apparmor_parser >/dev/null 2>&1 && ! { [ -x /usr/bin/ischroot ] && /usr/bin/ischroot; }; then
      apparmor_parser --remove "$DST" >/dev/null 2>&1 || true
    fi
    rm -f "$DST"
  fi
  if command -v update-desktop-database >/dev/null 2>&1; then update-desktop-database -q /usr/share/applications || true; fi
  if [ -d /usr/share/icons/hicolor ]; then
    touch --no-create /usr/share/icons/hicolor || true
    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
      gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
    elif command -v gtk4-update-icon-cache >/dev/null 2>&1; then
      gtk4-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
    fi
  fi
fi
EOF
chmod 0755 "$root/DEBIAN/postinst" "$root/DEBIAN/postrm"
dpkg-deb -Zzstd -z19 --root-owner-group --build "$root" "$stem.deb"
dpkg-deb --extract "$stem.deb" "$work/installed"
[[ $("$work/installed/usr/bin/opencode-rune" --version) == "$expected" ]]
# The installed desktop file takes a link, matches the window's app_id/WM_CLASS, and ships hicolor icons.
grep -Fxq "Exec=opencode-rune %u" "$work/installed/usr/$desktop"
grep -Fxq "Icon=opencode-rune" "$work/installed/usr/$desktop"
grep -Fxq "StartupWMClass=$wm_class" "$work/installed/usr/$desktop"
grep -Fxq "Name=$app_name" "$work/installed/usr/$desktop"
grep -Fxq "MimeType=x-scheme-handler/$scheme;" "$work/installed/usr/$desktop"
for size in 16 22 24 32 48 64 128 256 512; do
  [[ -f "$work/installed/usr/$icon_dir/${size}x${size}/apps/opencode-rune.png" ]]
done
