//! Housekeeping beside the update flow: sweeping dead stages and swap leftovers, the
//! `staged-bundle.json` receipt (with O(1) inode/size/ctime metadata for fast click-time
//! verification and cross-restart `ready-*` reuse), the `installed-bundle.json` receipt, and
//! `apply-error.json` for out-of-process helper failures.

use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::engine;

#[allow(unsafe_code)]
pub(super) fn current_euid() -> u32 {
    // SAFETY: `geteuid(2)` is always safe to call and never fails.
    unsafe { libc::geteuid() }
}

fn pid_alive(pid: u32) -> bool {
    if pid == std::process::id() {
        return true;
    }
    match Command::new("/bin/kill").args(["-0", &pid.to_string()]).output() {
        Ok(out) if out.status.success() => true,
        Ok(out) => String::from_utf8_lossy(&out.stderr).contains("Operation not permitted"),
        Err(_) => true,
    }
}

fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
}

/// True when `path` is a non-symlink directory owned by the current effective UID with strict
/// `0700` permissions (so no other local user can tamper with staged bundles inside it).
pub(super) fn is_private_owned_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| {
        !m.file_type().is_symlink()
            && m.is_dir()
            && (m.mode() & 0o777) == 0o700
            && m.uid() == current_euid()
    })
}

/// Creates `path` (if missing), verifies it is a non-symlink directory owned by the current
/// effective UID, and enforces `0700` permissions.
pub(super) fn ensure_private_dir(path: &Path) -> Result<(), String> {
    if std::fs::symlink_metadata(path).is_err() {
        std::fs::create_dir_all(path).map_err(|e| format!("could not create {}: {e}", path.display()))?;
    }
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("could not inspect {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!("{} is not a real directory", path.display()));
    }
    if meta.uid() != current_euid() {
        return Err(format!("{} is not owned by the current user", path.display()));
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("could not set 0700 on {}: {e}", path.display()))?;
    Ok(())
}

fn parse_pid_prefix(rest: &str) -> Option<u32> {
    rest.split_once('-')?.0.parse().ok()
}

fn parse_ready_pid(rest: &str) -> Option<u32> {
    let (_, tail) = rest.split_once('-')?;
    parse_pid_prefix(tail)
}

fn is_valid_ready_dir_name(name: &str, sha256: &str) -> bool {
    let Some(rest) = name.strip_prefix("ready-") else { return false };
    let Some(tail) = rest.strip_prefix(sha256).and_then(|s| s.strip_prefix('-')) else { return false };
    parse_pid_prefix(tail).is_some() && !name.contains(['/', '\\', '\0', ':']) && !name.contains("..")
}

/// Sweeps dead-PID `stage-*` directories and orphaned `ready-*` directories inside `stage_root`
/// while preserving the single active `ready-*` directory referenced by `staged-bundle.json`
/// (plus any live-PID workspace).
pub(super) fn sweep_old_stages(stage_root: &Path, updates_dir: &Path) {
    if !is_real_dir(stage_root) {
        return;
    }
    let active_ready = read_staged_receipt(updates_dir).and_then(|r| {
        let dir = r.ready_dir(updates_dir)?;
        (dir.parent() == Some(stage_root)).then_some(r.dir)
    });
    let Ok(entries) = std::fs::read_dir(stage_root) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else { continue };
        if !entry.file_type().is_ok_and(|ft| ft.is_dir() && !ft.is_symlink()) {
            continue;
        }
        let sweep = if let Some(rest) = name_str.strip_prefix("stage-") {
            !parse_pid_prefix(rest).is_some_and(pid_alive)
        } else if let Some(rest) = name_str.strip_prefix("ready-") {
            active_ready.as_deref() != Some(name_str) && !parse_ready_pid(rest).is_some_and(pid_alive)
        } else {
            false
        };
        if sweep {
            std::fs::remove_dir_all(entry.path()).ok();
        }
    }
}

/// Removes dead-PID swap leftovers beside `app` (and non-symlink legacy `.update`/`.previous` dirs),
/// never following symlinks and never touching leftovers of a still-running process.
pub(super) fn sweep_swap_leftovers(app: &Path) {
    let Some(parent) = app.parent().filter(|p| is_real_dir(p)) else { return };
    let Some(name) = app.file_name().and_then(|n| n.to_str()) else { return };
    let Ok(entries) = std::fs::read_dir(parent) else { return };
    let (legacy_u, legacy_p) = (format!(".{name}.update"), format!(".{name}.previous"));
    let prefixes = [
        format!(".{name}.update-"),
        format!(".{name}.previous-"),
        format!(".{name}.incoming-"),
        format!(".{name}.failed-"),
    ];
    for entry in entries.flatten() {
        let n = entry.file_name();
        let Some(n) = n.to_str() else { continue };
        let dead = n == legacy_u
            || n == legacy_p
            || prefixes
                .iter()
                .find_map(|p| n.strip_prefix(p.as_str()))
                .and_then(parse_pid_prefix)
                .is_some_and(|pid| !pid_alive(pid));
        if dead && entry.file_type().is_ok_and(|ft| ft.is_dir() && !ft.is_symlink()) {
            std::fs::remove_dir_all(entry.path()).ok();
        }
    }
}

const INSTALLED_RECEIPT: &str = "installed-bundle.json";
const STAGED_RECEIPT: &str = "staged-bundle.json";
const APPLY_ERROR_RECEIPT: &str = "apply-error.json";

#[derive(Deserialize, Serialize)]
pub(super) struct InstalledBundle {
    pub(super) version: String,
    pub(super) sha256: String,
    pub(super) dev: u64,
    pub(super) ino: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StagedMeta {
    pub(super) exe_dev: u64,
    pub(super) exe_ino: u64,
    pub(super) exe_size: u64,
    pub(super) exe_ctime_nsec: i64,
    pub(super) app_dev: u64,
    pub(super) app_ino: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct StagedBundle {
    pub(super) version: String,
    pub(super) sha256: String,
    pub(super) dir: String,
    /// Optional target-volume staging root (e.g. `.OpenCode-Rune.updates-<uid>`) when the bundle
    /// lives on a different volume than `~/Library/Caches/<id>/Updates`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) root: Option<String>,
    pub(super) exe_dev: u64,
    pub(super) exe_ino: u64,
    #[serde(default)]
    pub(super) exe_size: u64,
    #[serde(default)]
    pub(super) exe_ctime_nsec: i64,
    #[serde(default)]
    pub(super) app_dev: u64,
    #[serde(default)]
    pub(super) app_ino: u64,
}

impl StagedBundle {
    pub(super) fn meta(&self) -> Option<StagedMeta> {
        (self.app_ino != 0 && self.exe_size != 0).then_some(StagedMeta {
            exe_dev: self.exe_dev,
            exe_ino: self.exe_ino,
            exe_size: self.exe_size,
            exe_ctime_nsec: self.exe_ctime_nsec,
            app_dev: self.app_dev,
            app_ino: self.app_ino,
        })
    }

    pub(super) fn ready_dir(&self, updates: &Path) -> Option<PathBuf> {
        match self.root.as_deref() {
            None => Some(updates.join(&self.dir)),
            Some(root) => {
                let root_path = Path::new(root);
                (root_path.is_absolute() && is_private_owned_dir(root_path))
                    .then(|| root_path.join(&self.dir))
            }
        }
    }
}

#[derive(Deserialize, Serialize)]
struct ApplyError {
    version: String,
    message: String,
}

pub(super) fn file_id(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

pub(super) fn file_dev(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|m| m.dev())
}

pub(super) fn staged_meta(app: &Path, exe: &Path) -> Option<StagedMeta> {
    let app_m = std::fs::symlink_metadata(app).ok()?;
    if app_m.file_type().is_symlink() || !app_m.is_dir() {
        return None;
    }
    let exe_m = std::fs::symlink_metadata(exe).ok()?;
    if exe_m.file_type().is_symlink() || !exe_m.is_file() {
        return None;
    }
    let exe_ctime_nsec = exe_m
        .ctime()
        .saturating_mul(1_000_000_000)
        .saturating_add(exe_m.ctime_nsec());
    Some(StagedMeta {
        exe_dev: exe_m.dev(),
        exe_ino: exe_m.ino(),
        exe_size: exe_m.size(),
        exe_ctime_nsec,
        app_dev: app_m.dev(),
        app_ino: app_m.ino(),
    })
}

fn write_json_atomic(updates: &Path, filename: &str, tmp_prefix: &str, bytes: &[u8]) -> Result<(), String> {
    std::fs::create_dir_all(updates).map_err(|e| format!("could not create update dir: {e}"))?;
    let tmp = updates.join(format!("{tmp_prefix}-{}", std::process::id()));
    if let Err(e) = std::fs::write(&tmp, bytes) {
        std::fs::remove_file(&tmp).ok();
        return Err(format!("could not write {filename}: {e}"));
    }
    if let Err(e) = std::fs::rename(&tmp, updates.join(filename)) {
        std::fs::remove_file(&tmp).ok();
        return Err(format!("could not persist {filename}: {e}"));
    }
    Ok(())
}

pub(super) fn read_staged_receipt(updates: &Path) -> Option<StagedBundle> {
    let text = std::fs::read_to_string(updates.join(STAGED_RECEIPT)).ok()?;
    let r: StagedBundle = serde_json::from_str(&text).ok()?;
    (r.sha256.len() == 64 && is_valid_ready_dir_name(&r.dir, &r.sha256)).then_some(r)
}

pub(super) fn write_staged_receipt(
    updates: &Path,
    stage_root: &Path,
    dir_name: &str,
    meta: StagedMeta,
    version: &str,
    sha256: &str,
) -> Result<(), String> {
    let root = (stage_root != updates)
        .then(|| stage_root.to_str().map(str::to_owned))
        .flatten();
    let json = serde_json::to_vec(&StagedBundle {
        version: version.to_owned(),
        sha256: sha256.to_owned(),
        dir: dir_name.to_owned(),
        root,
        exe_dev: meta.exe_dev,
        exe_ino: meta.exe_ino,
        exe_size: meta.exe_size,
        exe_ctime_nsec: meta.exe_ctime_nsec,
        app_dev: meta.app_dev,
        app_ino: meta.app_ino,
    })
    .map_err(|e| format!("could not encode {STAGED_RECEIPT}: {e}"))?;
    write_json_atomic(updates, STAGED_RECEIPT, "staged-bundle.tmp", &json)
}

pub(super) fn clear_staged_receipt(updates: &Path) {
    std::fs::remove_file(updates.join(STAGED_RECEIPT)).ok();
}

pub(super) fn read_installed_receipt(updates: &Path) -> Option<InstalledBundle> {
    let text = std::fs::read_to_string(updates.join(INSTALLED_RECEIPT)).ok()?;
    let r: InstalledBundle = serde_json::from_str(&text).ok()?;
    (r.sha256.len() == 64).then_some(r)
}

/// Promotes `Updates/installed-bundle.json` into `rune.installedRelease` when the running
/// executable's `(dev, ino)` matches the receipt written by a post-close `apply`. If neither the
/// running executable nor the current bundle at the install path matches (for example, the user
/// replaced the `.app` from a DMG), removes the stale receipt.
pub(super) fn sync_installed_receipt(updates: &Path, running_exe: &Path, installed_exe: &Path) {
    let Some(r) = read_installed_receipt(updates) else { return };
    if file_id(running_exe) == Some((r.dev, r.ino)) {
        engine::record_installed(&r.version, &r.sha256);
    } else if file_id(installed_exe) != Some((r.dev, r.ino)) {
        std::fs::remove_file(updates.join(INSTALLED_RECEIPT)).ok();
        if engine::read_installed_sha(&r.version).as_deref() == Some(r.sha256.as_str()) {
            opencode_platform::storage::write_json(engine::NAMESPACE, "rune.installedRelease", &serde_json::Value::Null);
        }
    }
}

pub(super) fn write_installed_receipt(updates: &Path, placed_exe: &Path, version: &str, sha256: &str) {
    let Some((dev, ino)) = file_id(placed_exe) else { return };
    let Ok(json) = serde_json::to_vec(&InstalledBundle { version: version.to_owned(), sha256: sha256.to_owned(), dev, ino }) else {
        return;
    };
    if let Err(e) = write_json_atomic(updates, INSTALLED_RECEIPT, "installed-bundle.tmp", &json) {
        eprintln!("updater: {e}");
    }
}

pub(super) fn record_apply_failure(updates: &Path, version: &str, message: &str) {
    let Ok(json) = serde_json::to_vec(&ApplyError { version: version.to_owned(), message: message.to_owned() }) else {
        return;
    };
    write_json_atomic(updates, APPLY_ERROR_RECEIPT, "apply-error.tmp", &json).ok();
}

pub(super) fn clear_apply_failure(updates: &Path) {
    std::fs::remove_file(updates.join(APPLY_ERROR_RECEIPT)).ok();
}

pub(super) fn take_apply_failure(updates: &Path) -> Option<String> {
    let path = updates.join(APPLY_ERROR_RECEIPT);
    let text = std::fs::read_to_string(&path).ok()?;
    std::fs::remove_file(&path).ok();
    let r: ApplyError = serde_json::from_str(&text).ok()?;
    Some(format!("Could not install {}: {}", r.version, r.message))
}