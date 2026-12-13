//! XDG desktop entry, hicolor icon registration, and atomic `~/.local/bin/<slug>` symlink
//! management for unpacked Linux user installs.

use std::ffi::OsStr;
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::super::clone::LinuxCloner;
use super::super::detect::{PACKAGE, resolve_trusted_binary};
use super::super::dirfd::{self, VerifiedDir};
use super::{APP_NAME, ICON_SIZES, INSTALL_SEQ, InstallReceipt, WM_CLASS, read_install_receipt, write_install_receipt};

const MANAGED_MARKER: &str = "X-OpenCode-Managed=true";
const XDG_CACHE_TIMEOUT: Duration = Duration::from_secs(3);

/// Outcome of refreshing XDG `.desktop` and hicolor icons for an unpacked install.
#[derive(Clone, Debug, Default)]
pub struct XdgRefreshOutcome {
    pub xdg_registered: bool,
    pub installed_icons: Vec<String>,
}

/// Custom URL scheme for this build's `.desktop` `MimeType=x-scheme-handler/<scheme>;` entry
/// (matches `apps/desktop/scripts/package-linux.sh`).
pub fn url_scheme() -> String {
    if let Some(raw) = option_env!("OPENCODE_RUNE_URL_SCHEME")
        && !raw.is_empty()
    {
        return raw.to_ascii_lowercase();
    }
    match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
        Some("stable" | "dev") => "opencode".to_owned(),
        Some("beta") => "opencode-rune-beta".to_owned(),
        _ => "opencode-local".to_owned(),
    }
}

/// Resolves `<XDG_DATA_HOME>` (absolute env override, else `$HOME/.local/share`).
pub fn xdg_data_home() -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os("XDG_DATA_HOME") {
        let p = PathBuf::from(raw);
        if p.is_absolute() {
            return Some(p);
        }
    }
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    home.is_absolute().then(|| home.join(".local/share"))
}

/// Default unpacked install prefix isolated from user/server data (`$XDG_DATA_HOME/opencode`):
/// - When `XDG_DATA_HOME` is unset: `$HOME/.local/lib/<slug>`.
/// - When `XDG_DATA_HOME` is explicitly set (e.g. custom XDG test root): `<XDG_DATA_HOME>/<slug>-app`.
pub fn default_prefix() -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os("XDG_DATA_HOME") {
        let p = PathBuf::from(raw);
        if p.is_absolute() {
            return Some(p.join(format!("{PACKAGE}-app")));
        }
    }
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    home.is_absolute().then(|| home.join(".local/lib").join(PACKAGE))
}

/// Narrowly recognizes a pre-channel-split unpacked beta install (whose receipt was tagged
/// `"dev"` when `feed::CHANNEL` collapsed non-stable builds) using independent beta layout
/// evidence, without accepting arbitrary Dev installs.
pub(super) fn has_legacy_beta_evidence(root: &Path, receipt: &InstallReceipt) -> bool {
    if !root.join("bin/opencode-rune").is_file() || root.join("bin/opencode-dev").exists() {
        return false;
    }
    let has_beta_scheme = |path: &Path, require_managed: bool| {
        fs::read_to_string(path).is_ok_and(|text| {
            text.lines().any(|l| l.trim() == "MimeType=x-scheme-handler/opencode-rune-beta;")
                && (!require_managed || text.lines().any(|l| l.trim() == MANAGED_MARKER))
        })
    };
    let packaged = root.join("share/applications/opencode-rune.desktop");
    if packaged.is_file() {
        return has_beta_scheme(&packaged, false);
    }
    receipt.xdg_registered
        && xdg_data_home()
            .map(|dir| dir.join("applications/opencode-rune.desktop"))
            .is_some_and(|path| has_beta_scheme(&path, true))
}

/// Default user CLI symlink directory: `$HOME/.local/bin`.
pub fn local_bin_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    home.is_absolute().then(|| home.join(".local/bin"))
}

pub(super) fn write_file_atomic(dir: &Path, name: &str, bytes: &[u8], mode: u32) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let seq = INSTALL_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.tmp-{}-{seq}", std::process::id()));
    if let Err(e) = fs::write(&tmp, bytes) {
        fs::remove_file(&tmp).ok();
        return Err(format!("could not write {}: {e}", tmp.display()));
    }
    if let Err(e) = fs::set_permissions(&tmp, Permissions::from_mode(mode)) {
        fs::remove_file(&tmp).ok();
        return Err(format!("could not chmod {}: {e}", tmp.display()));
    }
    if let Err(e) = fs::rename(&tmp, dir.join(name)) {
        fs::remove_file(&tmp).ok();
        return Err(format!("could not persist {name}: {e}"));
    }
    Ok(())
}

/// Escapes a Desktop Entry string value (`\` -> `\\`, control chars stripped/escaped).
fn escape_desktop_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 4);
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out
}

/// Two-pass FreeDesktop Desktop Entry Specification `Exec=` argument escaping:
/// 1. Escapes `%` -> `%%` (field-code protection), and when any reserved Exec character is present,
///    wraps in `"..."` escaping `"`, `` ` ``, `$`, and `\` with `\`.
/// 2. Applies Desktop Entry `string`-value escaping (`\` -> `\\`) so the `.desktop` parser's
///    first pass yields the exact quoted `Exec=` token.
pub fn quote_desktop_exec(path: &Path) -> String {
    let s = path.to_string_lossy();
    let needs_quote = s.bytes().any(|b| {
        matches!(
            b,
            b' ' | b'\t' | b'\n' | b'"' | b'\'' | b'\\' | b'>' | b'<' | b'~' | b'|' | b'&'
                | b';' | b'$' | b'*' | b'?' | b'#' | b'(' | b')' | b'`'
        )
    });
    let mut pass1 = String::with_capacity(s.len() + 8);
    if needs_quote {
        pass1.push('"');
    }
    for ch in s.chars() {
        if ch == '%' {
            pass1.push_str("%%");
        } else if needs_quote && matches!(ch, '"' | '`' | '$' | '\\') {
            pass1.push('\\');
            pass1.push(ch);
        } else {
            pass1.push(ch);
        }
    }
    if needs_quote {
        pass1.push('"');
    }
    escape_desktop_string(&pass1)
}

pub(super) fn desktop_entry_content(prefix: &Path) -> String {
    let exe = prefix.join("bin").join(PACKAGE);
    let exec_escaped = quote_desktop_exec(&exe);
    let scheme = url_scheme();
    let prefix_escaped = escape_desktop_string(&prefix.to_string_lossy());
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={APP_NAME}\n\
         Exec={exec_escaped} %U\n\
         Icon={PACKAGE}\n\
         StartupWMClass={WM_CLASS}\n\
         Categories=Development;\n\
         Terminal=false\n\
         MimeType=x-scheme-handler/{scheme};\n\
         {MANAGED_MARKER}\n\
         X-OpenCode-Prefix={prefix_escaped}\n"
    )
}

fn desktop_owned_by_prefix(desktop_path: &Path, prefix: &Path, uid: u32) -> bool {
    let Ok(meta) = fs::symlink_metadata(desktop_path) else { return false };
    if meta.file_type().is_symlink() || !meta.is_file() || (uid != 0 && meta.uid() != uid) {
        return false;
    }
    let Ok(text) = fs::read_to_string(desktop_path) else { return false };
    if !text.lines().any(|l| l.trim() == MANAGED_MARKER) {
        return false;
    }
    let expected_prefix = format!(
        "X-OpenCode-Prefix={}",
        escape_desktop_string(&prefix.to_string_lossy())
    );
    let has_prefix_key = text.lines().any(|l| l.trim().starts_with("X-OpenCode-Prefix="));
    !has_prefix_key || text.lines().any(|l| l.trim() == expected_prefix)
}

/// Installs/updates the user XDG `<wm_class>.desktop` entry and hicolor icons from `<prefix>`
/// into `<XDG_DATA_HOME>/applications/` and `<XDG_DATA_HOME>/icons/hicolor/` without overwriting
/// any pre-existing unmanaged `.desktop` file or unmanaged icon, then refreshes desktop caches
/// with a strict 3-second deadline.
pub fn refresh_xdg_registration(
    prefix: &Path,
    prev_installed_icons: &[String],
) -> Result<XdgRefreshOutcome, String> {
    let Some(data_home) = xdg_data_home() else {
        return Err("could not resolve XDG_DATA_HOME or HOME".into());
    };
    let uid = dirfd::effective_uid();
    let apps_dir = data_home.join("applications");
    let desktop_name = format!("{WM_CLASS}.desktop");
    let desktop_path = apps_dir.join(&desktop_name);

    let xdg_registered = if fs::symlink_metadata(&desktop_path).is_ok()
        && !desktop_owned_by_prefix(&desktop_path, prefix, uid)
    {
        eprintln!(
            "updater: refusing to overwrite unmanaged desktop entry at {}",
            desktop_path.display()
        );
        false
    } else {
        let content = desktop_entry_content(prefix);
        write_file_atomic(&apps_dir, &desktop_name, content.as_bytes(), 0o644)?;
        true
    };

    let cloner = LinuxCloner::new();
    let src_icons = prefix.join("share/icons/hicolor");
    let dst_icons = data_home.join("icons/hicolor");
    let mut installed_icons: Vec<String> = Vec::new();
    for &size in ICON_SIZES {
        let rel = format!("{size}x{size}/apps/{PACKAGE}.png");
        let src = src_icons.join(&rel);
        if !fs::symlink_metadata(&src).is_ok_and(|m| !m.file_type().is_symlink() && m.is_file()) {
            continue;
        }
        let dst = dst_icons.join(&rel);
        let dst_str = dst.to_string_lossy().into_owned();
        let was_ours = prev_installed_icons.iter().any(|p| p == &dst_str);
        if fs::symlink_metadata(&dst).is_ok() && !was_ours {
            eprintln!("updater: refusing to overwrite unmanaged icon at {}", dst.display());
            continue;
        }
        let Some(dst_parent) = dst.parent() else { continue };
        fs::create_dir_all(dst_parent).ok();
        let seq = INSTALL_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = dst_parent.join(format!(".{PACKAGE}.png.tmp-{}-{seq}", std::process::id()));
        if cloner.copy_path_or_reflink(&src, &tmp, Some(0o644)).is_ok() {
            if fs::rename(&tmp, &dst).is_ok() {
                installed_icons.push(dst_str);
            } else {
                fs::remove_file(&tmp).ok();
            }
        }
    }

    if xdg_registered || !installed_icons.is_empty() {
        update_desktop_caches(&data_home);
    }
    Ok(XdgRefreshOutcome { xdg_registered, installed_icons })
}

/// Best-effort off-critical-path XDG refresh run by `--apply-update` strictly after `'R'` arrives
/// (or after install-on-quit swap) when `<prefix>/install.json` has `xdg_registered: true`.
pub fn refresh_xdg_if_registered(prefix: &Path) {
    let Some(mut receipt) = read_install_receipt(prefix) else { return };
    if !receipt.xdg_registered {
        return;
    }
    match refresh_xdg_registration(prefix, &receipt.installed_icons) {
        Ok(outcome) => {
            if outcome.installed_icons != receipt.installed_icons
                || outcome.xdg_registered != receipt.xdg_registered
            {
                receipt.xdg_registered = outcome.xdg_registered;
                receipt.installed_icons = outcome.installed_icons;
                write_install_receipt(prefix, &receipt).ok();
            }
        }
        Err(e) => eprintln!("updater: best-effort XDG refresh failed: {e}"),
    }
}

pub(super) fn remove_xdg_registration(prefix: &Path, receipt: &InstallReceipt) {
    let Some(data_home) = xdg_data_home() else { return };
    let uid = dirfd::effective_uid();
    let desktop_path = data_home.join("applications").join(format!("{WM_CLASS}.desktop"));
    let mut removed_any = false;
    if desktop_owned_by_prefix(&desktop_path, prefix, uid) {
        fs::remove_file(&desktop_path).ok();
        removed_any = true;
    }

    let icons_root = data_home.join("icons/hicolor");
    let expected_icons: Vec<PathBuf> = ICON_SIZES
        .iter()
        .map(|size| icons_root.join(format!("{size}x{size}/apps/{PACKAGE}.png")))
        .collect();
    for icon_str in &receipt.installed_icons {
        let icon = Path::new(icon_str);
        if !expected_icons.iter().any(|allowed| allowed == icon) {
            continue;
        }
        if fs::symlink_metadata(icon)
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file() && (uid == 0 || m.uid() == uid))
        {
            fs::remove_file(icon).ok();
            removed_any = true;
        }
    }
    if removed_any {
        update_desktop_caches(&data_home);
    }
}

fn run_bounded(bin: &Path, args: &[&OsStr], timeout: Duration) {
    let Ok(mut child) = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let deadline = rune::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => {
                if rune::time::Instant::now() >= deadline {
                    child.kill().ok();
                    child.wait().ok();
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

fn update_desktop_caches(data_home: &Path) {
    let apps = data_home.join("applications");
    if apps.is_dir()
        && let Some(bin) = resolve_trusted_binary("update-desktop-database")
    {
        run_bounded(&bin, &[OsStr::new("-q"), apps.as_os_str()], XDG_CACHE_TIMEOUT);
    }
    let icons = data_home.join("icons/hicolor");
    if icons.is_dir()
        && let Some(bin) = resolve_trusted_binary("gtk-update-icon-cache")
            .or_else(|| resolve_trusted_binary("gtk4-update-icon-cache"))
    {
        run_bounded(
            &bin,
            &[OsStr::new("-q"), OsStr::new("-t"), OsStr::new("-f"), icons.as_os_str()],
            XDG_CACHE_TIMEOUT,
        );
    }
}

pub(super) fn install_local_bin_symlink(prefix: &Path) -> Result<(), String> {
    let Some(bin_dir) = local_bin_dir() else {
        return Ok(());
    };
    let uid = dirfd::effective_uid();
    fs::create_dir_all(&bin_dir)
        .map_err(|e| format!("could not create {}: {e}", bin_dir.display()))?;
    let bin_parent_id = dirfd::check_parent_dir(&bin_dir, uid)?;
    let _bin_vdir = VerifiedDir::open_pinned(&bin_dir, bin_parent_id, uid)?;

    let link_path = bin_dir.join(PACKAGE);
    let target = prefix.join("bin").join(PACKAGE);
    if let Ok(meta) = fs::symlink_metadata(&link_path) {
        let ours = meta.file_type().is_symlink()
            && fs::read_link(&link_path).ok().as_deref() == Some(target.as_path());
        if !ours {
            eprintln!(
                "updater: refusing to overwrite unrelated file or symlink at {}; leaving it untouched",
                link_path.display()
            );
            return Ok(());
        }
    }
    let seq = INSTALL_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_link = bin_dir.join(format!(".{PACKAGE}.link-{}-{seq}", std::process::id()));
    fs::remove_file(&tmp_link).ok();
    symlink(&target, &tmp_link)
        .map_err(|e| format!("could not create symlink {}: {e}", tmp_link.display()))?;
    if let Err(e) = fs::rename(&tmp_link, &link_path) {
        fs::remove_file(&tmp_link).ok();
        return Err(format!("could not install symlink {}: {e}", link_path.display()));
    }
    Ok(())
}

pub(super) fn remove_local_bin_symlink(prefix: &Path) {
    let Some(bin_dir) = local_bin_dir() else { return };
    let link_path = bin_dir.join(PACKAGE);
    let Ok(meta) = fs::symlink_metadata(&link_path) else { return };
    if !meta.file_type().is_symlink() {
        return;
    }
    let expected = prefix.join("bin").join(PACKAGE);
    if fs::read_link(&link_path).ok().as_deref() == Some(expected.as_path()) {
        fs::remove_file(&link_path).ok();
    }
}