//! The storage's one descriptor on the database file outside SQLite, opened once and never
//! closed while the process runs.
//!
//! On macOS and Linux SQLite's locks are POSIX advisory locks, and a process loses every lock it
//! holds on a file the moment any of its descriptors on that file closes. SQLite takes care of
//! its own descriptors; one the storage opened and dropped while the writer's connection holds
//! the file (`locking_mode = EXCLUSIVE`) would silently hand the lock to any other process. So the
//! draft journal's mapping, its page reads and the reservation's sync all go through this one,
//! which is never closed (on Windows, where locks belong to a handle, it changes nothing).
//!
//! The boot record's read before the first frame (`boot_record::read_raw`) keeps its own short
//! handle: it closes before SQLite first opens the file, when no lock exists yet.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

static FILE: OnceLock<(PathBuf, File)> = OnceLock::new();
static INIT: Mutex<()> = Mutex::new(());

/// Stable identity of the database file for reopen validation: `(dev, ino)` on Unix, and a
/// zero-sized no-op token on platforms without POSIX advisory-lock inode semantics.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileId {
    dev: u64,
    ino: u64,
}

#[cfg(not(unix))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileId;

#[cfg(unix)]
impl FileId {
    fn from_metadata(meta: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt as _;
        Self { dev: meta.dev(), ino: meta.ino() }
    }
}

/// Returns the database's `(dev, ino)` on Unix, preferring the already-kept descriptor when
/// present and otherwise `stat`ing `path` without opening or closing a descriptor (which would
/// drop POSIX advisory locks).
#[cfg(unix)]
pub(crate) fn file_id(path: &Path) -> Option<FileId> {
    let meta = match FILE.get() {
        Some((_, file)) => file.metadata().ok()?,
        None => std::fs::metadata(path).ok()?,
    };
    Some(FileId::from_metadata(&meta))
}

#[cfg(not(unix))]
pub(crate) fn file_id(_path: &Path) -> Option<FileId> {
    Some(FileId)
}

/// Returns `true` when `path` still resolves to `expected` and, if this process already holds the
/// kept database descriptor, to the same underlying inode. Uses `stat` (`std::fs::metadata`) so no
/// extra descriptor is opened or closed (which would drop POSIX advisory locks).
#[cfg(unix)]
pub(crate) fn matches_path(path: &Path, expected: FileId) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    let on_disk = FileId::from_metadata(&meta);
    if on_disk != expected {
        return false;
    }
    FILE.get().is_none_or(|(_, file)| {
        file.metadata().is_ok_and(|kept| FileId::from_metadata(&kept) == on_disk)
    })
}

#[cfg(not(unix))]
pub(crate) fn matches_path(_path: &Path, _expected: FileId) -> bool {
    true
}

/// The descriptor on the database, opened (read and write) at `path` the first time it's asked
/// for. This process has one database: later calls get the same descriptor whatever spelling of
/// its path they have (SQLite reports it absolute).
pub(crate) fn get(path: &Path) -> io::Result<&'static File> {
    if let Some((_, file)) = FILE.get() {
        return Ok(file);
    }
    // Serialize the first open so two callers can never both open the database and drop the
    // losing descriptor (which would clear every POSIX advisory lock on the file).
    let _guard = INIT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, file)) = FILE.get() {
        return Ok(file);
    }
    let file = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
    FILE.set((path.to_path_buf(), file)).ok();
    FILE.get().map(|(_, f)| f).ok_or_else(|| io::Error::other("the database's descriptor"))
}
