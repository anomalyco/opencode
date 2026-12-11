//! Pinned Linux directory-descriptor helpers for TOCTOU-safe AppImage verification, staging,
//! atomic replacement, and cleanup.
//!
//! Every filesystem operation inside the AppImage's parent directory runs relative to a held
//! `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` [`OwnedFd`] verified by `fstat(2)` against the
//! launch-time `(st_dev, st_ino)` inode, effective UID, and non-group/world-writable mode.

use std::ffi::{CStr, CString, OsStr};
use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat};
use rustix::io::{Errno, retry_on_intr};

/// Returns this process's effective user ID (`geteuid(2)`).
pub(super) fn effective_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// Converts a single directory entry name (no `/`, `.`, `..`, or interior NUL) into a `CString`.
pub(super) fn entry_name_cstring(name: &OsStr, label: &str) -> Result<CString, String> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes == b"." || bytes == b".." || bytes.contains(&b'/') {
        return Err(format!("{label} is not a single directory entry name"));
    }
    CString::new(bytes).map_err(|_| format!("{label} contains an interior NUL byte"))
}

/// Selected `fstatat(2)` metadata for an entry directly inside a [`VerifiedDir`].
#[derive(Clone, Copy, Debug)]
pub(super) struct EntryStat {
    pub(super) mode: u32,
    pub(super) uid: u32,
    pub(super) is_regular: bool,
}

fn verify_dir_stat(
    st: &Stat,
    path: &Path,
    expected_parent_id: (u64, u64),
    expected_uid: u32,
) -> Result<(), String> {
    if FileType::from_raw_mode(st.st_mode) != FileType::Directory {
        return Err(format!("{} is not a real directory", path.display()));
    }
    if (st.st_dev, st.st_ino) != expected_parent_id {
        return Err(format!("{} changed during AppImage verification", path.display()));
    }
    if st.st_uid != expected_uid {
        return Err(format!("{} is owned by another user", path.display()));
    }
    if st.st_mode & 0o022 != 0 {
        return Err(format!("{} is writable by group or others", path.display()));
    }
    Ok(())
}

/// An open directory descriptor pinned to a verified `(st_dev, st_ino)` directory inode.
pub(super) struct VerifiedDir {
    fd: OwnedFd,
}

impl VerifiedDir {
    /// Walks and verifies every ancestor up to `/`, opens `path` with
    /// `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`, and verifies via `fstat(2)` that the
    /// open descriptor matches `expected_parent_id`, is owned by `expected_uid`, and has no group
    /// or world write bits (`mode & 0o022 == 0`).
    pub(super) fn open_pinned(
        path: &Path,
        expected_parent_id: (u64, u64),
        expected_uid: u32,
    ) -> Result<Self, String> {
        let pre_id = super::appimage::check_parent_dir(path, expected_uid)?;
        if pre_id != expected_parent_id {
            return Err(format!("{} changed before opening directory handle", path.display()));
        }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = retry_on_intr(|| rustix::fs::open(path, flags, Mode::empty()))
            .map_err(|e| format!("cannot open {}: {}", path.display(), io::Error::from(e)))?;
        let dir = Self { fd };
        dir.verify_pinned(path, expected_parent_id, expected_uid)?;
        Ok(dir)
    }

    /// Re-verifies via `fstat(2)` that the held directory descriptor still matches
    /// `expected_parent_id`, `expected_uid`, and `mode & 0o022 == 0`.
    pub(super) fn verify_pinned(
        &self,
        path: &Path,
        expected_parent_id: (u64, u64),
        expected_uid: u32,
    ) -> Result<(), String> {
        let st = rustix::fs::fstat(&self.fd).map_err(|e| {
            format!("cannot inspect open {}: {}", path.display(), io::Error::from(e))
        })?;
        verify_dir_stat(&st, path, expected_parent_id, expected_uid)
    }

    /// Atomically creates a brand-new non-symlink file inside this directory via
    /// `openat(self.fd, name, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, mode)`.
    pub(super) fn create_new_file(&self, name: &CStr, mode: u32) -> io::Result<File> {
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = retry_on_intr(|| {
            rustix::fs::openat(&self.fd, name, flags, Mode::from_raw_mode(mode))
        })
        .map_err(io::Error::from)?;
        Ok(File::from(fd))
    }

    /// Inspects a direct child entry via `fstatat(self.fd, name, AT_SYMLINK_NOFOLLOW)`.
    pub(super) fn stat_entry(&self, name: &CStr) -> io::Result<EntryStat> {
        let st = rustix::fs::statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(io::Error::from)?;
        Ok(EntryStat {
            mode: st.st_mode,
            uid: st.st_uid,
            is_regular: FileType::from_raw_mode(st.st_mode) == FileType::RegularFile,
        })
    }

    /// Atomically renames `from` to `to` strictly within this held directory via `renameat(2)`.
    pub(super) fn rename_entry(&self, from: &CStr, to: &CStr) -> io::Result<()> {
        rustix::fs::renameat(&self.fd, from, &self.fd, to).map_err(io::Error::from)
    }

    /// Removes `name` strictly within this held directory via `unlinkat(self.fd, name, 0)`.
    pub(super) fn unlink_entry(&self, name: &CStr) -> io::Result<()> {
        rustix::fs::unlinkat(&self.fd, name, AtFlags::empty()).map_err(io::Error::from)
    }

    /// Flushes directory metadata to disk via `fsync(self.fd)`.
    ///
    /// Filesystems that do not support directory `fsync` return `EINVAL`, `EROFS`, or `EBADF`;
    /// those non-actionable errnos are ignored, while real I/O errors are returned.
    pub(super) fn sync(&self) -> io::Result<()> {
        match retry_on_intr(|| rustix::fs::fsync(&self.fd)) {
            Ok(()) | Err(Errno::INVAL | Errno::ROFS | Errno::BADF) => Ok(()),
            Err(err) => Err(io::Error::from(err)),
        }
    }
}
