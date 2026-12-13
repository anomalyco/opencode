//! Pinned Linux directory-descriptor helpers for TOCTOU-safe AppImage verification, staging,
//! atomic swap (`RENAME_EXCHANGE` / `linkat`+`renameat` / sibling `renameat`), and cleanup.
//!
//! Every filesystem operation inside the AppImage's parent directory or private `0700` staging
//! directory runs relative to a held `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` [`OwnedFd`] verified
//! by `fstat(2)` against the expected `(st_dev, st_ino)`, effective UID, and safe permissions.

use std::collections::VecDeque;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::{self, File};
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use rustix::fs::{Advice, AtFlags, FileType, Mode, OFlags, RenameFlags, Stat, StatVfsMountFlags};
use rustix::io::{Errno, retry_on_intr};

const MAX_SYMLINK_HOPS: usize = 16;

/// Returns this process's effective user ID (`geteuid(2)`).
pub fn effective_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// Returns this process's effective group ID (`getegid(2)`).
pub fn effective_gid() -> u32 {
    rustix::process::getegid().as_raw()
}

/// Cached check confirming whether `(euid, egid)` is a true User Private Group (UPG):
/// - non-root (`uid != 0 && gid != 0`),
/// - `/etc/passwd` lists exactly one user with primary GID `gid` (and that user has `uid`), and
/// - `/etc/group` contains an entry for `gid` with zero foreign members.
///
/// Fail-closed: any missing/unreadable file or foreign member returns `false`.
pub fn is_current_egid_upg() -> bool {
    static CACHED: OnceLock<(u32, u32, bool)> = OnceLock::new();
    let uid = effective_uid();
    let gid = effective_gid();
    let &(c_uid, c_gid, c_upg) = CACHED.get_or_init(|| (uid, gid, compute_is_upg(uid, gid)));
    if c_uid == uid && c_gid == gid {
        c_upg
    } else {
        compute_is_upg(uid, gid)
    }
}

fn compute_is_upg(uid: u32, gid: u32) -> bool {
    if uid == 0 || gid == 0 {
        return false;
    }
    let Ok(passwd) = fs::read_to_string("/etc/passwd") else { return false };
    let mut my_user: Option<String> = None;
    let mut primary_gid_count: usize = 0;
    for line in passwd.lines() {
        let mut fields = line.split(':');
        let (Some(name), Some(_), Some(u_str), Some(g_str)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let (Ok(u), Ok(g)) = (u_str.parse::<u32>(), g_str.parse::<u32>()) else {
            continue;
        };
        if u == uid {
            if my_user.is_some() {
                return false;
            }
            my_user = Some(name.to_owned());
        }
        if g == gid {
            if u != uid {
                return false;
            }
            primary_gid_count += 1;
        }
    }
    let Some(my_name) = my_user else { return false };
    if primary_gid_count != 1 {
        return false;
    }

    let Ok(group) = fs::read_to_string("/etc/group") else { return false };
    let mut found_group = false;
    for line in group.lines() {
        let mut fields = line.split(':');
        let (Some(_gname), Some(_), Some(g_str), Some(members)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let Ok(g) = g_str.parse::<u32>() else { continue };
        if g != gid {
            continue;
        }
        found_group = true;
        for member in members.split(',').filter(|m| !m.is_empty()) {
            if member != my_name {
                return false;
            }
        }
    }
    found_group
}

/// Returns `true` when `mode` permits safe ownership-bound writes: world-write (`0o002`) is always
/// forbidden; group-write (`0o020`) is allowed ONLY when the directory is owned by `(expected_uid,
/// effective_gid())` and that GID is a verified User Private Group with zero foreign members.
pub(super) fn has_disallowed_write_bits(mode: u32, dir_uid: u32, dir_gid: u32, expected_uid: u32) -> bool {
    if mode & 0o002 != 0 {
        return true;
    }
    if mode & 0o020 != 0 {
        return !(dir_uid == expected_uid && dir_gid == effective_gid() && is_current_egid_upg());
    }
    false
}

/// Converts a single directory entry name (no `/`, `.`, `..`, or interior NUL) into a `CString`.
pub fn entry_name_cstring(name: &OsStr, label: &str) -> Result<CString, String> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes == b"." || bytes == b".." || bytes.contains(&b'/') {
        return Err(format!("{label} is not a single directory entry name"));
    }
    CString::new(bytes).map_err(|_| format!("{label} contains an interior NUL byte"))
}

/// Selected `fstatat(2)` metadata for an entry directly inside a [`VerifiedDir`].
#[derive(Clone, Copy, Debug)]
pub struct EntryStat {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub ctime_nsec: i64,
    pub mode: u32,
    pub uid: u32,
    pub is_regular: bool,
    pub is_dir: bool,
}

fn stat_ctime_nsec(st: &Stat) -> i64 {
    (st.st_ctime as i64)
        .saturating_mul(1_000_000_000)
        .saturating_add(st.st_ctime_nsec as i64)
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
        return Err(format!("{} changed during verification", path.display()));
    }
    if st.st_uid != expected_uid {
        return Err(format!("{} is owned by another user", path.display()));
    }
    if has_disallowed_write_bits(st.st_mode, st.st_uid, st.st_gid, expected_uid) {
        return Err(format!("{} is writable by group or others", path.display()));
    }
    Ok(())
}

enum PathStep {
    Root,
    Parent,
    Normal(OsString),
}

fn path_steps(path: &Path) -> Result<Vec<PathStep>, String> {
    let mut steps = Vec::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => steps.push(PathStep::Root),
            Component::CurDir => {}
            Component::ParentDir => steps.push(PathStep::Parent),
            Component::Normal(seg) => steps.push(PathStep::Normal(seg.to_os_string())),
            Component::Prefix(_) => {
                return Err(format!("unsupported path prefix in {}", path.display()));
            }
        }
    }
    Ok(steps)
}

fn check_ancestor_meta(path: &Path, meta: &fs::Metadata, expected_uid: u32) -> Result<(), String> {
    if !meta.file_type().is_dir() {
        return Err(format!("ancestor {} is not a directory", path.display()));
    }
    let mode = meta.mode();
    if mode & 0o1000 == 0 && has_disallowed_write_bits(mode, meta.uid(), meta.gid(), expected_uid) {
        return Err(format!(
            "ancestor {} is writable by group or others without sticky bit",
            path.display()
        ));
    }
    if meta.uid() != 0 && meta.uid() != expected_uid {
        return Err(format!("ancestor {} is owned by another user", path.display()));
    }
    Ok(())
}

fn check_parent_meta(
    parent: &Path,
    meta: &fs::Metadata,
    expected_uid: u32,
) -> Result<(u64, u64), String> {
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(format!("{} is not a real directory", parent.display()));
    }
    if meta.uid() != expected_uid {
        return Err(format!("{} is owned by another user", parent.display()));
    }
    if has_disallowed_write_bits(meta.mode(), meta.uid(), meta.gid(), expected_uid) {
        return Err(format!("{} is writable by group or others", parent.display()));
    }
    Ok((meta.dev(), meta.ino()))
}

/// Walks every ancestor from `parent` up to `/` via `symlink_metadata`, enforcing safe ownership
/// and write bits (allowing `0775` only for a verified User Private Group). Returns `parent`'s
/// `(st_dev, st_ino)` so callers can pin the exact same directory descriptor.
pub fn check_parent_dir(parent: &Path, expected_uid: u32) -> Result<(u64, u64), String> {
    if !parent.is_absolute() || parent.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!("{} is not a normalized absolute directory", parent.display()));
    }
    let root = Path::new("/");
    let root_meta = fs::symlink_metadata(root).map_err(|e| format!("cannot inspect /: {e}"))?;
    if parent == root {
        return check_parent_meta(root, &root_meta, expected_uid);
    }
    if root_meta.file_type().is_symlink() {
        return Err("/ is a symlink".into());
    }
    check_ancestor_meta(root, &root_meta, expected_uid)?;

    let mut queue: VecDeque<PathStep> = path_steps(parent)?.into();
    if matches!(queue.front(), Some(PathStep::Root)) {
        queue.pop_front();
    }
    if queue.is_empty() {
        return check_parent_meta(root, &root_meta, expected_uid);
    }

    let mut cur = PathBuf::from("/");
    let mut hops: usize = 0;

    while let Some(step) = queue.pop_front() {
        match step {
            PathStep::Root => {
                cur = PathBuf::from("/");
                let meta =
                    fs::symlink_metadata(&cur).map_err(|e| format!("cannot inspect /: {e}"))?;
                if meta.file_type().is_symlink() {
                    return Err("/ is a symlink".into());
                }
                check_ancestor_meta(&cur, &meta, expected_uid)?;
            }
            PathStep::Parent => {
                cur.pop();
            }
            PathStep::Normal(seg) => {
                let next = cur.join(&seg);
                let meta = fs::symlink_metadata(&next)
                    .map_err(|e| format!("cannot inspect {}: {e}", next.display()))?;
                if queue.is_empty() {
                    let resolved_id = check_parent_meta(&next, &meta, expected_uid)?;
                    if hops > 0 {
                        let direct_meta = fs::symlink_metadata(parent)
                            .map_err(|e| format!("cannot inspect {}: {e}", parent.display()))?;
                        if direct_meta.file_type().is_symlink()
                            || (direct_meta.dev(), direct_meta.ino()) != resolved_id
                        {
                            return Err(format!("{} changed during verification", parent.display()));
                        }
                    }
                    return Ok(resolved_id);
                }
                if meta.file_type().is_symlink() {
                    if meta.uid() != 0 && meta.uid() != expected_uid {
                        return Err(format!(
                            "ancestor symlink {} is owned by another user",
                            next.display()
                        ));
                    }
                    hops += 1;
                    if hops > MAX_SYMLINK_HOPS {
                        return Err(format!(
                            "too many symlinks resolving ancestors of {}",
                            parent.display()
                        ));
                    }
                    let target = fs::read_link(&next).map_err(|e| {
                        format!("cannot read ancestor symlink {}: {e}", next.display())
                    })?;
                    for tstep in path_steps(&target)?.into_iter().rev() {
                        queue.push_front(tstep);
                    }
                    continue;
                }
                check_ancestor_meta(&next, &meta, expected_uid)?;
                cur = next;
            }
        }
    }

    Err(format!("{} did not resolve to a directory", parent.display()))
}

/// Returns `true` if `path` resides on a filesystem mounted with `ST_NOEXEC`.
pub fn path_is_noexec(path: &Path) -> bool {
    rustix::fs::statvfs(path)
        .map(|st| st.f_flag.contains(StatVfsMountFlags::NOEXEC))
        .unwrap_or(false)
}

/// Best-effort `POSIX_FADV_WILLNEED` page-cache hint on an open file descriptor.
pub fn fadvise_willneed(file: &File, offset: u64, len: u64) {
    rustix::fs::fadvise(file, offset, len, Advice::WillNeed).ok();
}

/// An open directory descriptor pinned to a verified `(st_dev, st_ino)` directory inode.
pub struct VerifiedDir {
    fd: OwnedFd,
}

impl VerifiedDir {
    /// Walks ancestors, opens `path` with `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`, and
    /// confirms `fstat(2)` matches `expected_parent_id`, `expected_uid`, and safe write bits.
    pub fn open_pinned(
        path: &Path,
        expected_parent_id: (u64, u64),
        expected_uid: u32,
    ) -> Result<Self, String> {
        let pre_id = check_parent_dir(path, expected_uid)?;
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

    /// Opens a private `0700` directory with `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`
    /// and confirms via `fstat(2)` that it is owned by `expected_uid` with strict `0700` mode.
    pub fn open_private_0700(path: &Path, expected_uid: u32) -> Result<Self, String> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = retry_on_intr(|| rustix::fs::open(path, flags, Mode::empty()))
            .map_err(|e| format!("cannot open {}: {}", path.display(), io::Error::from(e)))?;
        let st = rustix::fs::fstat(&fd)
            .map_err(|e| format!("cannot inspect {}: {}", path.display(), io::Error::from(e)))?;
        if FileType::from_raw_mode(st.st_mode) != FileType::Directory {
            return Err(format!("{} is not a real directory", path.display()));
        }
        if st.st_uid != expected_uid {
            return Err(format!("{} is owned by another user", path.display()));
        }
        if (st.st_mode & 0o777) != 0o700 {
            return Err(format!("{} does not have strict 0700 permissions", path.display()));
        }
        Ok(Self { fd })
    }

    /// Creates (if missing) and opens a strict `0700` user-owned subdirectory strictly relative
    /// to this pinned `VerifiedDir` (`mkdirat` + `openat(O_NOFOLLOW | O_DIRECTORY)` + `fchmod`).
    pub fn ensure_private_subdir(&self, name: &CStr, expected_uid: u32) -> Result<Self, String> {
        match rustix::fs::mkdirat(&self.fd, name, Mode::from_raw_mode(0o700)) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(e) => return Err(format!("cannot create private subdir: {}", io::Error::from(e))),
        }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = retry_on_intr(|| rustix::fs::openat(&self.fd, name, flags, Mode::empty()))
            .map_err(|e| format!("cannot open private subdir: {}", io::Error::from(e)))?;
        let st = rustix::fs::fstat(&fd)
            .map_err(|e| format!("cannot stat private subdir: {}", io::Error::from(e)))?;
        if FileType::from_raw_mode(st.st_mode) != FileType::Directory {
            return Err("private subdir is not a real directory".into());
        }
        if st.st_uid != expected_uid {
            return Err("private subdir is owned by another user".into());
        }
        if (st.st_mode & 0o777) != 0o700 {
            rustix::fs::fchmod(&fd, Mode::from_raw_mode(0o700))
                .map_err(|e| format!("cannot set 0700 on private subdir: {}", io::Error::from(e)))?;
        }
        Ok(Self { fd })
    }

    /// Opens a direct non-symlink child directory via `openat(O_DIRECTORY | O_NOFOLLOW)` and
    /// confirms ownership by `expected_uid` and safe write bits (0700 / 0755 / 0775 UPG).
    pub fn open_subdir(&self, name: &CStr, expected_uid: u32) -> Result<Self, String> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = retry_on_intr(|| rustix::fs::openat(&self.fd, name, flags, Mode::empty()))
            .map_err(|e| format!("cannot open subdirectory {}: {}", name.to_string_lossy(), io::Error::from(e)))?;
        let st = rustix::fs::fstat(&fd)
            .map_err(|e| format!("cannot stat subdirectory {}: {}", name.to_string_lossy(), io::Error::from(e)))?;
        if FileType::from_raw_mode(st.st_mode) != FileType::Directory {
            return Err(format!("{} is not a real directory", name.to_string_lossy()));
        }
        if st.st_uid != expected_uid {
            return Err(format!("{} is owned by another user", name.to_string_lossy()));
        }
        if has_disallowed_write_bits(st.st_mode, st.st_uid, st.st_gid, expected_uid) {
            return Err(format!("{} is writable by group or others", name.to_string_lossy()));
        }
        Ok(Self { fd })
    }

    /// Re-verifies via `fstat(2)` that this held descriptor still matches `expected_parent_id`.
    pub fn verify_pinned(
        &self,
        path: &Path,
        expected_parent_id: (u64, u64),
        expected_uid: u32,
    ) -> Result<(), String> {
        let st = rustix::fs::fstat(&self.fd)
            .map_err(|e| format!("cannot inspect open {}: {}", path.display(), io::Error::from(e)))?;
        verify_dir_stat(&st, path, expected_parent_id, expected_uid)
    }

    /// Returns `true` if this directory's filesystem is mounted with `ST_NOEXEC`.
    pub fn is_noexec(&self) -> bool {
        rustix::fs::fstatvfs(&self.fd)
            .map(|st| st.f_flag.contains(StatVfsMountFlags::NOEXEC))
            .unwrap_or(false)
    }

    /// Atomically creates a brand-new non-symlink file inside this directory via
    /// `openat(self.fd, name, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, mode)`.
    pub fn create_new_file(&self, name: &CStr, mode: u32) -> io::Result<File> {
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = retry_on_intr(|| {
            rustix::fs::openat(&self.fd, name, flags, Mode::from_raw_mode(mode))
        })
        .map_err(io::Error::from)?;
        Ok(File::from(fd))
    }

    /// Opens an existing regular (non-symlink) file strictly inside this directory read-only
    /// (`O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC`, then confirms `S_IFREG` via `fstat`).
    pub fn open_regular_ro(&self, name: &CStr) -> io::Result<File> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let fd = retry_on_intr(|| rustix::fs::openat(&self.fd, name, flags, Mode::empty()))
            .map_err(io::Error::from)?;
        let st = rustix::fs::fstat(&fd).map_err(io::Error::from)?;
        if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "entry is not a regular file"));
        }
        Ok(File::from(fd))
    }

    /// Inspects a direct child entry via `fstatat(self.fd, name, AT_SYMLINK_NOFOLLOW)`.
    pub fn stat_entry(&self, name: &CStr) -> io::Result<EntryStat> {
        let st = rustix::fs::statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(io::Error::from)?;
        let ft = FileType::from_raw_mode(st.st_mode);
        Ok(EntryStat {
            dev: st.st_dev,
            ino: st.st_ino,
            size: st.st_size.max(0) as u64,
            ctime_nsec: stat_ctime_nsec(&st),
            mode: st.st_mode,
            uid: st.st_uid,
            is_regular: ft == FileType::RegularFile,
            is_dir: ft == FileType::Directory,
        })
    }

    /// Atomically exchanges `self/self_name` and `other/other_name` via `renameat2(RENAME_EXCHANGE)`.
    pub fn exchange_with(
        &self,
        self_name: &CStr,
        other: &VerifiedDir,
        other_name: &CStr,
    ) -> io::Result<()> {
        rustix::fs::renameat_with(&self.fd, self_name, &other.fd, other_name, RenameFlags::EXCHANGE)
            .map_err(io::Error::from)
    }

    /// Atomically renames `self/self_name` to `other/other_name` via `renameat(2)`.
    pub fn rename_to(
        &self,
        self_name: &CStr,
        other: &VerifiedDir,
        other_name: &CStr,
    ) -> io::Result<()> {
        rustix::fs::renameat(&self.fd, self_name, &other.fd, other_name).map_err(io::Error::from)
    }

    /// Creates a hard link from `self/self_name` to `other/other_name` via `linkat(2)`.
    pub fn link_to(
        &self,
        self_name: &CStr,
        other: &VerifiedDir,
        other_name: &CStr,
    ) -> io::Result<()> {
        rustix::fs::linkat(&self.fd, self_name, &other.fd, other_name, AtFlags::empty())
            .map_err(io::Error::from)
    }

    /// Atomically renames `from` to `to` strictly within this held directory via `renameat(2)`.
    pub fn rename_entry(&self, from: &CStr, to: &CStr) -> io::Result<()> {
        rustix::fs::renameat(&self.fd, from, &self.fd, to).map_err(io::Error::from)
    }

    /// Removes `name` strictly within this held directory via `unlinkat(self.fd, name, 0)`.
    pub fn unlink_entry(&self, name: &CStr) -> io::Result<()> {
        rustix::fs::unlinkat(&self.fd, name, AtFlags::empty()).map_err(io::Error::from)
    }

    /// Flushes directory metadata to disk via `fsync(self.fd)`.
    pub fn sync(&self) -> io::Result<()> {
        match retry_on_intr(|| rustix::fs::fsync(&self.fd)) {
            Ok(()) | Err(Errno::INVAL | Errno::ROFS | Errno::BADF) => Ok(()),
            Err(err) => Err(io::Error::from(err)),
        }
    }
}