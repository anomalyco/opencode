//! Symlink/reparse-point-safe filesystem cleanup, version retention, and stale partial/trash
//! sweepers shared by on-demand sidecar installers (`browser-pane` and `opencode-feature-office`).

use std::io::ErrorKind;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static TRASH_SEQ: AtomicU64 = AtomicU64::new(1);

fn meta_is_reparse_or_symlink(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        meta.file_type().is_symlink() || meta.file_attributes() & 0x0400 != 0
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

/// True when `path` itself is a symlink or (on Windows) any reparse point such as a junction.
pub fn is_reparse_or_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| meta_is_reparse_or_symlink(&m))
}

/// True when any path in `paths` is a symlink or Windows reparse point.
pub fn any_reparse_or_symlink(paths: &[&Path]) -> bool {
    paths.iter().any(|p| is_reparse_or_symlink(p))
}

/// True when `path` is a regular file and not a symlink or Windows reparse point.
pub fn is_plain_file(path: &Path) -> bool {
    !is_reparse_or_symlink(path) && path.is_file()
}

/// Whether an I/O write error indicates a full disk or exceeded quota.
pub fn is_storage_full(err: &std::io::Error) -> bool {
    // ERROR_HANDLE_DISK_FULL (39), ERROR_DISK_FULL (112); ENOSPC (28), EDQUOT (69 macOS / 122 Linux).
    #[cfg(windows)]
    let full = matches!(err.raw_os_error(), Some(39 | 112));
    #[cfg(target_os = "macos")]
    let full = matches!(err.raw_os_error(), Some(28 | 69));
    #[cfg(target_os = "linux")]
    let full = matches!(err.raw_os_error(), Some(28 | 122));
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    let full = false;
    full || err.kind() == ErrorKind::StorageFull
}

/// Lists direct child entries in `root` whose UTF-8 file name parses via `parse`.
pub fn scan_dir_versions<T>(root: &Path, parse: impl Fn(&str) -> Option<T>) -> Vec<T> {
    let Ok(entries) = std::fs::read_dir(root) else { return Vec::new() };
    entries.flatten().filter_map(|e| e.file_name().to_str().and_then(&parse)).collect()
}

/// Versions in `versions` superseded by `keep`: every version of `keep`'s revision older than
/// `keep`, plus every version from an older revision (`rev(v) < rev(keep)`). Retains `keep`,
/// anything newer in `keep`'s revision, and any newer revision (e.g. another release channel).
pub fn removable_versions<V: Copy + Ord>(versions: &[V], keep: V, rev: impl Fn(V) -> u32) -> Vec<V> {
    let keep_rev = rev(keep);
    versions.iter().copied().filter(|&v| { let r = rev(v); r < keep_rev || (r == keep_rev && v < keep) }).collect()
}

fn clear_readonly_bit(path: &Path, meta: &std::fs::Metadata) {
    let mut perms = meta.permissions();
    if perms.readonly() {
        perms.set_readonly(false);
        std::fs::set_permissions(path, perms).ok();
    }
}

fn clear_readonly_tree(root: &Path) {
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&dir) else { continue };
        if depth > 32 || meta_is_reparse_or_symlink(&meta) { continue; }
        clear_readonly_bit(&dir, &meta);
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(m) = std::fs::symlink_metadata(&path) else { continue };
            if meta_is_reparse_or_symlink(&m) { continue; }
            clear_readonly_bit(&path, &m);
            if m.is_dir() { stack.push((path, depth + 1)); }
        }
    }
}

/// Removes a directory tree without following symlinks or Windows junctions, clearing read-only
/// attributes and briefly retrying transient Windows sharing locks.
pub fn remove_dir_tree(dir: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(dir) else { return true };
    if meta_is_reparse_or_symlink(&meta) { return false; }
    if !meta.is_dir() {
        clear_readonly_bit(dir, &meta);
        return match std::fs::remove_file(dir) { Ok(()) => true, Err(e) => e.kind() == ErrorKind::NotFound };
    }
    match std::fs::remove_dir_all(dir) {
        Ok(()) => return true,
        Err(e) if e.kind() == ErrorKind::NotFound => return true,
        Err(_) => {}
    }
    clear_readonly_tree(dir);
    let tries = if cfg!(windows) { 3 } else { 1 };
    for attempt in 0..tries {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return true,
            Err(e) if e.kind() == ErrorKind::NotFound => return true,
            Err(_) if attempt + 1 < tries => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => return false,
        }
    }
    false
}

/// Moves `dir` aside to `root/.<name>.old-<pid>-<seq>` and deletes it. Windows refuses the rename
/// while files inside are open, leaving any running sidecar intact. Returns `true` once moved aside.
pub fn move_dir_to_trash(root: &Path, dir: &Path, name: &str) -> bool {
    let seq = TRASH_SEQ.fetch_add(1, Ordering::Relaxed);
    let trash = root.join(format!(".{name}.old-{}-{seq}", std::process::id()));
    if std::fs::rename(dir, &trash).is_ok() {
        remove_dir_tree(&trash);
        return true;
    }
    false
}

/// Removes `root/<name>` safely without following symlinks or Windows junctions.
pub fn discard_dir_to_trash(root: &Path, name: &str) {
    let dir = root.join(name);
    let Ok(meta) = std::fs::symlink_metadata(&dir) else { return };
    if meta_is_reparse_or_symlink(&meta) { return; }
    if !meta.is_dir() {
        clear_readonly_bit(&dir, &meta);
        std::fs::remove_file(&dir).ok();
        return;
    }
    move_dir_to_trash(root, &dir, name);
}

/// Removes dead `.<ver>.staging-<pid>-<seq>` and `.<ver>.old-<pid>[-<seq>]` folders under `root`
/// whose owning process has exited (retrying this process's own `.old-*` trash too). Never follows
/// symlinks or Windows junctions.
pub fn sweep_dead_staging_dirs(root: &Path, valid_ver: impl Fn(&str) -> bool, pid_alive: impl Fn(u32) -> bool) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    let self_pid = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let parsed = name.strip_prefix('.').and_then(|name| {
            let (ver, pid, is_old) = if let Some((ver, rest)) = name.split_once(".staging-") {
                let (pid, seq) = rest.split_once('-')?;
                seq.parse::<u64>().ok()?;
                (ver, pid, false)
            } else {
                let (ver, rest) = name.split_once(".old-")?;
                let pid = match rest.split_once('-') {
                    Some((pid, seq)) => { seq.parse::<u64>().ok()?; pid }
                    None => rest,
                };
                (ver, pid, true)
            };
            valid_ver(ver).then_some(())?;
            Some((pid.parse::<u32>().ok()?, is_old))
        });
        if parsed.is_some_and(|(pid, is_old)| if is_old { pid == self_pid || !pid_alive(pid) } else { pid != self_pid && !pid_alive(pid) }) {
            remove_dir_tree(&entry.path());
        }
    }
}

/// Removes stale partial downloads (`.<ver>-<16 hex>.part`) older than `max_age` under `root`.
/// Holds an exclusive file lock while unlinking so active downloads in other processes stay safe,
/// and never follows symlinks or Windows junctions.
pub fn sweep_stale_part_files(root: &Path, max_age: Duration, valid_ver: impl Fn(&str) -> bool) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let ours = name
            .to_str()
            .and_then(|name| name.strip_prefix('.')?.strip_suffix(".part")?.rsplit_once('-'))
            .is_some_and(|(ver, hash)| {
                valid_ver(ver) && hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit())
            });
        let path = entry.path();
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= max_age));
        if !ours || !stale || is_reparse_or_symlink(&path) {
            continue;
        }
        let Ok(file) = std::fs::OpenOptions::new().read(true).write(true).open(&path) else { continue };
        // Removed while the lock is held, so no download starts on it in between.
        if file.try_lock().is_ok() {
            std::fs::remove_file(&path).ok();
        }
    }
}
