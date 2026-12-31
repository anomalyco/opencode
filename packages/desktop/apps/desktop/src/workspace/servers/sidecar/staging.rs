//! Sibling-lockfile guards and stale-file cleanup for staged bundled CLI temporaries.
//!
//! Each in-flight stage creates and exclusively locks `.stage-tmp-<pid>-<seq>.lock` before
//! creating its sibling `.stage-tmp-<pid>-<seq>` data file, and keeps the lock open until after
//! `fs::rename` (or error removal). Keeping the lock on a sibling path lets the data file close
//! before `fs::rename` on Windows without opening a gap where concurrent cleanup could delete it
//! (including when `OpenProcess` cannot inspect a live peer's PID).

#![forbid(unsafe_code)]

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const STAGE_TMP_PREFIX: &str = ".stage-tmp-";
const STAGE_LOCK_SUFFIX: &str = ".lock";
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

static STAGE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct StageLock {
    path: PathBuf,
    file: Option<File>,
}

impl Drop for StageLock {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            remove_locked(file, &self.path);
        }
    }
}

/// Exclusively locked `.stage-tmp-<pid>-<seq>` staging file whose sibling `.lock` stays held
/// until after [`Self::publish`] finishes or drop removes the unpublished file.
pub(super) struct StageTemp {
    path: PathBuf,
    published: bool,
    _lock: StageLock,
}

impl StageTemp {
    /// Creates a unique `.stage-tmp-<pid>-<seq>` file only after creating and exclusively locking
    /// its sibling `.lock` file.
    pub(super) fn create(cli_root: &Path) -> Result<(Self, File), String> {
        let pid = std::process::id();
        loop {
            let seq = STAGE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let name = format!("{STAGE_TMP_PREFIX}{pid}-{seq}");
            let lock_path = cli_root.join(format!("{name}{STAGE_LOCK_SUFFIX}"));
            let Some(lock) = create_stage_lock(&lock_path)? else {
                continue;
            };
            let path = cli_root.join(&name);
            match File::create_new(&path) {
                Ok(out) => return Ok((Self { path, published: false, _lock: lock }, out)),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("Failed creating CLI stage temp file: {e}")),
            }
        }
    }

    /// Closes `out` and renames the staged file to `destination` while the sibling lock stays held.
    pub(super) fn publish(mut self, out: File, destination: &Path) -> io::Result<()> {
        drop(out);
        fs::rename(&self.path, destination)?;
        self.published = true;
        Ok(())
    }
}

impl Drop for StageTemp {
    fn drop(&mut self) {
        if !self.published {
            // Struct fields drop after `Drop::drop`, so `_lock` remains held while unlinking.
            fs::remove_file(&self.path).ok();
        }
    }
}

enum LockProbe {
    Locked(File),
    Busy,
    Missing,
}

fn open_lock_new(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // Deny all sharing so cleanup cannot open or delete the lockfile between creation and
        // `try_lock()`, or at any point before `StageTemp` releases it.
        opts.share_mode(0);
    }
    opts.open(path)
}

fn open_existing_regular(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        opts.share_mode(0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    opts.open(path)
}

fn is_regular_non_link(meta: &fs::Metadata) -> bool {
    let ft = meta.file_type();
    if !ft.is_file() || ft.is_symlink() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return false;
        }
    }
    true
}

fn is_missing(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(e) if e.kind() == ErrorKind::NotFound)
}

#[cfg(unix)]
fn same_path_inode(file: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let (Ok(fd_meta), Ok(path_meta)) = (file.metadata(), fs::symlink_metadata(path)) else {
        return false;
    };
    is_regular_non_link(&path_meta) && fd_meta.dev() == path_meta.dev() && fd_meta.ino() == path_meta.ino()
}

fn remove_locked(file: File, path: &Path) {
    #[cfg(not(windows))]
    {
        // Unlink while still holding the exclusive lock so a replacement lockfile is never removed.
        fs::remove_file(path).ok();
        drop(file);
    }
    #[cfg(windows)]
    {
        // Release the handle before unlinking so Windows does not reject `DeleteFileW`.
        drop(file);
        fs::remove_file(path).ok();
    }
}

/// Returns `Ok(Some(lock))` on exclusive acquisition, `Ok(None)` when another actor raced on
/// `lock_path`, or `Err` on unexpected I/O failure.
fn create_stage_lock(lock_path: &Path) -> Result<Option<StageLock>, String> {
    let file = match open_lock_new(lock_path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => return Ok(None),
        Err(e) => return Err(format!("Failed creating CLI stage lock file: {e}")),
    };
    let locked = file.try_lock();
    match locked {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(None),
        Err(e) => {
            #[cfg(unix)]
            if same_path_inode(&file, lock_path) {
                fs::remove_file(lock_path).ok();
            }
            #[cfg(windows)]
            {
                drop(file);
                fs::remove_file(lock_path).ok();
            }
            return Err(format!("Failed locking CLI stage temp file: {e}"));
        }
    }
    #[cfg(unix)]
    if !same_path_inode(&file, lock_path) {
        return Ok(None);
    }
    Ok(Some(StageLock { path: lock_path.to_path_buf(), file: Some(file) }))
}

fn try_lock_existing(path: &Path) -> LockProbe {
    let file = match open_existing_regular(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return LockProbe::Missing,
        Err(_) => return LockProbe::Busy,
    };
    if !file.metadata().is_ok_and(|meta| is_regular_non_link(&meta)) {
        return LockProbe::Busy;
    }
    if file.try_lock().is_err() {
        return LockProbe::Busy;
    }
    #[cfg(unix)]
    if !same_path_inode(&file, path) {
        return LockProbe::Busy;
    }
    LockProbe::Locked(file)
}

fn parse_stage_tmp_pid(stem: &str) -> Option<u32> {
    let (pid, seq) = stem.strip_prefix(STAGE_TMP_PREFIX)?.split_once('-')?;
    seq.parse::<u64>().ok()?;
    pid.parse::<u32>().ok()
}

fn is_dead_peer(pid: u32) -> bool {
    pid != std::process::id() && !super::process::is_alive(pid)
}

/// Removes a stale `.stage-tmp-<pid>-<seq>` file (and its sibling `.lock`) or an orphaned
/// `.stage-tmp-<pid>-<seq>.lock` file belonging to an exited process once exclusively locked.
pub(super) fn remove_stale_entry(root: &Path, target: &Path, name: &str) {
    if let Some(stem) = name.strip_suffix(STAGE_LOCK_SUFFIX) {
        let Some(pid) = parse_stage_tmp_pid(stem).filter(|&p| is_dead_peer(p)) else { return };
        let data_path = root.join(stem);
        if !is_missing(&data_path) {
            return;
        }
        let LockProbe::Locked(lock_file) = try_lock_existing(target) else { return };
        if is_missing(&data_path) && is_dead_peer(pid) {
            remove_locked(lock_file, target);
        }
        return;
    }

    let Some(pid) = parse_stage_tmp_pid(name).filter(|&p| is_dead_peer(p)) else { return };
    if !fs::symlink_metadata(target).is_ok_and(|meta| is_regular_non_link(&meta)) {
        return;
    }
    let lock_path = root.join(format!("{name}{STAGE_LOCK_SUFFIX}"));
    match try_lock_existing(&lock_path) {
        LockProbe::Locked(lock_file) => {
            if !is_dead_peer(pid) {
                return;
            }
            let removed = match fs::symlink_metadata(target) {
                Ok(meta) if is_regular_non_link(&meta) => match fs::remove_file(target) {
                    Ok(()) => true,
                    Err(e) => e.kind() == ErrorKind::NotFound,
                },
                Err(e) if e.kind() == ErrorKind::NotFound => true,
                _ => false,
            };
            if removed {
                remove_locked(lock_file, &lock_path);
            }
        }
        LockProbe::Busy => {}
        LockProbe::Missing => {
            // Legacy temp file created without a sibling `.lock`: claim a fresh sibling lock first
            // so a concurrent copier reusing `pid` cannot take this slot mid-cleanup.
            let Ok(Some(_lock)) = create_stage_lock(&lock_path) else { return };
            let LockProbe::Locked(tmp_file) = try_lock_existing(target) else { return };
            if is_dead_peer(pid) {
                remove_locked(tmp_file, target);
            }
        }
    }
}
