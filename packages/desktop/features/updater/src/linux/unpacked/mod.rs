//! Universal unpacked Linux user install (`<prefix>/bin/<slug>` + `install.json`), staging
//! verification, XDG `.desktop` / hicolor icon registration, and `--install-linux` /
//! `--uninstall-linux` CLI bootstrapper.
//!
//! Default `<prefix>` lives outside user/server data directories (`~/.local/lib/<slug>` when
//! `XDG_DATA_HOME` is unset, or `<XDG_DATA_HOME>/<slug>-app` when `XDG_DATA_HOME` is explicitly
//! set) so it never collides with `$XDG_DATA_HOME/opencode` (`opencode.db`, sessions, storage).
//!
//! Layout inside `<prefix>` matches the `$root/usr` tree emitted by
//! `apps/desktop/scripts/package-linux.sh`'s `$stem.tar.zst` (keeping packaged
//! `share/applications/*.desktop` byte-identical for `ocpatch-v1` delta base verification):
//! - `bin/<slug>` (`0755`)
//! - `share/<slug>/opencode-cli` (`0755`, optional)
//! - `share/applications/<wm_class>.desktop` (`0644`, optional, unmodified)
//! - `share/icons/hicolor/<size>x<size>/apps/<slug>.png` (`0644`, optional)
//! - `install.json` (`0644`, `{ "schema": 1, "channel": "...", "installed_at": ..., "xdg_registered": ..., "installed_icons": [...] }`)

use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, Permissions};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use super::appimage;
use super::clone::{LinuxCloner, sanitize_file_mode};
use super::detect::{LINUX_CHANNEL, LinuxChannel, PACKAGE, RECEIPT_CHANNEL};
use super::dirfd::{self, VerifiedDir};

mod xdg;

pub use self::xdg::{
    XdgRefreshOutcome, default_prefix, local_bin_dir, quote_desktop_exec,
    refresh_xdg_if_registered, refresh_xdg_registration, url_scheme, xdg_data_home,
};

pub const INSTALL_RECEIPT_NAME: &str = "install.json";
pub const INSTALL_SCHEMA: u32 = 1;
pub const UNPACKED_SUBDIR: &str = "unpacked";

const fn non_empty_or(env: Option<&'static str>, fallback: &'static str) -> &'static str {
    match env {
        Some(s) => {
            if s.is_empty() { fallback } else { s }
        }
        None => fallback,
    }
}

const DEFAULT_APP_NAME: &str = match LINUX_CHANNEL {
    LinuxChannel::Stable => "OpenCode",
    LinuxChannel::Dev | LinuxChannel::Local => "OpenCode Dev",
    LinuxChannel::Beta => "OpenCode (Rune) Beta",
};
const DEFAULT_WM_CLASS: &str = match LINUX_CHANNEL {
    LinuxChannel::Stable => "ai.opencode.desktop",
    LinuxChannel::Dev => "ai.opencode.desktop.dev",
    LinuxChannel::Beta => "opencode-rune",
    LinuxChannel::Local => "ai.opencode.desktop.local",
};

pub(super) const APP_NAME: &str = non_empty_or(option_env!("OPENCODE_RUNE_APP_NAME"), DEFAULT_APP_NAME);
pub(super) const WM_CLASS: &str = non_empty_or(option_env!("OPENCODE_RUNE_BUNDLE_ID"), DEFAULT_WM_CLASS);
pub(super) const ICON_SIZES: &[u32] = &[16, 22, 24, 32, 48, 64, 128, 256, 512];
pub(super) static INSTALL_SEQ: AtomicU64 = AtomicU64::new(1);



#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct InstallReceipt {
    pub schema: u32,
    pub channel: String,
    pub installed_at: u64,
    pub xdg_registered: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub installed_icons: Vec<String>,
}

fn now_unix_secs() -> u64 {
    (opencode_platform::wall_ms() / 1000).max(0) as u64
}

/// Reads and validates `<root>/install.json`, requiring a user-owned regular non-symlink file
/// with `schema == 1`.
pub fn read_install_receipt(root: &Path) -> Option<InstallReceipt> {
    let path = root.join(INSTALL_RECEIPT_NAME);
    let uid = dirfd::effective_uid();
    let meta = fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || (uid != 0 && meta.uid() != uid) {
        return None;
    }
    let text = fs::read_to_string(&path).ok()?;
    let receipt: InstallReceipt = serde_json::from_str(&text).ok()?;
    (receipt.schema == INSTALL_SCHEMA && !receipt.channel.is_empty()).then_some(receipt)
}

/// Atomically writes `<root>/install.json` with `0644` permissions.
pub fn write_install_receipt(root: &Path, receipt: &InstallReceipt) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(receipt)
        .map_err(|e| format!("could not encode {INSTALL_RECEIPT_NAME}: {e}"))?;
    xdg::write_file_atomic(root, INSTALL_RECEIPT_NAME, &bytes, 0o644)
}

fn receipt_matches_channel(root: &Path, receipt: &InstallReceipt, running_from_root: bool) -> bool {
    if receipt.channel == RECEIPT_CHANNEL {
        if LINUX_CHANNEL == LinuxChannel::Dev
            && !running_from_root
            && root.join("bin/opencode-rune").is_file()
            && !root.join("bin/opencode-dev").is_file()
        {
            return false;
        }
        return true;
    }
    LINUX_CHANNEL == LinuxChannel::Beta
        && receipt.channel == "dev"
        && (running_from_root || xdg::has_legacy_beta_evidence(root, receipt))
}

/// Carries `<installed_root>/install.json` forward into `<staged_unpacked>/install.json` before
/// swapping so the replacement install keeps its XDG registration and managed icon list and
/// normalizes any migrated legacy beta receipt to `RECEIPT_CHANNEL`.
pub fn carry_install_receipt(installed_root: &Path, staged_unpacked: &Path) -> Result<(), String> {
    let mut receipt = read_install_receipt(installed_root).unwrap_or_else(|| InstallReceipt {
        schema: INSTALL_SCHEMA,
        channel: RECEIPT_CHANNEL.to_owned(),
        installed_at: now_unix_secs(),
        xdg_registered: false,
        installed_icons: Vec::new(),
    });
    receipt.channel = RECEIPT_CHANNEL.to_owned();
    write_install_receipt(staged_unpacked, &receipt)
}

fn has_control_chars(path: &Path) -> bool {
    path.as_os_str().as_bytes().iter().any(|&b| b < 0x20 || b == 0x7f)
}

fn has_user_data_sentinels(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if s == "storage" || s.starts_with("opencode.sqlite") || s.starts_with("opencode.db") {
            return true;
        }
    }
    false
}

fn is_forbidden_prefix(prefix: &Path) -> bool {
    if !prefix.is_absolute()
        || has_control_chars(prefix)
        || prefix.components().any(|c| matches!(c, Component::ParentDir))
        || prefix == Path::new("/")
        || prefix == Path::new("/usr")
        || prefix == Path::new("/usr/local")
    {
        return true;
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && (prefix == home
            || prefix == home.join(".local/share/opencode")
            || prefix == home.join(".local/share/rune-opencode"))
    {
        return true;
    }
    if let Some(data_home) = xdg_data_home()
        && (prefix == data_home
            || prefix == data_home.join("opencode")
            || prefix == data_home.join("rune-opencode"))
    {
        return true;
    }
    false
}

fn resolve_prefix(prefix_override: Option<&Path>) -> Result<PathBuf, String> {
    let prefix = match prefix_override {
        Some(p) if has_control_chars(p) => {
            return Err("install prefix must not contain control characters".into());
        }
        Some(p) if p.is_absolute() => p.to_path_buf(),
        Some(p) => std::env::current_dir()
            .map_err(|e| format!("could not resolve working directory: {e}"))?
            .join(p),
        None => default_prefix()
            .ok_or_else(|| "could not resolve default install prefix".to_owned())?,
    };
    if is_forbidden_prefix(&prefix) {
        return Err(format!("refusing unsafe or reserved install prefix {}", prefix.display()));
    }
    Ok(prefix)
}

/// Verifies that `<root>` is a writable, user-owned unpacked install directory (`0700`/`0755`/
/// `0775` UPG, zero world-write, non-symlink) inside a verified writable parent directory, and
/// that `<root>/bin/<slug>` is a regular user-owned file. Returns the parent's `(dev, ino)`.
pub fn check_writable(root: &Path) -> Result<(u64, u64), String> {
    if is_forbidden_prefix(root) {
        return Err(format!("refusing system or reserved install root {}", root.display()));
    }
    if has_user_data_sentinels(root) {
        return Err(format!("refusing install root {} containing user data", root.display()));
    }
    let Some(parent) = root.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err("install root has no parent directory".into());
    };
    let root_name = root.file_name().ok_or_else(|| "install root has no name".to_owned())?;
    let root_cname = dirfd::entry_name_cstring(root_name, "install root name")?;
    let bin_cname = dirfd::entry_name_cstring(OsStr::new(PACKAGE), "binary name")?;
    let uid = dirfd::effective_uid();

    let parent_id = dirfd::check_parent_dir(parent, uid)?;
    let parent_vdir = VerifiedDir::open_pinned(parent, parent_id, uid)?;
    let root_vdir = parent_vdir.open_subdir(&root_cname, uid)?;
    if root_vdir.is_noexec() {
        return Err(format!("{} is on a noexec mount", root.display()));
    }
    let bin_vdir = root_vdir.open_subdir(c"bin", uid)?;
    let bin_st = bin_vdir
        .stat_entry(&bin_cname)
        .map_err(|e| format!("cannot inspect {}/bin/{PACKAGE}: {e}", root.display()))?;
    if !bin_st.is_regular {
        return Err(format!("{}/bin/{PACKAGE} is not a regular file", root.display()));
    }
    if uid != 0 && bin_st.uid != uid {
        return Err(format!("{}/bin/{PACKAGE} is owned by another user", root.display()));
    }

    let seq = INSTALL_SEQ.fetch_add(1, Ordering::Relaxed);
    let probe_str = format!(".opencode-rune-unpacked-probe-{}-{seq}", std::process::id());
    let probe_cname = dirfd::entry_name_cstring(OsStr::new(&probe_str), "probe file")?;
    let probe_file = parent_vdir
        .create_new_file(&probe_cname, 0o600)
        .map_err(|e| format!("{} is not writable ({e})", parent.display()))?;
    drop(probe_file);
    parent_vdir.unlink_entry(&probe_cname).ok();
    parent_vdir.verify_pinned(parent, parent_id, uid)?;
    Ok(parent_id)
}

/// Detects an unpacked user install when `exe` resolves to `<install_root>/bin/<slug>`,
/// `<install_root>/install.json` exists (`schema == 1`), and `<install_root>` + its parent pass
/// `VerifiedDir` ownership and writability checks.
pub fn detect_unpacked(exe: &Path) -> Option<(PathBuf, (u64, u64))> {
    let resolved = exe.canonicalize().ok().unwrap_or_else(|| exe.to_path_buf());
    if resolved.file_name() != Some(OsStr::new(PACKAGE)) {
        return None;
    }
    let bin_dir = resolved.parent()?;
    if bin_dir.file_name() != Some(OsStr::new("bin")) {
        return None;
    }
    let root = bin_dir.parent()?.to_path_buf();
    if is_forbidden_prefix(&root) {
        return None;
    }
    let receipt = read_install_receipt(&root)?;
    if !receipt_matches_channel(&root, &receipt, true) {
        return None;
    }
    match check_writable(&root) {
        Ok(parent_id) => Some((root, parent_id)),
        Err(why) => {
            eprintln!("updater: unpacked install at {} is not writable ({why})", root.display());
            None
        }
    }
}

/// Validates `<unpacked_dir>/bin/<slug>` permissions, ELF64 host header, and `--version`
/// output (with `OPENCODE_STAGE_WARM=1` single-launch cache warming) under a strictly
/// deadline-bounded non-blocking `FD_CLOEXEC` pipe drain.
///
/// When a bundled `share/<slug>/opencode-cli` is present, warms it in parallel via `--version`
/// (bounded 3 s timeout, zero error propagation) so OS page cache and `ld.so` are warm before
/// post-update launch. Copying into `<data>/cli/<ver>-<arch>/opencode-cli` intentionally stays
/// decoupled in `apps/desktop`'s `sidecar/cli.rs` so background staging never writes user data
/// or duplicates CLI stage naming/cleanup across crates.
pub fn verify_staged_tree(
    unpacked_dir: &Path,
    stage_dir: &Path,
    expected_version: &str,
    expected_channel: &str,
    allow_any_channel: bool,
) -> Result<(), String> {
    let bin_path = unpacked_dir.join("bin").join(PACKAGE);
    let meta = fs::symlink_metadata(&bin_path)
        .map_err(|e| format!("staged binary missing ({}): {e}", bin_path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!("staged binary {} is not a regular file", bin_path.display()));
    }
    let mode = appimage::sanitize_exec_mode(meta.mode());
    fs::set_permissions(&bin_path, Permissions::from_mode(mode))
        .map_err(|e| format!("could not set mode on staged binary: {e}"))?;

    let cli_path = unpacked_dir.join("share").join(PACKAGE).join("opencode-cli");
    let cli_warm = if let Ok(cm) = fs::symlink_metadata(&cli_path)
        && !cm.file_type().is_symlink()
        && cm.is_file()
    {
        fs::set_permissions(&cli_path, Permissions::from_mode(appimage::sanitize_exec_mode(cm.mode()))).ok();
        let cli_cwd = stage_dir.to_path_buf();
        std::thread::Builder::new()
            .name("updater-cli-warm".into())
            .spawn(move || {
                appimage::warm_optional_binary(&cli_path, &cli_cwd, std::time::Duration::from_secs(3));
            })
            .ok()
    } else {
        None
    };

    let res = appimage::probe_binary_version(
        &bin_path,
        stage_dir,
        expected_version,
        expected_channel,
        allow_any_channel,
    );
    // Always join the bounded CLI warm worker before returning so `stage_dir` is never promoted or
    // deleted while a child still references it.
    if let Some(handle) = cli_warm {
        handle.join().ok();
    }
    res
}

/// Unconditionally flushes `bin/<slug>` and (when present) `share/<slug>/opencode-cli` via
/// `sync_file_range(SYNC_FILE_RANGE_WRITE)` + `fdatasync` before atomic promotion.
pub fn sync_tree_binaries(unpacked_dir: &Path) -> Result<(), String> {
    let bin_path = unpacked_dir.join("bin").join(PACKAGE);
    sync_regular_file(&bin_path, "staged binary")?;
    let cli_path = unpacked_dir.join("share").join(PACKAGE).join("opencode-cli");
    if fs::symlink_metadata(&cli_path)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file())
    {
        sync_regular_file(&cli_path, "staged opencode-cli")?;
    }
    Ok(())
}

fn sync_regular_file(path: &Path, label: &str) -> Result<(), String> {
    let f = File::open(path).map_err(|e| format!("could not open {label} for sync: {e}"))?;
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    appimage::sync_file_range_write(&f, 0, len);
    f.sync_data().map_err(|e| format!("fdatasync failed for {label}: {e}"))
}

/// Returns `(share_dir, from_appdir)` for optional bundled CLI, icons, docs, and `.desktop`.
fn discover_source_share(exe: &Path) -> Option<(PathBuf, bool)> {
    if let Some(appdir) = std::env::var_os("APPDIR").filter(|v| !v.is_empty()) {
        let cand = PathBuf::from(appdir).join("usr/share");
        if cand.is_dir() {
            return Some((cand, true));
        }
    }
    let bin_dir = exe.parent()?;
    if bin_dir.file_name() == Some(OsStr::new("bin")) {
        let cand = bin_dir.parent()?.join("share");
        if cand.is_dir() {
            return Some((cand, false));
        }
    }
    None
}

/// Copies a packaged `.desktop` into `<install_root>/share/applications/`, restoring
/// `Exec=<slug> ` -> `Exec=/usr/bin/<slug> ` when bootstrapped from an AppImage (`package-linux.sh`
/// rewrites `/usr/bin/$slug` to `$slug` inside AppDir) so the file stays byte-identical to
/// `.tar.zst` for first-update `ocpatch-v1` delta verification.
fn copy_packaged_desktop(
    cloner: &LinuxCloner,
    src: &Path,
    dst: &Path,
    from_appdir: bool,
) -> Result<(), String> {
    if !from_appdir {
        let _ = copy_optional_file(cloner, src, dst, 0o644)?;
        return Ok(());
    }
    let Ok(meta) = fs::symlink_metadata(src) else { return Ok(()) };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Ok(());
    }
    let raw = fs::read_to_string(src)
        .map_err(|e| format!("could not read packaged desktop {}: {e}", src.display()))?;
    let from_prefix = format!("Exec={PACKAGE} ");
    let to_prefix = format!("Exec=/usr/bin/{PACKAGE} ");
    let mut normalized = String::with_capacity(raw.len() + 16);
    for seg in raw.split_inclusive('\n') {
        if let Some(rest) = seg.strip_prefix(&from_prefix) {
            normalized.push_str(&to_prefix);
            normalized.push_str(rest);
        } else {
            normalized.push_str(seg);
        }
    }
    let dst_parent = dst.parent().ok_or_else(|| "desktop file has no parent".to_owned())?;
    let dst_name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "desktop file has invalid name".to_owned())?;
    xdg::write_file_atomic(dst_parent, dst_name, normalized.as_bytes(), 0o644)
}

fn copy_optional_file(
    cloner: &LinuxCloner,
    src: &Path,
    dst: &Path,
    mode: u32,
) -> Result<bool, String> {
    let Ok(meta) = fs::symlink_metadata(src) else {
        return Ok(false);
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Ok(false);
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    cloner
        .copy_path_or_reflink(src, dst, Some(sanitize_file_mode(mode)))
        .map_err(|e| format!("could not copy {} -> {}: {e}", src.display(), dst.display()))?;
    Ok(true)
}

/// Bootstraps or updates an unpacked user install at `prefix_override` (default
/// `~/.local/lib/<slug>` or `<XDG_DATA_HOME>/<slug>-app`) from `source_exe` (default
/// `/proc/self/exe`), preserving packaged `share/applications/*.desktop` verbatim for `ocpatch-v1`
/// base verification, writing `install.json`, installing `~/.local/bin/<slug>` (without
/// overwriting unrelated entries), and registering managed XDG `.desktop` + hicolor icons.
pub fn install_linux(
    prefix_override: Option<&Path>,
    source_exe: Option<&Path>,
    register_xdg: bool,
) -> Result<PathBuf, String> {
    let prefix = resolve_prefix(prefix_override)?;
    let parent = prefix
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "install prefix has no parent directory".to_owned())?;
    let prefix_name = prefix.file_name().ok_or_else(|| "install prefix has no name".to_owned())?;
    let prefix_cname = dirfd::entry_name_cstring(prefix_name, "install prefix name")?;
    let uid = dirfd::effective_uid();

    fs::create_dir_all(parent)
        .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    let parent_id = dirfd::check_parent_dir(parent, uid)?;
    let parent_vdir = VerifiedDir::open_pinned(parent, parent_id, uid)?;

    let mut prev_installed_icons: Vec<String> = Vec::new();
    let existing_install = match parent_vdir.stat_entry(&prefix_cname) {
        Ok(st) => {
            if !st.is_dir || (uid != 0 && st.uid != uid) {
                return Err(format!("{} exists and is not a user-owned directory", prefix.display()));
            }
            let _ = parent_vdir.open_subdir(&prefix_cname, uid)?;
            if has_user_data_sentinels(&prefix) {
                return Err(format!(
                    "refusing to overwrite directory {} containing user/server data",
                    prefix.display()
                ));
            }
            let is_empty = fs::read_dir(&prefix)
                .map_err(|e| format!("cannot inspect {}: {e}", prefix.display()))?
                .next()
                .is_none();
            if !is_empty {
                let Some(prev) = read_install_receipt(&prefix) else {
                    return Err(format!(
                        "refusing to overwrite non-empty directory {} without a valid {INSTALL_RECEIPT_NAME}",
                        prefix.display()
                    ));
                };
                if !receipt_matches_channel(&prefix, &prev, false) {
                    return Err(format!(
                        "refusing to overwrite {} install at {} with a {RECEIPT_CHANNEL} build",
                        prev.channel,
                        prefix.display()
                    ));
                }
                prev_installed_icons = prev.installed_icons;
            }
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(format!("cannot inspect {}: {e}", prefix.display())),
    };

    let exe_raw = match source_exe {
        Some(p) => p.to_path_buf(),
        None => std::env::current_exe().map_err(|e| format!("cannot resolve current executable: {e}"))?,
    };
    let exe_real = exe_raw.canonicalize().unwrap_or(exe_raw);
    appimage::validate_elf64_host_header(&exe_real, "source executable")?;

    let seq = INSTALL_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage_name = format!(
        ".{}.install-{}-{seq}",
        prefix_name.to_string_lossy(),
        std::process::id()
    );
    let stage_cname = dirfd::entry_name_cstring(OsStr::new(&stage_name), "install stage dir")?;
    let stage_dir = parent.join(&stage_name);
    let mut db = DirBuilder::new();
    db.mode(0o755);
    db.create(&stage_dir)
        .map_err(|e| format!("could not create install staging dir: {e}"))?;

    let cloner = LinuxCloner::new();
    let populate = (|| -> Result<(), String> {
        let bin_dir = stage_dir.join("bin");
        fs::create_dir_all(&bin_dir).map_err(|e| format!("could not create bin dir: {e}"))?;
        let dst_bin = bin_dir.join(PACKAGE);
        cloner
            .copy_path_or_reflink(&exe_real, &dst_bin, Some(0o755))
            .map_err(|e| format!("could not copy executable into {}: {e}", dst_bin.display()))?;

        if let Some((src_share, from_appdir)) = discover_source_share(&exe_real) {
            let src_pkg = src_share.join(PACKAGE);
            let dst_pkg = stage_dir.join("share").join(PACKAGE);
            let _ = copy_optional_file(
                &cloner,
                &src_pkg.join("opencode-cli"),
                &dst_pkg.join("opencode-cli"),
                0o755,
            )?;
            let _ = copy_optional_file(
                &cloner,
                &src_pkg.join("opencode-cli.version"),
                &dst_pkg.join("opencode-cli.version"),
                0o644,
            )?;
            let _ = copy_optional_file(
                &cloner,
                &src_pkg.join("apparmor-profile"),
                &dst_pkg.join("apparmor-profile"),
                0o644,
            )?;
            // Preserve packaged `.desktop` files byte-identical to `.tar.zst` so `ocpatch-v1`
            // delta base verification succeeds on the very first update (including AppImage installs).
            let src_apps = src_share.join("applications");
            if src_apps.is_dir()
                && let Ok(entries) = fs::read_dir(&src_apps)
            {
                let dst_apps = stage_dir.join("share/applications");
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    if name.to_string_lossy().ends_with(".desktop") {
                        copy_packaged_desktop(&cloner, &entry.path(), &dst_apps.join(name), from_appdir)?;
                    }
                }
            }
            for &size in ICON_SIZES {
                let rel = format!("icons/hicolor/{size}x{size}/apps/{PACKAGE}.png");
                let _ = copy_optional_file(
                    &cloner,
                    &src_share.join(&rel),
                    &stage_dir.join("share").join(&rel),
                    0o644,
                )?;
            }
            let src_doc = src_share.join("doc").join(PACKAGE);
            if src_doc.is_dir()
                && let Ok(entries) = fs::read_dir(&src_doc)
            {
                let dst_doc = stage_dir.join("share/doc").join(PACKAGE);
                for entry in entries.flatten() {
                    let _ = copy_optional_file(
                        &cloner,
                        &entry.path(),
                        &dst_doc.join(entry.file_name()),
                        0o644,
                    )?;
                }
            }
        }

        let receipt = InstallReceipt {
            schema: INSTALL_SCHEMA,
            channel: RECEIPT_CHANNEL.to_owned(),
            installed_at: now_unix_secs(),
            xdg_registered: false,
            installed_icons: prev_installed_icons.clone(),
        };
        write_install_receipt(&stage_dir, &receipt)?;
        sync_tree_binaries(&stage_dir)?;
        Ok(())
    })();

    if let Err(e) = populate {
        fs::remove_dir_all(&stage_dir).ok();
        return Err(e);
    }

    if existing_install {
        match parent_vdir.exchange_with(&stage_cname, &parent_vdir, &prefix_cname) {
            Ok(()) => {
                parent_vdir.sync().ok();
                fs::remove_dir_all(&stage_dir).ok();
            }
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)) => {
                let bak_name = format!(
                    ".{}.rollback-{}.bak",
                    prefix_name.to_string_lossy(),
                    std::process::id()
                );
                let bak_cname = dirfd::entry_name_cstring(OsStr::new(&bak_name), "install backup")?;
                let bak_path = parent.join(&bak_name);
                fs::remove_dir_all(&bak_path).ok();
                parent_vdir.rename_entry(&prefix_cname, &bak_cname).map_err(|err| {
                    fs::remove_dir_all(&stage_dir).ok();
                    format!("could not move existing install aside: {err}")
                })?;
                if let Err(err) = parent_vdir.rename_entry(&stage_cname, &prefix_cname) {
                    let rb = parent_vdir.rename_entry(&bak_cname, &prefix_cname);
                    fs::remove_dir_all(&stage_dir).ok();
                    return match rb {
                        Ok(()) => Err(format!("could not move new install into place: {err}")),
                        Err(rbe) => Err(format!(
                            "could not move new install into place ({err}); rollback also failed ({rbe})"
                        )),
                    };
                }
                parent_vdir.sync().ok();
                fs::remove_dir_all(&bak_path).ok();
            }
            Err(e) => {
                fs::remove_dir_all(&stage_dir).ok();
                return Err(format!("could not replace existing install: {e}"));
            }
        }
    } else if let Err(e) = parent_vdir.rename_entry(&stage_cname, &prefix_cname) {
        fs::remove_dir_all(&stage_dir).ok();
        return Err(format!("could not finalize install at {}: {e}", prefix.display()));
    } else {
        parent_vdir.sync().ok();
    }

    xdg::install_local_bin_symlink(&prefix)?;
    if register_xdg {
        let outcome = refresh_xdg_registration(&prefix, &prev_installed_icons)?;
        let final_receipt = InstallReceipt {
            schema: INSTALL_SCHEMA,
            channel: RECEIPT_CHANNEL.to_owned(),
            installed_at: now_unix_secs(),
            xdg_registered: outcome.xdg_registered,
            installed_icons: outcome.installed_icons,
        };
        write_install_receipt(&prefix, &final_receipt)?;
    }
    Ok(prefix)
}

/// Cleanly removes an unpacked user install at `prefix_override` strictly after verifying
/// ownership, absence of user/server data, and `<prefix>/install.json`, removing only the managed
/// `~/.local/bin/<slug>` symlink (when pointing into `<prefix>/bin/<slug>`), managed `.desktop`
/// (`X-OpenCode-Managed=true`), and icons recorded in `install.json`.
pub fn uninstall_linux(prefix_override: Option<&Path>) -> Result<(), String> {
    let prefix = resolve_prefix(prefix_override)?;
    if has_user_data_sentinels(&prefix) {
        return Err(format!(
            "refusing to uninstall {}: directory contains user/server data",
            prefix.display()
        ));
    }
    let parent = prefix
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "install prefix has no parent directory".to_owned())?;
    let prefix_name = prefix.file_name().ok_or_else(|| "install prefix has no name".to_owned())?;
    let prefix_cname = dirfd::entry_name_cstring(prefix_name, "install prefix name")?;
    let uid = dirfd::effective_uid();

    let parent_id = dirfd::check_parent_dir(parent, uid)?;
    let parent_vdir = VerifiedDir::open_pinned(parent, parent_id, uid)?;
    let _root_vdir = parent_vdir.open_subdir(&prefix_cname, uid)?;
    let Some(receipt) = read_install_receipt(&prefix) else {
        return Err(format!(
            "refusing to uninstall {}: missing or foreign {INSTALL_RECEIPT_NAME}",
            prefix.display()
        ));
    };
    if !receipt_matches_channel(&prefix, &receipt, false) {
        return Err(format!(
            "refusing to uninstall {} install at {} using a {RECEIPT_CHANNEL} build",
            receipt.channel,
            prefix.display()
        ));
    }

    xdg::remove_local_bin_symlink(&prefix);
    xdg::remove_xdg_registration(&prefix, &receipt);
    fs::remove_dir_all(&prefix)
        .map_err(|e| format!("could not remove {}: {e}", prefix.display()))?;
    parent_vdir.sync().ok();
    Ok(())
}

fn parse_prefix_args(allow_no_xdg: bool) -> Result<(Option<PathBuf>, bool), String> {
    let mut prefix: Option<PathBuf> = None;
    let mut register_xdg = true;
    let mut it = std::env::args_os().skip(2);
    while let Some(arg_os) = it.next() {
        let Some(arg) = arg_os.to_str() else {
            return Err("invalid non-UTF-8 argument".into());
        };
        if arg == "--prefix" {
            let val = it.next().ok_or_else(|| "--prefix requires a directory path".to_owned())?;
            prefix = Some(PathBuf::from(val));
        } else if let Some(val) = arg.strip_prefix("--prefix=") {
            if val.is_empty() {
                return Err("--prefix requires a non-empty directory path".into());
            }
            prefix = Some(PathBuf::from(val));
        } else if allow_no_xdg && arg == "--no-xdg" {
            register_xdg = false;
        } else {
            return Err(format!("unknown argument: {arg}"));
        }
    }
    Ok((prefix, register_xdg))
}

/// CLI entrypoint for `opencode-desktop --install-linux [--prefix <dir>] [--no-xdg]`.
pub fn run_install_cli() -> i32 {
    let (prefix, register_xdg) = match parse_prefix_args(true) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("error: {e}\nusage: {PACKAGE} --install-linux [--prefix <dir>] [--no-xdg]");
            return 2;
        }
    };
    match install_linux(prefix.as_deref(), None, register_xdg) {
        Ok(installed) => {
            println!("Installed {APP_NAME} to {}", installed.display());
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// CLI entrypoint for `opencode-desktop --uninstall-linux [--prefix <dir>]`.
pub fn run_uninstall_cli() -> i32 {
    let (prefix, _) = match parse_prefix_args(false) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("error: {e}\nusage: {PACKAGE} --uninstall-linux [--prefix <dir>]");
            return 2;
        }
    };
    match uninstall_linux(prefix.as_deref()) {
        Ok(()) => {
            let target = prefix
                .or_else(default_prefix)
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            println!("Uninstalled {APP_NAME} from {target}");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}