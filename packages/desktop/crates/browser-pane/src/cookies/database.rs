//! Private SQLite database snapshot helper for reading live browser cookie databases without
//! acquiring locks or mutating the source browser's files (`profile/database.ts`), plus bounded
//! no-symlink file reading and the startup persistence disk probe (`profile/probe.ts`).

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

use super::ImportFailure;

const PREFIX: &str = "opencode-browser-import-";
/// Hard upper bound per copied SQLite cookie database or WAL/journal sidecar (128 MiB).
pub const MAX_COOKIE_DB_BYTES: u64 = 128 * 1024 * 1024;
static NEXT_SNAP_ID: AtomicU64 = AtomicU64::new(1);

/// Private scratch root where temporary SQLite copies live only for the duration of one read.
pub struct SnapshotScratch {
    pub directory: PathBuf,
}

/// Every copy this process has in use, whichever `SnapshotScratch` made it: a sweep by one reader
/// never removes another's.
static LIVE: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

fn live_insert(dir: &Path) {
    // Allocate the owned path before taking the mutex.
    let dir = dir.to_owned();
    let Ok(mut live) = LIVE.lock() else { return };
    live.get_or_insert_with(HashSet::new).insert(dir);
}

fn live_remove(dir: &Path) {
    let removed = LIVE.lock().ok().and_then(|mut live| live.as_mut()?.take(dir));
    // The guard is gone by now, so the removed path frees outside the mutex.
    drop(removed);
}

/// A copy whose maker left no claim (a build from before the claim) is swept only once it is this
/// old: its process may still be reading it.
const FOREIGN_SNAPSHOT_AGE: Duration = Duration::from_secs(600);

/// This process's claim on its copies: an OS lock on `opencode-browser-import-<pid>.lock` in the
/// scratch directory, taken before its first copy and held until the process ends, however it
/// ends (the system closes the handle). A sweep that can take another process's lock knows that
/// process is gone, and removes what it left at once.
static CLAIM: Mutex<Option<File>> = Mutex::new(None);

fn claim_path(scratch: &Path, pid: &str) -> PathBuf {
    scratch.join(format!("{PREFIX}{pid}.lock"))
}

fn claim(scratch: &SnapshotScratch) {
    let Ok(mut held) = CLAIM.lock() else { return };
    if held.is_some() {
        return;
    }
    let path = claim_path(&scratch.directory, &std::process::id().to_string());
    if let Ok(file) = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)
        && file.try_lock().is_ok()
    {
        *held = Some(file);
    }
}

/// Whether the process `pid` that named a copy has ended: its claim is there and nobody holds it.
/// A copy with no claim file says nothing (`FOREIGN_SNAPSHOT_AGE` decides).
fn maker_gone(scratch: &Path, pid: &str) -> bool {
    OpenOptions::new().read(true).write(true).open(claim_path(scratch, pid)).is_ok_and(|file| file.try_lock().is_ok())
}

impl SnapshotScratch {
    pub fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    /// Default scratch directory inside the app's own private state dir (never shared `/tmp`).
    pub fn default_dir() -> PathBuf {
        crate::profile::try_shared_profile_dir()
            .and_then(|p| p.parent().map(|d| d.join("import-scratch")))
            .unwrap_or_else(|| std::env::temp_dir().join("opencode-browser-import-scratch"))
    }
}

/// Maps an OS I/O error opening/copying another browser's cookie DB to `ImportFailure`.
pub fn io_failure(err: &io::Error) -> ImportFailure {
    if err.kind() == io::ErrorKind::PermissionDenied {
        return ImportFailure::Access;
    }
    #[cfg(windows)]
    {
        // ERROR_SHARING_VIOLATION (32) or ERROR_LOCK_VIOLATION (33): Chromium holds `Cookies`
        // open without sharing while running on Windows.
        if matches!(err.raw_os_error(), Some(32 | 33)) {
            return ImportFailure::Locked;
        }
    }
    #[cfg(unix)]
    {
        if matches!(err.raw_os_error(), Some(libc::EBUSY)) {
            return ImportFailure::Locked;
        }
        if matches!(err.raw_os_error(), Some(libc::EACCES | libc::EPERM)) {
            return ImportFailure::Access;
        }
    }
    ImportFailure::Read
}

/// Opens a regular, non-symlink file read-only (with `O_NOFOLLOW | O_NONBLOCK` on Unix and
/// `FILE_FLAG_OPEN_REPARSE_POINT` on Windows) and verifies the open handle's own metadata is a
/// regular non-symlink file within `max_bytes`.
fn open_regular_nofollow(path: &Path, max_bytes: u64) -> Result<(File, u64), ImportFailure> {
    #[cfg(not(any(unix, windows)))]
    {
        let lmeta = fs::symlink_metadata(path).map_err(|e| io_failure(&e))?;
        if lmeta.file_type().is_symlink() || !lmeta.is_file() || lmeta.len() > max_bytes {
            return Err(ImportFailure::Read);
        }
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT (0x0020_0000): opens the link itself rather than following.
        opts.custom_flags(0x0020_0000);
    }
    let file = match opts.open(path) {
        Ok(file) => file,
        #[cfg(windows)]
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            // Opening a directory without FILE_FLAG_BACKUP_SEMANTICS returns ERROR_ACCESS_DENIED;
            // classify non-files/symlinks as `ImportFailure::Read` rather than `Access`.
            if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink() || !m.is_file()) {
                return Err(ImportFailure::Read);
            }
            return Err(io_failure(&e));
        }
        Err(e) => return Err(io_failure(&e)),
    };
    let fmeta = file.metadata().map_err(|e| io_failure(&e))?;
    if fmeta.file_type().is_symlink() || !fmeta.is_file() || fmeta.len() > max_bytes {
        return Err(ImportFailure::Read);
    }
    Ok((file, fmeta.len()))
}

/// Reads a regular, non-symlink file into memory, capped strictly at `max_bytes` on the open handle.
pub fn read_regular_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, ImportFailure> {
    let (file, size) = open_regular_nofollow(path, max_bytes)?;
    let mut buf = Vec::with_capacity((size as usize).min(1024 * 1024));
    let limit = max_bytes.saturating_add(1);
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|e| io_failure(&e))?;
    if (buf.len() as u64) > max_bytes {
        return Err(ImportFailure::Read);
    }
    Ok(buf)
}

/// Copies a regular, non-symlink file into `dst` (created with mode `0o600` on Unix), capped at
/// `max_bytes` directly on the open read handle, returning the exact bytes written.
fn copy_regular_bounded(src: &Path, dst: &Path, max_bytes: u64) -> Result<u64, ImportFailure> {
    let (file, _) = open_regular_nofollow(src, max_bytes)?;
    let mut reader = file.take(max_bytes.saturating_add(1));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut writer = opts.open(dst).map_err(|e| io_failure(&e))?;
    let copied = io::copy(&mut reader, &mut writer).map_err(|e| io_failure(&e))?;
    if copied > max_bytes {
        return Err(ImportFailure::Read);
    }
    Ok(copied)
}

/// Copies `file` (and optional `-wal`, `-shm`, `-journal` sidecars) into a `0o700` private
/// subdirectory of `scratch`, runs `read(&conn)` on the copy, and deletes the copy unconditionally.
pub fn snapshot_database<T, F>(
    file: &Path,
    scratch: &SnapshotScratch,
    read: F,
) -> Result<T, ImportFailure>
where
    F: FnOnce(&Connection) -> Result<T, rusqlite::Error>,
{
    create_private_dir(&scratch.directory).map_err(|e| io_failure(&e))?;
    claim(scratch);
    sweep_snapshots(scratch);

    let seq = NEXT_SNAP_ID.fetch_add(1, Ordering::Relaxed);
    let dir = scratch
        .directory
        .join(format!("{PREFIX}{}-{seq}", std::process::id()));
    live_insert(&dir);
    let _guard = Cleanup(dir.clone());

    create_private_dir(&dir).map_err(|e| io_failure(&e))?;
    let base_name = file.file_name().ok_or(ImportFailure::Read)?;
    let copy = dir.join(base_name);
    copy_regular_bounded(file, &copy, MAX_COOKIE_DB_BYTES)?;

    for suffix in ["-wal", "-shm", "-journal"] {
        let mut src = file.as_os_str().to_os_string();
        src.push(suffix);
        let mut dst = copy.as_os_str().to_os_string();
        dst.push(suffix);
        copy_regular_bounded(&PathBuf::from(src), &PathBuf::from(dst), MAX_COOKIE_DB_BYTES).ok();
    }

    // Open read-write on our private copy so SQLite can replay any copied `-wal` frames cleanly.
    let conn = Connection::open_with_flags(&copy, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .or_else(|_| Connection::open_with_flags(&copy, OpenFlags::SQLITE_OPEN_READ_ONLY))
        .map_err(|_| ImportFailure::Read)?;
    let result = read(&conn).map_err(|_| ImportFailure::Read);
    drop(conn);
    result
}

/// Copies the regular, non-symlink files of `directory` (not its `LOCK`, not subdirectories) into
/// a `0o700` private subdirectory of `scratch`, at most `max_bytes` in all, runs `read` on the copy,
/// and deletes the copy unconditionally: a LevelDB folder read without touching the live one.
pub fn snapshot_directory<T>(
    directory: &Path,
    scratch: &SnapshotScratch,
    max_bytes: u64,
    read: impl FnOnce(&Path) -> Result<T, ImportFailure>,
) -> Result<T, ImportFailure> {
    create_private_dir(&scratch.directory).map_err(|e| io_failure(&e))?;
    claim(scratch);
    sweep_snapshots(scratch);
    let seq = NEXT_SNAP_ID.fetch_add(1, Ordering::Relaxed);
    let dir = scratch.directory.join(format!("{PREFIX}{}-{seq}", std::process::id()));
    live_insert(&dir);
    let _guard = Cleanup(dir.clone());
    create_private_dir(&dir).map_err(|e| io_failure(&e))?;
    let meta = fs::symlink_metadata(directory).map_err(|e| io_failure(&e))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(ImportFailure::Read);
    }
    // The folder is copied file by file while its owner may still write it: a log flushed and
    // deleted mid-copy leaves a copy that reads as empty, and the LevelDB reader does not notice a
    // missing log. So the folder's files and sizes are listed before and after each copy, and a
    // copy is read only when nothing changed in between; three changed copies fail.
    for _ in 0..3 {
        let before = listing(directory)?;
        let mut left = max_bytes;
        for (name, _) in &before {
            // A live log may grow while it is copied: each copy is held to what the budget has left.
            let copy = dir.join(name);
            let copied = copy_regular_bounded(&directory.join(name), &copy, left)?;
            left = left.saturating_sub(copied);
        }
        if listing(directory)? == before {
            return read(&dir);
        }
        for (name, _) in &before {
            fs::remove_file(dir.join(name)).ok();
        }
    }
    Err(ImportFailure::Read)
}

/// The regular files of `directory` other than `LOCK`, with their sizes, by name.
fn listing(directory: &Path) -> Result<Vec<(std::ffi::OsString, u64)>, ImportFailure> {
    let mut files: Vec<(std::ffi::OsString, u64)> = fs::read_dir(directory)
        .map_err(|e| io_failure(&e))?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            if name.eq_ignore_ascii_case("LOCK") || !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                return None;
            }
            Some((name, entry.metadata().map_or(0, |m| m.len())))
        })
        .collect();
    files.sort();
    Ok(files)
}

/// Sweeps the non-symlink copies no read uses, left behind by a process that ended during a read
/// (`profile/database.ts:62-86` `sweepSnapshots`): this process's own, those of a process whose
/// claim is free, and those with no claim once they are old. Then the claims of processes that
/// are gone. It touches nothing but entries of the copies' own name in `scratch`. The app runs it
/// once after its launch too, as Desktop does at its start (`profile/index.ts:102`).
pub fn sweep_snapshots(scratch: &SnapshotScratch) {
    let Ok(entries) = fs::read_dir(&scratch.directory) else {
        return;
    };
    let live: HashSet<PathBuf> = LIVE.lock().ok().and_then(|g| g.clone()).unwrap_or_default();
    let pid = std::process::id().to_string();
    let ours = format!("{PREFIX}{pid}-");
    let mut claims: Vec<(PathBuf, String)> = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else { continue };
        let Some(rest) = name.strip_prefix(PREFIX) else { continue };
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_file() {
            if let Some(maker) = rest.strip_suffix(".lock").filter(|maker| *maker != pid) {
                claims.push((entry.path(), maker.to_owned()));
            }
            continue;
        }
        if !ft.is_dir() {
            continue;
        }
        let path = entry.path();
        if live.contains(&path) {
            continue;
        }
        let ours_match = name.starts_with(&ours);
        let old = !ours_match
            && entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age >= FOREIGN_SNAPSHOT_AGE);
        let maker = rest.split('-').next().unwrap_or_default();
        if ours_match || old || maker_gone(&scratch.directory, maker) {
            remove_dir_retry(&path);
        }
    }
    for (path, maker) in claims {
        if maker_gone(&scratch.directory, &maker) {
            fs::remove_file(path).ok();
        }
    }
}

/// Removes a snapshot copy and forgets it once its read is over.
struct Cleanup(PathBuf);

impl Drop for Cleanup {
    fn drop(&mut self) {
        remove_dir_retry(&self.0);
        live_remove(&self.0);
    }
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).ok();
    }
    Ok(())
}

fn remove_dir_retry(dir: &Path) {
    if fs::remove_dir_all(dir).is_err() {
        std::thread::sleep(Duration::from_millis(200));
        fs::remove_dir_all(dir).ok();
    }
}
