#![allow(unsafe_code)]

use std::ffi::CString;

use super::unix_mounts::{
    check_child_mount_crossing, check_child_mount_pre_probe, is_local_media_mount,
};
use super::{LocalPathError, VerifiedLocalPath};
use crate::local_path::{is_unix_autofs_path, safe_local_reveal_path};

const MAX_ROOT_ALIAS_HOPS: u8 = 8;
const MAX_SYMLINK_HOPS: u8 = 40;

#[cfg(target_os = "linux")]
const MEDIA_STAT_AT_FLAGS: libc::c_int = libc::AT_SYMLINK_NOFOLLOW | libc::AT_NO_AUTOMOUNT;
#[cfg(not(target_os = "linux"))]
const MEDIA_STAT_AT_FLAGS: libc::c_int = libc::AT_SYMLINK_NOFOLLOW;

pub(super) struct OwnedFd(i32);
impl Drop for OwnedFd {
    fn drop(&mut self) {
        if self.0 >= 0 {
            // SAFETY: `self.0` is a valid owned file descriptor.
            unsafe { libc::close(self.0) };
        }
    }
}

pub fn fstat_of(fd: i32) -> Option<libc::stat> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `st` is valid writable memory for `fstat`.
    let rc = unsafe { libc::fstat(fd, st.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: `fstat` succeeded and initialized `st`.
    Some(unsafe { st.assume_init() })
}

#[cfg(target_os = "macos")]
pub fn final_path_of(fd: i32) -> Option<String> {
    let mut buf = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: `fd` is an open file descriptor and `buf` has length `PATH_MAX` as required by `F_GETPATH`.
    let rc = unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0)?;
    let s = std::str::from_utf8(&buf[..end]).ok()?;
    s.starts_with('/').then(|| s.to_owned())
}

#[cfg(target_os = "linux")]
pub fn final_path_of(fd: i32) -> Option<String> {
    let path = std::fs::read_link(format!("/proc/self/fd/{fd}")).ok()?;
    let s = path.into_os_string().into_string().ok()?;
    if !s.starts_with('/') || s.ends_with(" (deleted)") {
        return None;
    }
    Some(s)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn final_path_of(_fd: i32) -> Option<String> {
    None
}

fn is_local_mount(fd: i32) -> bool {
    let mut stfs = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: `stfs` is valid writable memory for `fstatfs`.
    if unsafe { libc::fstatfs(fd, stfs.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: `fstatfs` succeeded and initialized `stfs`.
    let stfs = unsafe { stfs.assume_init() };
    #[cfg(target_os = "macos")]
    {
        (stfs.f_flags & libc::MNT_LOCAL as u32) != 0
    }
    #[cfg(target_os = "linux")]
    {
        let magic = stfs.f_type as u64;
        !matches!(
            magic,
            0x6969 // NFS_SUPER_MAGIC
                | 0x517B // SMB_SUPER_MAGIC
                | 0xFE53_4D42 // SMB2_MAGIC_NUMBER
                | 0xFF53_4D42 // CIFS_MAGIC_NUMBER
                | 0x0187 // AUTOFS_SUPER_MAGIC
                | 0x564C // NCP_SUPER_MAGIC
                | 0x7375_7245 // CODA_SUPER_MAGIC
                | 0x5346_414F // AFS_SUPER_MAGIC
                | 0x0102_1997 // V9FS_MAGIC
                | 0x00C3_6400 // CEPH_SUPER_MAGIC
        )
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = stfs;
        true
    }
}

/// On macOS, `/tmp`, `/var`, and `/etc` are standard root symlinks to `/private/*`. Normalize
/// only those three OS root aliases before the strict `O_NOFOLLOW` walk so legitimate `/tmp`
/// paths work while every other symlink is refused.
fn normalize_unix_root(clean: &str) -> String {
    #[cfg(target_os = "macos")]
    {
        for alias in ["/tmp", "/var", "/etc"] {
            if clean == alias {
                return format!("/private{alias}");
            }
            if let Some(rest) = clean.strip_prefix(alias)
                && rest.starts_with('/')
            {
                return format!("/private{alias}{rest}");
            }
        }
    }
    clean.to_owned()
}

fn readlink_at(dir_fd: i32, c_seg: &CString) -> Option<String> {
    let mut buf = vec![0u8; 4096];
    // SAFETY: `dir_fd` is an open directory fd, `c_seg` is NUL-terminated, and `buf` is writable.
    let len = unsafe { libc::readlinkat(dir_fd, c_seg.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
    if len <= 0 || len as usize >= buf.len() {
        return None;
    }
    String::from_utf8(buf[..len as usize].to_vec()).ok()
}

fn join_unix_symlink(prefix_segs: &[&str], link_target: &str, rest: &[&str]) -> Option<String> {
    let mut stack: Vec<String> = if link_target.starts_with('/') {
        Vec::new()
    } else {
        prefix_segs.iter().map(|s| (*s).to_owned()).collect()
    };
    for seg in link_target.split('/').chain(rest.iter().copied()) {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            s => stack.push(s.to_owned()),
        }
    }
    let resolved = if stack.is_empty() { "/".to_owned() } else { format!("/{}", stack.join("/")) };
    if is_unix_autofs_path(&resolved) {
        return None;
    }
    safe_local_reveal_path(&resolved)
}

/// Resolves a local workspace root directory once up front: allows symlink aliases whose target
/// resolves to another verified `MNT_LOCAL` / non-network directory (such as macOS workspace
/// links or Fedora Silverblue `/home -> /var/home`), refusing autofs and network mounts BEFORE
/// traversing them. Uses kernel `F_GETPATH` (macOS) / `/proc/self/fd` (Linux) on the verified
/// open directory descriptor so canonical APFS casing is always returned.
fn walk_open(
    clean: &str,
    require_dir: bool,
    alias_hops: Option<u8>,
) -> Result<(VerifiedLocalPath, OwnedFd), LocalPathError> {
    if alias_hops.is_some_and(|h| h >= MAX_ROOT_ALIAS_HOPS) {
        return Err(LocalPathError::SymlinkOrReparse);
    }
    if is_unix_autofs_path(clean) {
        return Err(LocalPathError::NonLocalDrive);
    }
    let walked = normalize_unix_root(clean);
    let root_c = CString::new("/").map_err(|_| LocalPathError::UnsafePath)?;
    // SAFETY: constant NUL-terminated path "/".
    let root_fd = unsafe { libc::open(root_c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
    if root_fd < 0 {
        return Err(LocalPathError::UnsafePath);
    }
    let mut held = OwnedFd(root_fd);
    if !is_local_mount(held.0) {
        return Err(LocalPathError::NonLocalDrive);
    }
    let segs: Vec<&str> = walked.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    if segs.is_empty() {
        return Ok((VerifiedLocalPath { path: "/".into(), is_dir: true, is_file: false }, held));
    }
    for (idx, seg) in segs.iter().enumerate() {
        if *seg == ".." {
            return Err(LocalPathError::UnsafePath);
        }
        let c_seg = CString::new(*seg).map_err(|_| LocalPathError::UnsafePath)?;
        let is_last = idx + 1 == segs.len();
        let flags = libc::O_RDONLY
            | libc::O_NOFOLLOW
            | libc::O_CLOEXEC
            | if !is_last || require_dir { libc::O_DIRECTORY } else { libc::O_NONBLOCK };
        // SAFETY: `held.0` is an open directory fd and `c_seg` is a NUL-terminated component.
        let next = unsafe { libc::openat(held.0, c_seg.as_ptr(), flags) };
        if next < 0 {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if let Some(hops) = alias_hops
                && (err == libc::ELOOP || err == libc::ENOTDIR)
                && let Some(target) = readlink_at(held.0, &c_seg)
            {
                let next_clean = join_unix_symlink(&segs[..idx], &target, &segs[idx + 1..])
                    .ok_or(LocalPathError::NonLocalDrive)?;
                return walk_open(&next_clean, true, Some(hops + 1));
            }
            return Err(match err {
                libc::ENOENT => LocalPathError::NotFound,
                libc::ELOOP => LocalPathError::SymlinkOrReparse,
                _ => LocalPathError::UnsafePath,
            });
        }
        held = OwnedFd(next);
        if !is_local_mount(held.0) {
            return Err(LocalPathError::NonLocalDrive);
        }
        let st = fstat_of(held.0).ok_or(LocalPathError::UnsafePath)?;
        let kind = st.st_mode & libc::S_IFMT;
        if is_last {
            let is_dir = kind == libc::S_IFDIR;
            let is_file = kind == libc::S_IFREG;
            if (require_dir && !is_dir) || (!is_dir && !is_file) {
                return Err(LocalPathError::UnsafePath);
            }
            #[cfg(target_os = "macos")]
            let canonical = final_path_of(held.0).ok_or(LocalPathError::UnsafePath)?;
            #[cfg(not(target_os = "macos"))]
            let canonical = final_path_of(held.0).unwrap_or(walked);
            if alias_hops.is_some() && is_unix_autofs_path(&canonical) {
                return Err(LocalPathError::NonLocalDrive);
            }
            return Ok((VerifiedLocalPath { path: canonical, is_dir, is_file }, held));
        }
        if kind != libc::S_IFDIR {
            return Err(if alias_hops.is_some() {
                LocalPathError::UnsafePath
            } else {
                LocalPathError::NotFound
            });
        }
    }
    Err(LocalPathError::UnsafePath)
}

pub(super) fn resolve_root_open(clean: &str, hops: u8) -> Result<(VerifiedLocalPath, OwnedFd), LocalPathError> {
    walk_open(clean, true, Some(hops))
}

fn verify_path_open(clean: &str, require_dir: bool) -> Result<(VerifiedLocalPath, OwnedFd), LocalPathError> {
    walk_open(clean, require_dir, None)
}

pub(super) fn verify_path(clean: &str) -> Result<VerifiedLocalPath, LocalPathError> {
    verify_path_open(clean, false).map(|(verified, _)| verified)
}

fn fstatat_nofollow(dir_fd: i32, c_seg: &CString) -> Result<libc::stat, i32> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `dir_fd` is an open directory fd, `c_seg` is NUL-terminated, and `st` is writable.
    let rc = unsafe { libc::fstatat(dir_fd, c_seg.as_ptr(), st.as_mut_ptr(), MEDIA_STAT_AT_FLAGS) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0));
    }
    // SAFETY: `fstatat` succeeded and initialized `st`.
    Ok(unsafe { st.assume_init() })
}

fn next_child_path(dir_fd: i32, cur_path: &str, seg: &str) -> String {
    let base = final_path_of(dir_fd).unwrap_or_else(|| {
        if cur_path.is_empty() { "/".to_owned() } else { cur_path.to_owned() }
    });
    if base == "/" { format!("/{seg}") } else { format!("{base}/{seg}") }
}

fn join_unix_media_symlink(
    prefix_segs: &[&str],
    link_target: &str,
    rest: &[&str],
) -> Result<String, LocalPathError> {
    if link_target.is_empty() {
        return Err(LocalPathError::UnsafePath);
    }
    if link_target.starts_with("//") || link_target.starts_with(r"\\") {
        return Err(LocalPathError::NonLocalDrive);
    }
    join_unix_symlink(prefix_segs, link_target, rest).ok_or(LocalPathError::NonLocalDrive)
}

/// Component-wise local directory walk for confined media verification and uncached Play-click
/// root pinning: enforces pre-probe mount checks (`getfsstat(..., MNT_NOWAIT)` on macOS,
/// `/proc/self/mountinfo` on Linux) and `fstatat(AT_SYMLINK_NOFOLLOW [| AT_NO_AUTOMOUNT])`
/// BEFORE calling `openat`. When `alias_hops` is `None`, strictly refuses symlinks along an
/// already-pinned physical root; when `Some(hops)`, permits local root symlink aliases up to
/// [`MAX_ROOT_ALIAS_HOPS`] while applying pre-probe mount protection to every resolved component.
fn walk_local_media_dir(
    clean: &str,
    alias_hops: Option<u8>,
) -> Result<(VerifiedLocalPath, OwnedFd), LocalPathError> {
    if alias_hops.is_some_and(|h| h >= MAX_ROOT_ALIAS_HOPS) {
        return Err(LocalPathError::SymlinkOrReparse);
    }
    if is_unix_autofs_path(clean) {
        return Err(LocalPathError::NonLocalDrive);
    }
    let walked = normalize_unix_root(clean);
    let root_c = CString::new("/").map_err(|_| LocalPathError::UnsafePath)?;
    // SAFETY: constant NUL-terminated path "/".
    let root_fd = unsafe { libc::open(root_c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
    if root_fd < 0 {
        return Err(LocalPathError::UnsafePath);
    }
    let mut held = OwnedFd(root_fd);
    let mut dir_dev = fstat_of(held.0).ok_or(LocalPathError::UnsafePath)?.st_dev;
    if !is_local_media_mount(held.0, Some(dir_dev)) {
        return Err(LocalPathError::NonLocalDrive);
    }
    check_child_mount_pre_probe("/")?;
    let segs: Vec<&str> = walked.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    if segs.is_empty() {
        return Ok((VerifiedLocalPath { path: "/".into(), is_dir: true, is_file: false }, held));
    }
    let mut cur_path = String::new();
    for (idx, seg) in segs.iter().enumerate() {
        if *seg == ".." {
            return Err(LocalPathError::UnsafePath);
        }
        if !is_local_media_mount(held.0, Some(dir_dev)) {
            return Err(LocalPathError::NonLocalDrive);
        }
        let child_path = next_child_path(held.0, &cur_path, seg);
        check_child_mount_pre_probe(&child_path)?;
        let c_seg = CString::new(*seg).map_err(|_| LocalPathError::UnsafePath)?;
        let is_last = idx + 1 == segs.len();
        let pre = match fstatat_nofollow(held.0, &c_seg) {
            Ok(st) => st,
            Err(libc::ENOENT) => return Err(LocalPathError::NotFound),
            Err(_) => return Err(LocalPathError::UnsafePath),
        };
        if pre.st_dev != dir_dev {
            check_child_mount_crossing(pre.st_dev, &child_path)?;
        }
        let pre_kind = pre.st_mode & libc::S_IFMT;
        if pre_kind == libc::S_IFLNK {
            let Some(hops) = alias_hops else {
                return Err(LocalPathError::SymlinkOrReparse);
            };
            let link_target = readlink_at(held.0, &c_seg).ok_or(LocalPathError::UnsafePath)?;
            let next_clean = join_unix_media_symlink(&segs[..idx], &link_target, &segs[idx + 1..])?;
            drop(held);
            return walk_local_media_dir(&next_clean, Some(hops + 1));
        }
        if pre_kind != libc::S_IFDIR {
            return Err(if is_last || alias_hops.is_some() {
                LocalPathError::UnsafePath
            } else {
                LocalPathError::NotFound
            });
        }
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_DIRECTORY;
        // SAFETY: `held.0` is an open directory fd and `c_seg` is a NUL-terminated component.
        let next = unsafe { libc::openat(held.0, c_seg.as_ptr(), flags) };
        if next < 0 {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if let Some(hops) = alias_hops
                && (err == libc::ELOOP || err == libc::ENOTDIR)
                && let Some(link_target) = readlink_at(held.0, &c_seg)
            {
                let next_clean = join_unix_media_symlink(&segs[..idx], &link_target, &segs[idx + 1..])?;
                drop(held);
                return walk_local_media_dir(&next_clean, Some(hops + 1));
            }
            return Err(match err {
                libc::ENOENT => LocalPathError::NotFound,
                libc::ELOOP => LocalPathError::SymlinkOrReparse,
                _ => LocalPathError::UnsafePath,
            });
        }
        held = OwnedFd(next);
        let st = fstat_of(held.0).ok_or(LocalPathError::UnsafePath)?;
        if st.st_dev != pre.st_dev {
            check_child_mount_crossing(st.st_dev, &child_path)?;
        }
        dir_dev = st.st_dev;
        if !is_local_media_mount(held.0, Some(dir_dev)) {
            return Err(LocalPathError::NonLocalDrive);
        }
        let kind = st.st_mode & libc::S_IFMT;
        if kind != libc::S_IFDIR {
            return Err(if is_last || alias_hops.is_some() {
                LocalPathError::UnsafePath
            } else {
                LocalPathError::NotFound
            });
        }
        if is_last {
            #[cfg(target_os = "macos")]
            let canonical = final_path_of(held.0).ok_or(LocalPathError::UnsafePath)?;
            #[cfg(not(target_os = "macos"))]
            let canonical = final_path_of(held.0).unwrap_or(walked);
            if is_unix_autofs_path(&canonical) {
                return Err(LocalPathError::NonLocalDrive);
            }
            return Ok((VerifiedLocalPath { path: canonical, is_dir: true, is_file: false }, held));
        }
        cur_path.push('/');
        cur_path.push_str(seg);
    }
    Err(LocalPathError::UnsafePath)
}

pub(super) fn resolve_media_root_open(clean: &str, hops: u8) -> Result<(VerifiedLocalPath, OwnedFd), LocalPathError> {
    walk_local_media_dir(clean, Some(hops))
}

/// Media-only component-wise local regular-file walk from `/`: verifies `fstatfs` on `dirfd` and
/// `fstatat(dirfd, name, AT_SYMLINK_NOFOLLOW [| AT_NO_AUTOMOUNT])` BEFORE calling `openat`,
/// rejects mount crossings onto autofs / network / non-local FUSE mounts BEFORE descending,
/// refuses special files (devices/FIFOs/sockets) and directories BEFORE `openat`, and follows
/// local symlinks up to [`MAX_SYMLINK_HOPS`] (40) hops cleanly.
fn walk_regular_file(clean: &str, hops: u8) -> Result<VerifiedLocalPath, LocalPathError> {
    if hops > MAX_SYMLINK_HOPS {
        return Err(LocalPathError::TooManySymlinks);
    }
    if is_unix_autofs_path(clean) {
        return Err(LocalPathError::NonLocalDrive);
    }
    let walked = normalize_unix_root(clean);
    let root_c = CString::new("/").map_err(|_| LocalPathError::UnsafePath)?;
    // SAFETY: constant NUL-terminated path "/".
    let root_fd = unsafe { libc::open(root_c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
    if root_fd < 0 {
        return Err(LocalPathError::UnsafePath);
    }
    let mut held = OwnedFd(root_fd);
    let mut dir_dev = fstat_of(held.0).ok_or(LocalPathError::UnsafePath)?.st_dev;
    if !is_local_media_mount(held.0, Some(dir_dev)) {
        return Err(LocalPathError::NonLocalDrive);
    }
    check_child_mount_pre_probe("/")?;
    let segs: Vec<&str> = walked.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    if segs.is_empty() {
        return Err(LocalPathError::NotRegularFile);
    }
    let mut cur_path = String::new();
    for (idx, seg) in segs.iter().enumerate() {
        if *seg == ".." {
            return Err(LocalPathError::UnsafePath);
        }
        if !is_local_media_mount(held.0, Some(dir_dev)) {
            return Err(LocalPathError::NonLocalDrive);
        }
        let child_path = next_child_path(held.0, &cur_path, seg);
        check_child_mount_pre_probe(&child_path)?;
        let c_seg = CString::new(*seg).map_err(|_| LocalPathError::UnsafePath)?;
        let is_last = idx + 1 == segs.len();
        let pre = match fstatat_nofollow(held.0, &c_seg) {
            Ok(st) => st,
            Err(libc::ENOENT) => return Err(LocalPathError::NotFound),
            Err(_) => return Err(LocalPathError::UnsafePath),
        };
        if pre.st_dev != dir_dev {
            check_child_mount_crossing(pre.st_dev, &child_path)?;
        }
        let pre_kind = pre.st_mode & libc::S_IFMT;
        if pre_kind == libc::S_IFLNK {
            let link_target = readlink_at(held.0, &c_seg).ok_or(LocalPathError::UnsafePath)?;
            let next_clean = join_unix_media_symlink(&segs[..idx], &link_target, &segs[idx + 1..])?;
            drop(held);
            return walk_regular_file(&next_clean, hops + 1);
        }
        if !is_last && pre_kind != libc::S_IFDIR {
            return Err(LocalPathError::NotFound);
        }
        if is_last && pre_kind != libc::S_IFREG {
            return Err(LocalPathError::NotRegularFile);
        }
        let flags = libc::O_RDONLY
            | libc::O_NOFOLLOW
            | libc::O_CLOEXEC
            | if !is_last { libc::O_DIRECTORY } else { libc::O_NONBLOCK };
        // SAFETY: `held.0` is an open directory fd and `c_seg` is a NUL-terminated component.
        let next = unsafe { libc::openat(held.0, c_seg.as_ptr(), flags) };
        if next < 0 {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if (err == libc::ELOOP || err == libc::ENOTDIR)
                && let Some(link_target) = readlink_at(held.0, &c_seg)
            {
                let next_clean = join_unix_media_symlink(&segs[..idx], &link_target, &segs[idx + 1..])?;
                drop(held);
                return walk_regular_file(&next_clean, hops + 1);
            }
            return Err(match err {
                libc::ENOENT => LocalPathError::NotFound,
                libc::ELOOP => LocalPathError::SymlinkOrReparse,
                _ => LocalPathError::UnsafePath,
            });
        }
        held = OwnedFd(next);
        let st = fstat_of(held.0).ok_or(LocalPathError::UnsafePath)?;
        if st.st_dev != pre.st_dev {
            check_child_mount_crossing(st.st_dev, &child_path)?;
        }
        dir_dev = st.st_dev;
        if !is_local_media_mount(held.0, Some(dir_dev)) {
            return Err(LocalPathError::NonLocalDrive);
        }
        let kind = st.st_mode & libc::S_IFMT;
        if is_last {
            if kind != libc::S_IFREG {
                return Err(LocalPathError::NotRegularFile);
            }
            #[cfg(target_os = "macos")]
            let canonical = final_path_of(held.0).ok_or(LocalPathError::UnsafePath)?;
            #[cfg(not(target_os = "macos"))]
            let canonical = final_path_of(held.0).unwrap_or(walked);
            if is_unix_autofs_path(&canonical) {
                return Err(LocalPathError::NonLocalDrive);
            }
            return Ok(VerifiedLocalPath { path: canonical, is_dir: false, is_file: true });
        }
        if kind != libc::S_IFDIR {
            return Err(LocalPathError::NotFound);
        }
        cur_path.push('/');
        cur_path.push_str(seg);
    }
    Err(LocalPathError::UnsafePath)
}

pub(super) fn verify_regular_file(clean: &str) -> Result<VerifiedLocalPath, LocalPathError> {
    walk_regular_file(clean, 0)
}

fn path_is_inside_unix_root(candidate: &str, root_trim: &str, ci: bool) -> bool {
    if root_trim.is_empty() {
        return candidate.starts_with('/') && candidate.len() > 1;
    }
    candidate.len() > root_trim.len()
        && candidate.as_bytes()[root_trim.len()] == b'/'
        && if ci {
            candidate.as_bytes()[..root_trim.len()].eq_ignore_ascii_case(root_trim.as_bytes())
        } else {
            candidate.as_bytes()[..root_trim.len()] == *root_trim.as_bytes()
        }
}

pub(super) fn verify_regular_file_within_root(
    clean_target: &str,
    clean_root: &str,
) -> Result<VerifiedLocalPath, LocalPathError> {
    let (verified_root, held_root) = walk_local_media_dir(clean_root, None)?;
    let target_norm = normalize_unix_root(clean_target);
    let root_trim = verified_root.path.trim_end_matches('/');
    let ci = is_case_insensitive_volume(held_root.0);
    if !path_is_inside_unix_root(&target_norm, root_trim, ci) {
        return Err(LocalPathError::OutsideRoot);
    }
    drop(held_root);
    let verified = verify_regular_file(&target_norm)?;
    if !path_is_inside_unix_root(&verified.path, root_trim, ci) {
        return Err(LocalPathError::OutsideRoot);
    }
    Ok(verified)
}

#[cfg(target_os = "macos")]
fn is_case_insensitive_volume(fd: i32) -> bool {
    // `_PC_CASE_SENSITIVE` returns `0` on case-insensitive APFS/HFS+ volumes, `1` on
    // case-sensitive volumes, and `-1` on error (fail closed to case-sensitive).
    // SAFETY: `fd` is an open directory file descriptor.
    unsafe { libc::fpathconf(fd, libc::_PC_CASE_SENSITIVE) == 0 }
}

#[cfg(not(target_os = "macos"))]
fn is_case_insensitive_volume(_fd: i32) -> bool {
    false
}

/// Strictly non-alias containment walk: `root` must already be a physical non-symlink root
/// (callers supporting symlinked workspaces resolve and pin `root` once up front via
/// `resolve_local_workspace_root_status`).
pub(super) fn verify_within_root(target_lex: &str, root: &str, require_existing_leaf: bool) -> Option<String> {
    let (verified_root, mut held) = verify_path_open(&safe_local_reveal_path(root)?, true).ok()?;
    let target_norm = normalize_unix_root(&safe_local_reveal_path(target_lex)?);
    let root_trim = verified_root.path.trim_end_matches('/');
    let ci = is_case_insensitive_volume(held.0);
    let rel = if target_norm == root_trim || (ci && target_norm.eq_ignore_ascii_case(root_trim)) {
        ""
    } else if ci
        && target_norm.len() > root_trim.len()
        && target_norm.as_bytes()[root_trim.len()] == b'/'
        && target_norm.as_bytes()[..root_trim.len()].eq_ignore_ascii_case(root_trim.as_bytes())
    {
        &target_norm[root_trim.len() + 1..]
    } else {
        let prefix = format!("{root_trim}/");
        target_norm.strip_prefix(&prefix)?
    };
    if rel.is_empty() {
        return (!require_existing_leaf).then_some(verified_root.path);
    }
    let segs: Vec<&str> = rel.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    for (idx, seg) in segs.iter().enumerate() {
        if *seg == ".." {
            return None;
        }
        let c_seg = CString::new(*seg).ok()?;
        let is_last = idx + 1 == segs.len();
        let flags = libc::O_RDONLY
            | libc::O_NOFOLLOW
            | libc::O_CLOEXEC
            | if is_last { libc::O_NONBLOCK } else { libc::O_DIRECTORY };
        // SAFETY: `held.0` is an open directory fd and `c_seg` is a NUL-terminated component.
        let next = unsafe { libc::openat(held.0, c_seg.as_ptr(), flags) };
        if next < 0 {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if err == libc::ENOENT && !require_existing_leaf {
                return Some(target_norm);
            }
            return None;
        }
        held = OwnedFd(next);
        if !is_local_mount(held.0) {
            return None;
        }
        let st = fstat_of(held.0)?;
        let kind = st.st_mode & libc::S_IFMT;
        if is_last {
            if require_existing_leaf && kind != libc::S_IFREG {
                return None;
            }
            if kind != libc::S_IFREG && kind != libc::S_IFDIR {
                return None;
            }
            return Some(final_path_of(held.0).unwrap_or(target_norm));
        }
        if kind != libc::S_IFDIR {
            return None;
        }
    }
    None
}

/// Checks macOS directory bundle markers (`Contents/Info.plist`, `Info.plist`, or the HFS+/APFS
/// Finder `kHasBundle` bit `0x2000`) on an already-verified local non-symlink directory.
#[cfg(target_os = "macos")]
pub(super) fn has_macos_bundle_marker(verified_path: &str) -> bool {
    let p = std::path::Path::new(verified_path);
    if p.join("Contents").join("Info.plist").exists() || p.join("Info.plist").exists() {
        return true;
    }
    let Ok(c_path) = CString::new(verified_path) else { return true };
    #[repr(C)]
    struct FinderInfoBuf {
        length: u32,
        finder_info: [u8; 32],
    }
    // SAFETY: `libc::attrlist` is a plain C struct where all-zero bits are valid.
    let mut attrs: libc::attrlist = unsafe { std::mem::zeroed() };
    attrs.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    attrs.commonattr = libc::ATTR_CMN_FNDRINFO;
    let mut out = FinderInfoBuf { length: 0, finder_info: [0; 32] };
    // SAFETY: `c_path`, `attrs`, and `out` are valid pointers with matching buffer size.
    let rc = unsafe {
        libc::getattrlist(
            c_path.as_ptr(),
            (&raw mut attrs).cast(),
            (&raw mut out).cast(),
            std::mem::size_of::<FinderInfoBuf>(),
            libc::FSOPT_NOFOLLOW,
        )
    };
    if rc == 0 && out.length as usize >= std::mem::size_of::<FinderInfoBuf>() {
        // Folder FinderInfo stores big-endian `frFlags` at bytes 8..10; `kHasBundle` is 0x2000.
        let flags = u16::from_be_bytes([out.finder_info[8], out.finder_info[9]]);
        if (flags & 0x2000) != 0 {
            return true;
        }
    }
    false
}
