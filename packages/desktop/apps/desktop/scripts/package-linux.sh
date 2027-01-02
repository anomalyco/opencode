#!/usr/bin/env bash
# Package a native release build (AppImage, .deb, .rpm, and deterministic .tar.zst).
set -euo pipefail
bin=$(realpath "${1:?usage: package-linux.sh binary output-directory}")
mkdir -p "${2:?missing output directory}"
out=$(realpath "$2")
version=${OPENCODE_RUNE_VERSION:?}
expected="opencode-rune $version (${OPENCODE_RUNE_BUILD_CHANNEL:?})"
[[ $("$bin" --version) == "$expected" ]] || { echo "Expected $expected" >&2; exit 1; }

# Match official OpenCode channel identities, icons, and window classes
# (packages/desktop/src/main/identity.ts; apps/desktop/src/workspace/lifecycle/launch/boot.rs).
case $OPENCODE_RUNE_BUILD_CHANNEL in
  stable)
    app_name=${OPENCODE_RUNE_APP_NAME:-OpenCode}
    wm_class=${OPENCODE_RUNE_BUNDLE_ID:-ai.opencode.desktop}
    icon_assets=$(dirname "$0")/../assets/icon-prod
    slug=opencode
    deb_replaces=$'Replaces: opencode\n'
    compat_relaunch_dir=opt/OpenCode
    compat_relaunch_link=opt/OpenCode/ai.opencode
    ;;
  dev)
    app_name=${OPENCODE_RUNE_APP_NAME:-OpenCode Dev}
    wm_class=${OPENCODE_RUNE_BUNDLE_ID:-ai.opencode.desktop.dev}
    icon_assets=$(dirname "$0")/../assets/icon-dev
    slug=opencode-dev
    deb_replaces=$'Replaces: opencode-dev\n'
    compat_relaunch_dir="opt/OpenCode Dev"
    compat_relaunch_link="opt/OpenCode Dev/ai.opencode.desktop.dev"
    ;;
  beta)
    app_name=${OPENCODE_RUNE_APP_NAME:-OpenCode (Rune) Beta}
    wm_class=${OPENCODE_RUNE_BUNDLE_ID:-opencode-rune}
    icon_assets=$(dirname "$0")/../assets/icon
    slug=opencode-rune
    deb_replaces=
    compat_relaunch_dir=
    compat_relaunch_link=
    ;;
  *)
    app_name=${OPENCODE_RUNE_APP_NAME:-OpenCode Dev}
    wm_class=${OPENCODE_RUNE_BUNDLE_ID:-ai.opencode.desktop.local}
    icon_assets=$(dirname "$0")/../assets/icon-dev
    slug=opencode-dev-local
    deb_replaces=
    compat_relaunch_dir=
    compat_relaunch_link=
    ;;
esac

machine=$(uname -m)
case $machine in
  x86_64) arch=x64 deb_arch=amd64 runtime_asset_id=326011592 runtime_sha=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d ;;
  aarch64) arch=arm64 deb_arch=arm64 runtime_asset_id=326011362 runtime_sha=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444 ;;
  *) echo "Unsupported machine: $machine" >&2; exit 1 ;;
esac
stem="$out/OpenCode-Rune-$version-linux-$arch"
work=$(mktemp -d "$out/.package.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
script_dir=$(cd "$(dirname "$0")" && pwd)
repo_root=$(realpath "$script_dir/../../..")
root=$work/root
# Standard hicolor-icon-theme sizes (freedesktop hicolor index.theme stops at 512x512; 1024x1024
# is not listed in index.theme so KDE/GTK icon loaders ignore it).
icon_dir=share/icons/hicolor
icon=$icon_dir/512x512/apps/$slug.png
desktop=share/applications/$wm_class.desktop
doc=share/doc/$slug
# The app's own URL scheme, as the binary has it (`win_install::Product::from_build`): the one
# the build was given, else the channel's. The desktop file claims it, so `xdg-open` and a
# browser hand its links to the app (the OpenCode Console's return after a sign-in is one);
# a running app gets them from the new process (`rune::single_instance`).
scheme=${OPENCODE_RUNE_URL_SCHEME:-}
if [[ -z $scheme ]]; then
  case $OPENCODE_RUNE_BUILD_CHANNEL in
    stable|dev) scheme=opencode ;;
    beta) scheme=opencode-rune-beta ;;
    *) scheme=opencode-local ;;
  esac
fi
scheme=${scheme,,}
install -Dm755 "$bin" "$root/usr/bin/$slug"
# Strip the executable, removing ~45 MB of .symtab/.strtab while keeping .eh_frame for panic
# unwinding. RPM disables __strip globally so bundled opencode-cli's EOF Bun payload stays intact.
if [ "${OPENCODE_RUNE_KEEP_SYMBOLS:-0}" != "1" ]; then
  if command -v strip >/dev/null 2>&1; then
    strip --strip-unneeded "$root/usr/bin/$slug"
    "$root/usr/bin/$slug" --unwind-check >/dev/null
  else
    echo "package-linux: strip not found; shipping unstripped $slug" >&2
  fi
fi
check_elf_glibc() {
  local elf=$1
  local max_glibc=$2
  command -v readelf >/dev/null 2>&1 || {
    echo "package-linux: readelf not found (install binutils) while OPENCODE_RUNE_MAX_GLIBC=$max_glibc is set" >&2
    return 1
  }
  local elf_info
  elf_info=$(readelf -dV "$elf")
  if grep -E '\(NEEDED\).*\[libstdc\+\+\.so\.6\]' <<< "$elf_info" >/dev/null; then
    echo "package-linux: $elf dynamically links libstdc++.so.6 (DT_NEEDED):" >&2
    grep -E '\(NEEDED\)' <<< "$elf_info" >&2 || true
    return 1
  fi
  local versions ver highest max_found=""
  local -a bad=()
  versions=$(grep -Eo 'GLIBC_[0-9]+(\.[0-9]+)+' <<< "$elf_info" | sed 's/^GLIBC_//' | sort -uV || true)
  while IFS= read -r ver; do
    [ -n "$ver" ] || continue
    max_found="$ver"
    highest=$(printf '%s\n%s\n' "$max_glibc" "$ver" | sort -V | tail -n1)
    if [ "$highest" != "$max_glibc" ]; then
      bad+=("GLIBC_$ver")
    fi
  done <<< "$versions"
  if [ "${#bad[@]}" -gt 0 ]; then
    echo "package-linux: $elf requires glibc above $max_glibc: ${bad[*]}" >&2
    grep -E 'Name: GLIBC_|File: libc\.so' <<< "$elf_info" >&2 || true
    return 1
  fi
  echo "package-linux: $elf glibc ok (max GLIBC_${max_found:-none} <= GLIBC_$max_glibc, no libstdc++.so.6)" >&2
}

if [ -n "${OPENCODE_RUNE_MAX_GLIBC:-}" ]; then
  check_elf_glibc "$root/usr/bin/$slug" "$OPENCODE_RUNE_MAX_GLIBC"
fi
office_out=$("$root/usr/bin/$slug" --office-check 2>&1) || {
  echo "package-linux: staged --office-check failed: $office_out" >&2
  exit 1
}
echo "package-linux: $office_out" >&2
p2p_rpm_files=""
p2p_src=""
shopt -s nullglob
p2p_bun_globs=("$repo_root/../../node_modules/.bun/@anomaly+p2p-linux-$arch@"*/"node_modules/@anomaly/p2p-linux-$arch/libblood_p2p.so")
shopt -u nullglob
for cand in \
  "${OPENCODE_P2P_LIB:-}" \
  "$repo_root/../../node_modules/@anomaly/p2p-linux-$arch/libblood_p2p.so" \
  "$repo_root/../../packages/core/node_modules/@anomaly/p2p-linux-$arch/libblood_p2p.so" \
  "$repo_root/../../node_modules/.bun/node_modules/@anomaly/p2p-linux-$arch/libblood_p2p.so" \
  "${p2p_bun_globs[@]}"; do
  if [[ -n $cand && -f $cand ]]; then
    p2p_src="$cand"
    break
  fi
done
if [[ -n $p2p_src ]]; then
  install -Dm755 "$p2p_src" "$root/usr/lib/$slug/libblood_p2p.so"
  p2p_rpm_files="/usr/lib/$slug/libblood_p2p.so"
elif [[ "${OPENCODE_REQUIRE_P2P_LIB:-0}" == "1" || "${CI:-}" == "true" ]]; then
  echo "package-linux: libblood_p2p.so not found for linux-$arch" >&2
  exit 1
else
  echo "package-linux: libblood_p2p.so not found for linux-$arch; skipping" >&2
fi
# Place opencode-link under /usr/lib/$slug (matching libblood_p2p.so) so stable and dev
# .deb/.rpm packages stay co-installable without colliding on /usr/bin/opencode-link.
link_rpm_files=""
if [[ -n "${OPENCODE_LINK_BIN:-}" && -f "$OPENCODE_LINK_BIN" ]]; then
  install -Dm755 "$OPENCODE_LINK_BIN" "$root/usr/lib/$slug/opencode-link"
  link_rpm_files="/usr/lib/$slug/opencode-link"
elif [[ "${OPENCODE_REQUIRE_LINK_BIN:-0}" == "1" ]]; then
  echo "package-linux: opencode-link not found for linux-$arch (OPENCODE_LINK_BIN='${OPENCODE_LINK_BIN:-}')" >&2
  exit 1
else
  echo "package-linux: opencode-link not set for linux-$arch; skipping" >&2
fi
cli_rpm_files=""
if [ "${OPENCODE_RUNE_BUNDLE_CLI:-1}" != "0" ]; then
  bash "$repo_root/scripts/guardrails/run-js.sh" "$repo_root/scripts/fetch-cli.mjs" \
    --target "linux-$arch" --dest "$root/usr/share/$slug" --channel "$OPENCODE_RUNE_BUILD_CHANNEL"
  if [ -f "$root/usr/share/$slug/opencode-cli" ]; then
    chmod 0755 "$root/usr/share/$slug/opencode-cli"
    if [ -n "${OPENCODE_RUNE_MAX_GLIBC:-}" ]; then
      check_elf_glibc "$root/usr/share/$slug/opencode-cli" "$OPENCODE_RUNE_MAX_GLIBC"
    fi
  fi
  if [ -f "$root/usr/share/$slug/opencode-cli.version" ]; then
    chmod 0644 "$root/usr/share/$slug/opencode-cli.version"
  fi
  cli_rpm_files=$'/usr/share/'$slug$'/opencode-cli\n/usr/share/'$slug$'/opencode-cli.version'
fi
i18n_src="$(dirname "$bin")/i18n"
i18n_rpm_files=""
i18n_staged=0
i18n_sample_txt=""
i18n_sample_spans=""
# Match `crates/opencode-i18n/build.rs` so externalized builds never silently ship without locales.
i18n_required=0
if [[ ${OPENCODE_RUNE_EMBED_I18N:-0} != 1 ]] && {
  [[ ${OPENCODE_RUNE_PACKAGED:-0} == 1 ]] \
    || [[ -n ${OPENCODE_RUNE_BUILD_CHANNEL:-} && ${OPENCODE_RUNE_BUILD_CHANNEL:-} != local ]] \
    || [[ ${OPENCODE_RUNE_BUNDLE_ASSETS:-0} == 1 ]] \
    || [[ ${OPENCODE_RUNE_BUNDLE_I18N:-0} == 1 ]]
}; then
  i18n_required=1
fi
if [[ ${OPENCODE_RUNE_EMBED_I18N:-0} != 1 && -d $i18n_src ]]; then
  # Externalized non-English locales written beside the binary by `crates/opencode-i18n/build.rs`.
  shopt -s nullglob
  i18n_files=("$i18n_src"/*.txt "$i18n_src"/*.spans)
  shopt -u nullglob
  i18n_txt_stems=()
  i18n_spans_stems=()
  if (( ${#i18n_files[@]} > 0 )); then
    for f in "${i18n_files[@]}"; do
      [[ -f $f ]] || continue
      base=$(basename "$f")
      install -Dm644 "$f" "$root/usr/share/$slug/i18n/$base"
      if [[ $base == *.txt ]]; then
        i18n_sample_txt=${i18n_sample_txt:-$base}
        i18n_txt_stems+=("${base%.txt}")
      else
        i18n_sample_spans=${i18n_sample_spans:-$base}
        i18n_spans_stems+=("${base%.spans}")
      fi
    done
  fi
  if (( ${#i18n_txt_stems[@]} > 0 || ${#i18n_spans_stems[@]} > 0 )); then
    i18n_txt_sorted=""
    if (( ${#i18n_txt_stems[@]} > 0 )); then
      i18n_txt_sorted=$(printf '%s\n' "${i18n_txt_stems[@]}" | LC_ALL=C sort)
    fi
    i18n_spans_sorted=""
    if (( ${#i18n_spans_stems[@]} > 0 )); then
      i18n_spans_sorted=$(printf '%s\n' "${i18n_spans_stems[@]}" | LC_ALL=C sort)
    fi
    if [[ $i18n_txt_sorted != "$i18n_spans_sorted" ]]; then
      echo "package-linux: mismatched i18n locale pairs in $i18n_src (${#i18n_txt_stems[@]} .txt, ${#i18n_spans_stems[@]} .spans)" >&2
      exit 1
    fi
    i18n_rpm_files="/usr/share/$slug/i18n"
    i18n_staged=1
  fi
fi
if (( i18n_required && !i18n_staged )); then
  echo "package-linux: missing or empty required i18n directory $i18n_src (set OPENCODE_RUNE_EMBED_I18N=1 if the binary embeds all locales)" >&2
  exit 1
fi
# Optional offline package: the browser and Office engines, which the app installs from without
# internet (`crates/net-trust/src/sidecar/offline.rs`).
offline_rpm_files=""
if [[ -n ${OPENCODE_OFFLINE_ENGINES_DIR:-} ]]; then
  offline_dir="usr/share/$slug/offline-engines"
  bash "$repo_root/scripts/guardrails/run-js.sh" "$repo_root/scripts/offline-engines.mjs" stage \
    --target "linux-$arch" --from "$OPENCODE_OFFLINE_ENGINES_DIR" --dest "$root/$offline_dir" --binary "$root/usr/bin/$slug"
  find "$root/$offline_dir" -type d -exec chmod 0755 {} +
  find "$root/$offline_dir" -type f -exec chmod 0644 {} +
  offline_rpm_files="/$offline_dir"
fi
icon_rpm_files=""
for size in 16 22 24 32 48 64 128 256; do
  rel="$icon_dir/${size}x${size}/apps/$slug.png"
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
# Each package ships its own copy under /usr/share/$slug (no file shared between the two), and both
# install the same profile to the same /etc/apparmor.d file: the last package removed takes it away.
apparmor_src=share/$slug/apparmor-profile
mkdir -p "$root/usr/share/$slug"
cat > "$root/usr/$apparmor_src" <<EOF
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
# Use the absolute /usr/bin/$slug path so a standalone CLI earlier on PATH cannot shadow GUI
# launches or URL-scheme dispatches from .deb/.rpm desktop entries.
cat > "$root/usr/$desktop" <<EOF
[Desktop Entry]
Type=Application
Name=$app_name
Exec=/usr/bin/$slug %u
Icon=$slug
StartupWMClass=$wm_class
Categories=Development;
Terminal=false
MimeType=x-scheme-handler/$scheme;
EOF
chmod 0644 "$root/usr/$desktop"
# Electron's stable launcher was `opencode-desktop.desktop`: pins that name it keep working. Hidden,
# without the scheme, and without StartupWMClass so the menu shows one OpenCode, only the visible
# file claims links, and desktops (notably GNOME <= 42) bind windows to `$desktop`.
compat_desktop=share/applications/opencode-desktop.desktop
compat_rpm_install=""
compat_rpm_files=""
if [[ $OPENCODE_RUNE_BUILD_CHANNEL == stable ]]; then
  cat > "$root/usr/$compat_desktop" <<EOF
[Desktop Entry]
Type=Application
Name=$app_name
Exec=/usr/bin/$slug %u
Icon=$slug
Categories=Development;
Terminal=false
NoDisplay=true
EOF
  chmod 0644 "$root/usr/$compat_desktop"
  compat_rpm_files="/usr/$compat_desktop"
fi
if [[ -n $compat_relaunch_link ]]; then
  # Electron's DebUpdater/RpmUpdater calls electron.app.relaunch() after dpkg/rpm upgrades package
  # `opencode` (`/opt/OpenCode/ai.opencode`) or `opencode-dev`
  # (`/opt/OpenCode Dev/ai.opencode.desktop.dev`). Ship a relative compat symlink to
  # `/usr/bin/$slug` so relaunch succeeds instead of ENOENT; `/proc/self/exe` canonicalizes
  # through the symlink to `/usr/bin/$slug`, preserving Deb/Rpm install detection.
  install -d -m 0755 "$root/opt" "$root/$compat_relaunch_dir"
  ln -s "../../usr/bin/$slug" "$root/$compat_relaunch_link"
  compat_rpm_install="cp -a \"$root/opt\" \"%{buildroot}/\""
  relaunch_rpm_files=$(printf '%%dir "/%s"\n"/%s"' "$compat_relaunch_dir" "$compat_relaunch_link")
  if [[ -n $compat_rpm_files ]]; then
    compat_rpm_files="$compat_rpm_files"$'\n'"$relaunch_rpm_files"
  else
    compat_rpm_files="$relaunch_rpm_files"
  fi
fi
# Normalize directory modes under $root/usr so a restrictive umask (e.g. 0077) cannot leak 0700 dirs.
find "$root/usr" -type d -exec chmod 0755 {} +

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
# Legacy opencode-rune AppImage zsync embed, opt-in via OPENCODE_RUNE_APPIMAGE_ZSYNC=1 so
# unified opencode.ai/update builds do not embed anomalyco/opencode-rune GitHub Release zsync URLs.
appimage_update_info=""
if [[ $OPENCODE_RUNE_BUILD_CHANNEL == dev && ${OPENCODE_RUNE_APPIMAGE_ZSYNC:-0} == 1 ]]; then
  command -v python3 >/dev/null 2>&1 || { echo "package-linux: python3 not found" >&2; exit 1; }
  appimage_update_info="gh-releases-zsync|anomalyco|opencode-rune|latest|OpenCode-Rune-*-linux-$arch.AppImage.zsync"
  python3 "$script_dir/make-zsync.py" embed-update-info "$work/runtime" "$appimage_update_info"
fi
mkdir "$work/AppDir"
cp -al "$root/usr" "$work/AppDir/"
# Break the hardlink from $root/usr/$desktop so AppImage keeps a relative Exec while .deb/.rpm keep /usr/bin/$slug.
rm -f "$work/AppDir/usr/$desktop"
sed "s|^Exec=/usr/bin/$slug |Exec=$slug |" "$root/usr/$desktop" > "$work/AppDir/usr/$desktop"
chmod 0644 "$work/AppDir/usr/$desktop"
ln -s "usr/bin/$slug" "$work/AppDir/AppRun"
ln -s "usr/$icon" "$work/AppDir/$slug.png"
ln -s "usr/$icon" "$work/AppDir/.DirIcon"
ln -s "usr/$desktop" "$work/AppDir/$wm_class.desktop"
# Pack startup files at the front of the SquashFS image (higher priority comes first in mksquashfs,
# range -32768..32767, default 0) so the desktop ELF sits contiguously at the head of the image
# ahead of the optional non-English locales and bundled opencode-cli at the tail.
{
  printf 'AppRun 32000\n'
  printf 'usr/bin/%s 31000\n' "$slug"
  printf '%s.desktop 20000\n' "$wm_class"
  printf 'usr/%s 20000\n' "$desktop"
  printf '.DirIcon 15000\n'
  printf '%s.png 15000\n' "$slug"
  printf 'usr/%s 10000\n' "$icon_dir"
  if (( i18n_staged )); then
    printf 'usr/share/%s/i18n -20000\n' "$slug"
  fi
  if [[ -e "$work/AppDir/usr/share/$slug/opencode-cli.version" ]]; then
    printf 'usr/share/%s/opencode-cli.version -31000\n' "$slug"
  fi
  if [[ -e "$work/AppDir/usr/lib/$slug/libblood_p2p.so" ]]; then
    printf 'usr/lib/%s/libblood_p2p.so -10000\n' "$slug"
  fi
  if [[ -e "$work/AppDir/usr/lib/$slug/opencode-link" ]]; then
    printf 'usr/lib/%s/opencode-link -15000\n' "$slug"
  fi
  if [[ -e "$work/AppDir/usr/share/$slug/opencode-cli" ]]; then
    printf 'usr/share/%s/opencode-cli -32000\n' "$slug"
  fi
} > "$work/squashfs.sort"
if [[ $OPENCODE_RUNE_BUILD_CHANNEL == stable ]]; then
  zstd_level=19
  deb_xz_flags=(-Zxz)
else
  zstd_level=3
  deb_xz_flags=(-Zxz -z1)
fi
# Pinned type2-runtime 20251108 links libzstd statically into squashfuse 0.5.2.
mksquashfs "$work/AppDir" "$work/app.squashfs" -root-owned -noappend -sort "$work/squashfs.sort" -comp zstd -Xcompression-level "$zstd_level" -no-progress
cat "$work/runtime" "$work/app.squashfs" > "$stem.AppImage"
chmod +x "$stem.AppImage"
[[ $(cd "$work" && "$stem.AppImage" --appimage-extract-and-run --version) == "$expected" ]]
if [[ -n $appimage_update_info ]]; then
  [[ $("$stem.AppImage" --appimage-updateinformation) == "$appimage_update_info" ]]
  if command -v zsyncmake >/dev/null 2>&1; then
    zsyncmake -u "$(basename "$stem").AppImage" -o "$stem.AppImage.zsync" "$stem.AppImage"
  else
    python3 "$script_dir/make-zsync.py" generate \
      --url "$(basename "$stem").AppImage" \
      --output "$stem.AppImage.zsync" \
      "$stem.AppImage"
  fi
  python3 "$script_dir/make-zsync.py" verify "$stem.AppImage" "$stem.AppImage.zsync"
fi

# Deterministic .tar.zst preserving the $root/usr tree (bin/$slug, share/$slug/opencode-cli,
# share/$slug/i18n, share/applications/..., share/icons/hicolor/...) for unpacked installs and ocpatch-v1 binary
# deltas. Uses strict POSIX ustar + zstd -19 (8 MiB window) matching crates/tar-zst.
if command -v zstd >/dev/null 2>&1; then
  tar_dirs=(bin share)
  if [[ -d "$root/usr/lib" ]]; then
    tar_dirs=(bin lib share)
  fi
  LC_ALL=C tar --format=ustar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@${SOURCE_DATE_EPOCH:-0}" \
    -C "$root/usr" -cf - "${tar_dirs[@]}" | zstd -f -T0 -"$zstd_level" -q -o "$stem.tar.zst"
  tar_listing=$(zstd -dc "$stem.tar.zst" | tar --numeric-owner -tvf -)
  grep -Eq "^-rwxr-xr-x 0/0 .* bin/$slug\$" <<< "$tar_listing"
  grep -Eq "^-rw-r--r-- 0/0 .* $desktop\$" <<< "$tar_listing"
  for size in 16 22 24 32 48 64 128 256 512; do
    grep -Eq "^-rw-r--r-- 0/0 .* $icon_dir/${size}x${size}/apps/$slug\.png\$" <<< "$tar_listing"
  done
  if [[ -n $link_rpm_files ]]; then
    grep -Eq "^-rwxr-xr-x 0/0 .* lib/$slug/opencode-link\$" <<< "$tar_listing"
  fi
  if [ "${OPENCODE_RUNE_BUNDLE_CLI:-1}" != "0" ] && [ -f "$root/usr/share/$slug/opencode-cli" ]; then
    grep -Eq "^-rwxr-xr-x 0/0 .* share/$slug/opencode-cli\$" <<< "$tar_listing"
  fi
  if (( i18n_staged )); then
    grep -Eq "^-rw-r--r-- 0/0 .* share/$slug/i18n/[^/]+\.txt\$" <<< "$tar_listing"
    grep -Eq "^-rw-r--r-- 0/0 .* share/$slug/i18n/[^/]+\.spans\$" <<< "$tar_listing"
  fi
elif [ "${OPENCODE_LINUX_REQUIRE_ZST:-0}" = "1" ]; then
  echo "package-linux: zstd not found; required because OPENCODE_LINUX_REQUIRE_ZST=1" >&2
  exit 1
else
  echo "warning: zstd CLI not found; skipping $stem.tar.zst" >&2
fi
# Tilde sorts prereleases before stable; the run number stays numeric for upgrades.
# deb and rpm versions can't carry '-': 0.0.0-dev-484 is 0.0.0~dev.484, 0.0.0-pr-12-3 is 0.0.0~pr.12.3.
pkg_version=${version/-/\~}
pkg_version=${pkg_version//-/.}
rpm_obsoletes=
case $OPENCODE_RUNE_BUILD_CHANNEL in
  stable) rpm_obsoletes=$'Obsoletes: opencode < '$pkg_version$'\n' ;;
  dev) rpm_obsoletes=$'Obsoletes: opencode-dev < '$pkg_version$'\n' ;;
esac
mkdir -p "$work/rpm"
cat > "$work/app.spec" <<EOF
%global __provides_exclude_from ^/usr/lib/$slug/.*$
Name: $slug
Version: $pkg_version
Release: 1
Summary: $app_name desktop client
License: MIT
${rpm_obsoletes}Requires: libxkbcommon.so.0()(64bit), libfontconfig.so.1()(64bit), libasound.so.2()(64bit), libnss3.so()(64bit), libnspr4.so()(64bit), libatk-1.0.so.0()(64bit), libatk-bridge-2.0.so.0()(64bit), libcups.so.2()(64bit), libdrm.so.2()(64bit), libdbus-1.so.3()(64bit), libXcomposite.so.1()(64bit), libXdamage.so.1()(64bit), libXfixes.so.3()(64bit), libXrandr.so.2()(64bit), libgbm.so.1()(64bit), libpango-1.0.so.0()(64bit), libcairo.so.2()(64bit)

%description
$app_name native desktop client.

%install
mkdir -p "%{buildroot}"
cp -a "$root/usr" "%{buildroot}/"
$compat_rpm_install

%files
/usr/bin/$slug
$icon_rpm_files
/usr/$desktop
$compat_rpm_files
/usr/$doc/LICENSE
/usr/$doc/THIRD_PARTY_NOTICES.md
/usr/$apparmor_src
$p2p_rpm_files
$link_rpm_files
$cli_rpm_files
$i18n_rpm_files
$offline_rpm_files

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
if [ "\$1" = "0" ] && [ -f /etc/apparmor.d/opencode-rune-browser-engine ] && [ ! -f /usr/share/opencode/apparmor-profile ] && [ ! -f /usr/share/opencode-dev/apparmor-profile ] && [ ! -f /usr/share/opencode-rune/apparmor-profile ]; then
  if command -v apparmor_parser >/dev/null 2>&1 && ! { [ -x /usr/bin/ischroot ] && /usr/bin/ischroot; }; then
    apparmor_parser --remove /etc/apparmor.d/opencode-rune-browser-engine >/dev/null 2>&1 || true
  fi
  rm -f /etc/apparmor.d/opencode-rune-browser-engine
fi
EOF
# The same for an opencode-rune package from before the shared profile: its %postun removes the file.
if [[ $OPENCODE_RUNE_BUILD_CHANNEL == stable || $OPENCODE_RUNE_BUILD_CHANNEL == dev ]]; then
  cat >> "$work/app.spec" <<EOF

%triggerpostun -- opencode-rune
if [ -f /usr/share/$slug/apparmor-profile ] && command -v apparmor_status >/dev/null 2>&1 && apparmor_status --enabled >/dev/null 2>&1; then
  if command -v apparmor_parser >/dev/null 2>&1 && apparmor_parser --skip-kernel-load --debug /usr/share/$slug/apparmor-profile >/dev/null 2>&1; then
    install -Dm644 /usr/share/$slug/apparmor-profile /etc/apparmor.d/opencode-rune-browser-engine || true
    if ! { [ -x /usr/bin/ischroot ] && /usr/bin/ischroot; }; then
      apparmor_parser --replace --write-cache --skip-read-cache /etc/apparmor.d/opencode-rune-browser-engine || true
    fi
  fi
fi
exit 0
EOF
fi
# Keep __strip a no-op: opencode-cli is a Bun single-file executable whose payload sits at EOF.
# Use multi-threaded zstd level 19 payload (RPM 4.14+: Fedora 31+, RHEL 8+, openSUSE, Ubuntu 20.04+).
rpmbuild -bb --define "_topdir $work/rpm" --define 'debug_package %{nil}' --define '__strip /bin/true' --define "_binary_payload w${zstd_level}T0.zstdio" "$work/app.spec"
cp "$work/rpm/RPMS/$machine/"*.rpm "$stem.rpm"
[[ $(rpm -qp --qf '%{PAYLOADCOMPRESSOR}' "$stem.rpm") == zstd ]]
rpm -qp --list "$stem.rpm" | grep -Fx "/usr/bin/$slug"
for size in 16 22 24 32 48 64 128 256 512; do
  rpm -qp --list "$stem.rpm" | grep -Fx "/usr/$icon_dir/${size}x${size}/apps/$slug.png"
done
if [[ $OPENCODE_RUNE_BUILD_CHANNEL == stable ]]; then
  rpm -qp --list "$stem.rpm" | grep -Fx "/usr/$compat_desktop"
fi
if [[ -n $compat_relaunch_link ]]; then
  rpm -qp --list "$stem.rpm" | grep -Fx "/$compat_relaunch_link"
  rpm_verbose=$(rpm -qplv "$stem.rpm")
  grep -Fq "/$compat_relaunch_link -> ../../usr/bin/$slug" <<< "$rpm_verbose"
fi
if [[ -n $link_rpm_files ]]; then
  rpm -qp --list "$stem.rpm" | grep -Fx "$link_rpm_files"
fi
if (( i18n_staged )); then
  rpm_listing=$(rpm -qp --list "$stem.rpm")
  grep -Fxq "/usr/share/$slug/i18n/$i18n_sample_txt" <<< "$rpm_listing"
  grep -Fxq "/usr/share/$slug/i18n/$i18n_sample_spans" <<< "$rpm_listing"
fi
mkdir "$root/DEBIAN"
cat > "$root/DEBIAN/control" <<EOF
Package: $slug
Version: $pkg_version
Architecture: $deb_arch
Maintainer: Anomaly <support@opencode.ai>
${deb_replaces}Depends: libc6, libgcc-s1, libstdc++6, libasound2t64 | libasound2, libfontconfig1, libxkbcommon0, libwayland-client0, libx11-6, libnss3, libnspr4, libatk1.0-0t64 | libatk1.0-0, libatk-bridge2.0-0t64 | libatk-bridge2.0-0, libcups2t64 | libcups2, libdrm2, libdbus-1-3, libxcomposite1, libxdamage1, libxfixes3, libxrandr2, libgbm1, libpango-1.0-0, libcairo2
Description: $app_name native desktop client
EOF
cat > "$root/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
# `triggered` (stable/dev, see DEBIAN/triggers) puts the profile back after an older opencode-rune's
# postrm removed the shared /etc file.
if [ "${1:-}" = "configure" ] || [ "${1:-}" = "triggered" ]; then
  SRC=/usr/share/@SLUG@/apparmor-profile
  DST=/etc/apparmor.d/opencode-rune-browser-engine
  if [ -f "$SRC" ] && command -v apparmor_status >/dev/null 2>&1 && apparmor_status --enabled >/dev/null 2>&1; then
    if command -v apparmor_parser >/dev/null 2>&1 && apparmor_parser --skip-kernel-load --debug "$SRC" >/dev/null 2>&1; then
      install -Dm644 "$SRC" "$DST"
      if ! { [ -x /usr/bin/ischroot ] && /usr/bin/ischroot; }; then
        apparmor_parser --replace --write-cache --skip-read-cache "$DST" || true
      fi
    fi
  fi
fi
if [ "${1:-}" = "configure" ]; then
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
# An opencode-rune from before the two shared the profile removes it in its postrm; this package is
# told of that change in its folder and restores the file.
if [[ $OPENCODE_RUNE_BUILD_CHANNEL == stable || $OPENCODE_RUNE_BUILD_CHANNEL == dev ]]; then
  echo "interest-noawait /usr/share/opencode-rune" > "$root/DEBIAN/triggers"
  chmod 0644 "$root/DEBIAN/triggers"
fi
cat > "$root/DEBIAN/postrm" <<'EOF'
#!/bin/sh
set -e
if [ "${1:-}" = "remove" ] || [ "${1:-}" = "purge" ]; then
  DST=/etc/apparmor.d/opencode-rune-browser-engine
  if [ -f "$DST" ] && [ ! -f /usr/share/opencode/apparmor-profile ] && [ ! -f /usr/share/opencode-dev/apparmor-profile ] && [ ! -f /usr/share/opencode-rune/apparmor-profile ]; then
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
sed -i "s|@SLUG@|$slug|g" "$root/DEBIAN/postinst"
chmod 0755 "$root/DEBIAN/postinst" "$root/DEBIAN/postrm"
# Use xz (not zstd): Debian 12 ships dpkg 1.21.22 which rejects zstd-compressed .deb archives.
dpkg-deb "${deb_xz_flags[@]}" --root-owner-group --build "$root" "$stem.deb"
deb_members=$(ar t "$stem.deb")
[ -n "$deb_members" ] || {
  echo "package-linux: ar t $stem.deb returned no archive members" >&2
  exit 1
}
if printf '%s\n' "$deb_members" | grep -Eq '\.zst$'; then
  echo "package-linux: $stem.deb unexpectedly contains a .zst member (breaks Debian 12 dpkg):" >&2
  printf '%s\n' "$deb_members" >&2
  exit 1
fi
dpkg-deb --extract "$stem.deb" "$work/installed"
[[ $("$work/installed/usr/bin/$slug" --version) == "$expected" ]]
[[ $(dpkg-deb --field "$stem.deb" Package) == "$slug" ]]
# The installed desktop file takes a link, matches the window's app_id/WM_CLASS, and ships hicolor icons.
grep -Fxq "Exec=/usr/bin/$slug %u" "$work/installed/usr/$desktop"
grep -Fxq "Icon=$slug" "$work/installed/usr/$desktop"
grep -Fxq "StartupWMClass=$wm_class" "$work/installed/usr/$desktop"
grep -Fxq "Name=$app_name" "$work/installed/usr/$desktop"
grep -Fxq "MimeType=x-scheme-handler/$scheme;" "$work/installed/usr/$desktop"
for size in 16 22 24 32 48 64 128 256 512; do
  [[ -f "$work/installed/usr/$icon_dir/${size}x${size}/apps/$slug.png" ]]
done
if [[ $OPENCODE_RUNE_BUILD_CHANNEL == stable ]]; then
  grep -Fxq "NoDisplay=true" "$work/installed/usr/$compat_desktop"
  if grep -q "^MimeType=" "$work/installed/usr/$compat_desktop"; then echo "The hidden desktop file must not claim the scheme" >&2; exit 1; fi
  if grep -q "^StartupWMClass=" "$work/installed/usr/$compat_desktop"; then echo "The hidden desktop file must not claim StartupWMClass" >&2; exit 1; fi
  grep -Fxq "Exec=/usr/bin/$slug %u" "$work/installed/usr/$compat_desktop"
fi
if [[ -n $compat_relaunch_link ]]; then
  [[ -L "$work/installed/$compat_relaunch_link" ]]
  [[ $(readlink "$work/installed/$compat_relaunch_link") == "../../usr/bin/$slug" ]]
  [[ $("$work/installed/$compat_relaunch_link" --version) == "$expected" ]]
fi
if [[ -n $link_rpm_files ]]; then
  [[ -x "$work/installed/usr/lib/$slug/opencode-link" ]]
fi
if (( i18n_staged )); then
  [[ -f "$work/installed/usr/share/$slug/i18n/$i18n_sample_txt" ]]
  [[ -f "$work/installed/usr/share/$slug/i18n/$i18n_sample_spans" ]]
fi
