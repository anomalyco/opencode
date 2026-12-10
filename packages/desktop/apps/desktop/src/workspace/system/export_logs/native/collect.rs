//! The log files an export includes: regular files changed in the last day, by archive name.

use std::path::{Path, PathBuf};

pub(super) struct Entry {
    pub(super) name: String,
    pub(super) path: PathBuf,
}

/// Every regular file under `dir` changed in the last day, named `<prefix>/<path in dir>`.
/// Skips symlinks, heap snapshots, and lock sentinels (e.g. historical `perf/.perf.lock`
/// files or active Windows mandatory locks that fail reads with `ERROR_LOCK_VIOLATION`).
pub(super) fn collect(dir: &Path, prefix: &str, cutoff: i64, out: &mut Vec<Entry>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            let file_name = e.file_name();
            let name = [prefix, "/", &*file_name.to_string_lossy()].concat();
            collect(&e.path(), &name, cutoff, out);
            continue;
        }
        if !ft.is_file() {
            continue;
        }
        let file_name = e.file_name();
        let file_name = file_name.to_string_lossy();
        if should_skip(&file_name) {
            continue;
        }
        let Ok(meta) = e.metadata() else { continue };
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as i64);
        if modified < cutoff {
            continue;
        }
        out.push(Entry { name: [prefix, "/", &*file_name].concat(), path: e.path() });
    }
}

pub(super) fn collect_named(dir: &Path, prefix: &str, names: &[&str], cutoff: i64, out: &mut Vec<Entry>) {
    for &file_name in names {
        let path = dir.join(file_name);
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as i64);
        if modified < cutoff {
            continue;
        }
        out.push(Entry { name: [prefix, "/", file_name].concat(), path });
    }
}

fn should_skip(file_name: &str) -> bool {
    file_name.ends_with(".heapsnapshot") || file_name.ends_with(".lock")
}