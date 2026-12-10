//! Housekeeping beside the update flow: sweeping dead stages and swap leftovers, and the
//! `installed-bundle.json` receipt that survives a post-close `apply`.

use std::os::unix::fs::MetadataExt as _;
use std::process::Command;
use std::path::Path;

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

pub(super) fn sweep_old_stages(root: &Path) {
    if !is_real_dir(root) { return; }
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(rest) = name.to_str().and_then(|n| n.strip_prefix("stage-")) else { continue };
        if entry.file_type().is_ok_and(|ft| ft.is_dir() && !ft.is_symlink())
            && !parse_pid_prefix(rest).is_some_and(pid_alive)
        {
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

#[derive(Deserialize, Serialize)]
pub(super) struct InstalledBundle {
    pub(super) version: String,
    pub(super) sha256: String,
    pub(super) dev: u64,
    pub(super) ino: u64,
}

pub(super) fn file_id(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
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
    if std::fs::create_dir_all(updates).is_err() {
        return;
    }
    let tmp = updates.join(format!("installed-bundle.tmp-{}", std::process::id()));
    let Ok(json) = serde_json::to_vec(&InstalledBundle { version: version.to_owned(), sha256: sha256.to_owned(), dev, ino }) else { return };
    if std::fs::write(&tmp, json).is_ok() {
        std::fs::rename(&tmp, updates.join(INSTALLED_RECEIPT)).ok();
    } else {
        std::fs::remove_file(&tmp).ok();
    }
}
