//! Housekeeping beside the update flow: sweeping dead stages and swap leftovers, the
//! `staged-bundle.json` receipt for cross-restart `ready-*` reuse and delta chaining, and the
//! `installed-bundle.json` receipt that survives a post-close `apply`.

use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::engine;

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

/// Sweeps dead-PID `stage-*` directories and orphaned `ready-*` directories while preserving the
/// single active `ready-*` directory referenced by `staged-bundle.json` (plus any live-PID
/// workspace).
pub(super) fn sweep_old_stages(root: &Path) {
    if !is_real_dir(root) {
        return;
    }
    let active_ready = read_staged_receipt(root).map(|r| r.dir);
    let Ok(entries) = std::fs::read_dir(root) else { return };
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
    let (prefix_u, prefix_p) = (format!(".{name}.update-"), format!(".{name}.previous-"));
    for entry in entries.flatten() {
        let n = entry.file_name();
        let Some(n) = n.to_str() else { continue };
        let dead = n == legacy_u
            || n == legacy_p
            || n.strip_prefix(&prefix_u)
                .or_else(|| n.strip_prefix(&prefix_p))
                .and_then(parse_pid_prefix)
                .is_some_and(|pid| !pid_alive(pid));
        if dead && entry.file_type().is_ok_and(|ft| ft.is_dir() && !ft.is_symlink()) {
            std::fs::remove_dir_all(entry.path()).ok();
        }
    }
}

const INSTALLED_RECEIPT: &str = "installed-bundle.json";
const STAGED_RECEIPT: &str = "staged-bundle.json";

#[derive(Deserialize, Serialize)]
pub(super) struct InstalledBundle {
    pub(super) version: String,
    pub(super) sha256: String,
    pub(super) dev: u64,
    pub(super) ino: u64,
}

#[derive(Deserialize, Serialize)]
pub(super) struct StagedBundle {
    pub(super) version: String,
    pub(super) sha256: String,
    pub(super) dir: String,
    pub(super) exe_dev: u64,
    pub(super) exe_ino: u64,
}

pub(super) fn file_id(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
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

pub(super) fn write_staged_receipt(updates: &Path, dir_name: &str, exe: &Path, version: &str, sha256: &str) -> Result<(), String> {
    let (exe_dev, exe_ino) = file_id(exe).ok_or_else(|| format!("could not inspect staged executable {}", exe.display()))?;
    let json = serde_json::to_vec(&StagedBundle {
        version: version.to_owned(),
        sha256: sha256.to_owned(),
        dir: dir_name.to_owned(),
        exe_dev,
        exe_ino,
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