//! Windows updater sibling cleanup and interrupted-swap recovery: sweeps superseded `.ready-*`
//! bundles, dead `.staging-*` / `.old-*` folders, legacy `.staged`, and exited helper/download
//! leftovers beside the install root using `win_install`'s conservative retention rules.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use win_install::{
    ReadySweepContext, clear_stage_receipt, is_superseded_version, read_stage_receipt,
    should_retire_legacy_staged, should_retire_ready, strip_prefix_ci,
};

use super::{EXE, bundle, dir_name, log, parse_pid_prefix, receipt};

/// ASCII case-insensitive `strip_suffix` safe on arbitrary UTF-8 names.
fn strip_suffix_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    let start = s.len().checked_sub(suffix.len())?;
    s.is_char_boundary(start)
        .then(|| s[start..].eq_ignore_ascii_case(suffix).then_some(&s[..start]))
        .flatten()
}

/// Resolves the active receipt-protected `(dir_name, version)` to preserve during a sweep,
/// checking the SQLite stage receipt first and falling back to the shared on-disk stage receipt.
fn active_receipt_keep(root: &Path, reference_version: &str, prune_superseded: bool) -> Option<(String, String)> {
    if let Some(st) = receipt::staged() {
        let path = st.staged_path(root);
        let matches = bundle::matches_id_for_version(&path, &st.bundle, &st.version);
        if !matches || (prune_superseded && is_superseded_version(&st.version, reference_version)) {
            receipt::clear_stage(root);
        } else if let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) {
            return Some((name, st.version));
        }
    }
    let disk = read_stage_receipt(root)?;
    if prune_superseded && is_superseded_version(&disk.version, reference_version) {
        clear_stage_receipt(root, Some(&disk.dir));
        return None;
    }
    Some((disk.dir, disk.version))
}

/// Clears what an earlier update or superseded stage left: previous version folders, unfinished
/// unpacks and downloads, helper links/copies, legacy `.staged`, and superseded `.ready-*` bundles.
pub(super) fn sweep(root: &Path, updates: &Path, running_version: &str, active_staged: Option<(&Path, &str)>) {
    let mut root_intact = root.join(EXE).is_file();
    if !root_intact && repair_interrupted(root) {
        root_intact = root.join(EXE).is_file();
    }
    let self_pid = std::process::id();
    let mut helper_running = false;
    let mut helpers: BTreeMap<u32, (Option<PathBuf>, Option<PathBuf>)> = BTreeMap::new();
    if let Ok(entries) = std::fs::read_dir(updates) {
        for e in entries.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.strip_prefix("download-").and_then(parse_pid_prefix).is_some_and(|pid| pid != self_pid && bundle::process_gone(pid)) {
                net_trust::sidecar::remove_dir_tree(&e.path());
            } else if let Some(rest) = strip_prefix_ci(&n, "opencode-update-helper-") {
                if let Some(pid) = strip_suffix_ci(rest, ".exe").and_then(|s| s.parse::<u32>().ok()).filter(|&p| p != 0) {
                    helpers.entry(pid).or_default().0 = Some(e.path());
                } else if let Some(pid) = strip_suffix_ci(rest, ".dll").and_then(|s| s.parse::<u32>().ok()).filter(|&p| p != 0) {
                    helpers.entry(pid).or_default().1 = Some(e.path());
                }
            }
        }
    }
    for (pid, (exe, dll)) in helpers {
        if pid != self_pid && !bundle::process_gone(pid) {
            helper_running = true;
            continue;
        }
        // Remove the helper `.exe` before its companion `.dll` so a newly launched helper (whose
        // `.exe` is already mapped before `LoadLibraryW` maps the `.dll`) fails the `.exe` unlink
        // first and never loses its `.dll` mid-startup.
        if let Some(exe) = exe
            && bundle::remove_file_safe(&exe).is_err()
        {
            helper_running = true;
            continue;
        }
        if let Some(dll) = dll
            && bundle::remove_file_safe(&dll).is_err()
        {
            helper_running = true;
        }
    }
    let name = dir_name(root);
    let keep_ready: Option<(String, String)> = active_staged
        .and_then(|(p, v)| Some((p.file_name()?.to_string_lossy().into_owned(), v.to_owned())))
        .or_else(|| active_receipt_keep(root, running_version, true));
    let ctx = ReadySweepContext {
        current_version: running_version,
        keep_ready: keep_ready.as_ref().map(|(n, v)| (n.as_str(), v.as_str())),
        self_pid,
    };
    if let Some(parent) = root.parent()
        && let Ok(entries) = std::fs::read_dir(parent)
    {
        let (old_prefix, staging_prefix, ready_prefix, legacy_staged) = (
            format!(".{name}.old-"),
            format!(".{name}.staging-"),
            format!(".{name}.ready-"),
            format!(".{name}.staged"),
        );
        let entries: Vec<(String, PathBuf)> = entries.flatten().map(|e| (e.file_name().to_string_lossy().into_owned(), e.path())).collect();
        let swap_in_progress = entries
            .iter()
            .any(|(n, _)| strip_prefix_ci(n, &old_prefix).and_then(|pid| pid.parse::<u32>().ok()).is_some_and(|pid| !bundle::process_gone(pid)));
        for (n, path) in &entries {
            let retire = (root_intact && strip_prefix_ci(n, &old_prefix).and_then(|p| p.parse::<u32>().ok()).is_some_and(bundle::process_gone))
                || strip_prefix_ci(n, &staging_prefix).and_then(parse_pid_prefix).is_some_and(|pid| pid != self_pid && bundle::process_gone(pid))
                || (root_intact
                    && !swap_in_progress
                    && !helper_running
                    && ((n.eq_ignore_ascii_case(&legacy_staged) && should_retire_legacy_staged(n, path, &ctx))
                        || strip_prefix_ci(n, &ready_prefix).is_some_and(|rest| should_retire_ready(n, path, rest, &ctx))));
            if retire {
                bundle::retire_retrying(path).ok();
            }
        }
    }
}

/// Post-swap helper cleanup: conservatively retires superseded `.ready-*`, dead `.staging-*`/`.old-*`,
/// and legacy `.staged` siblings once `installed_version` is live at `root`, while preserving any
/// active staged-update receipt path still on disk.
pub(crate) fn sweep_post_apply(root: &Path, applied_staged: &Path, installed_version: &str) -> usize {
    if !root.join(EXE).is_file() {
        return 0;
    }
    if let Some(applied_name) = applied_staged.file_name().and_then(|n| n.to_str()) {
        clear_stage_receipt(root, Some(applied_name));
    }
    let Some(parent) = root.parent() else { return 0 };
    let Ok(entries) = std::fs::read_dir(parent) else { return 0 };
    let name = dir_name(root);
    let self_pid = std::process::id();
    let keep_ready = active_receipt_keep(root, installed_version, false);
    let ctx = ReadySweepContext {
        current_version: installed_version,
        keep_ready: keep_ready.as_ref().map(|(n, v)| (n.as_str(), v.as_str())),
        self_pid,
    };
    let (old_prefix, staging_prefix, ready_prefix, legacy_staged) = (
        format!(".{name}.old-"),
        format!(".{name}.staging-"),
        format!(".{name}.ready-"),
        format!(".{name}.staged"),
    );
    let mut swept = 0usize;
    for e in entries.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        let path = e.path();
        let retire_it = if let Some(rest) = strip_prefix_ci(&n, &ready_prefix) {
            should_retire_ready(&n, &path, rest, &ctx)
        } else if let Some(pid) = strip_prefix_ci(&n, &staging_prefix).and_then(parse_pid_prefix) {
            bundle::process_gone(pid)
        } else if let Some(pid) = strip_prefix_ci(&n, &old_prefix).and_then(|p| p.parse::<u32>().ok()) {
            pid != self_pid && bundle::process_gone(pid)
        } else if n.eq_ignore_ascii_case(&legacy_staged) {
            should_retire_legacy_staged(&n, &path, &ctx)
        } else {
            false
        };
        if retire_it && bundle::retire_retrying(&path).is_ok() {
            swept += 1;
        }
    }
    swept
}

/// If a non-transacted helper was killed in the window after moving `root` to `.old-<pid>` and
/// before placing the verified stage, restore `root` from the verified stage (or `.old-<pid>`)
/// once that helper PID is gone, before any `.old-*` retirement can run.
pub(super) fn repair_interrupted(root: &Path) -> bool {
    if root.exists() {
        return false;
    }
    let Some(parent) = root.parent() else { return false };
    let name = dir_name(root);
    let Ok(entries) = std::fs::read_dir(parent) else { return false };
    let old_prefix = format!(".{name}.old-");
    let mut dead_old: Option<PathBuf> = None;
    for e in entries.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if let Some(pid) = strip_prefix_ci(&n, &old_prefix).and_then(|p| p.parse::<u32>().ok())
            && bundle::process_gone(pid)
        {
            let path = e.path();
            if path.join(EXE).is_file() {
                dead_old = Some(path);
                break;
            }
        }
    }
    let Some(old) = dead_old else { return false };
    if let Some(st) = receipt::staged() {
        let staged_dir = st.staged_path(root);
        if bundle::matches_id_for_version(&staged_dir, &st.bundle, &st.version) && std::fs::rename(&staged_dir, root).is_ok() {
            log(&format!("updater: completed interrupted swap of {} into {}", st.version, root.display()));
            return true;
        }
    }
    if std::fs::rename(&old, root).is_ok() {
        log(&format!("updater: restored {} from {}", root.display(), old.display()));
        return true;
    }
    false
}
