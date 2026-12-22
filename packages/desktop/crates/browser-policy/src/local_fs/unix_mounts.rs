#![allow(unsafe_code)]

use super::LocalPathError;
#[cfg(target_os = "linux")]
use super::unix::fstat_of;

#[cfg(target_os = "macos")]
fn fstype_is(raw: &[libc::c_char], name: &[u8]) -> bool {
    let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
    end == name.len() && raw[..end].iter().zip(name).all(|(&c, &b)| (c as u8).eq_ignore_ascii_case(&b))
}

#[cfg(target_os = "macos")]
fn is_local_macos_statfs(stfs: &libc::statfs) -> bool {
    const BLOCKED: &[&[u8]] = &[b"autofs", b"smbfs", b"nfs", b"webdav", b"afpfs", b"ftp", b"cifs"];
    (stfs.f_flags & libc::MNT_LOCAL as u32) != 0
        && !BLOCKED.iter().any(|name| fstype_is(&stfs.f_fstypename, name))
}

#[cfg(target_os = "macos")]
fn macos_cstr(raw: &[libc::c_char]) -> Option<String> {
    let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
    let bytes: Vec<u8> = raw[..end].iter().map(|&c| c as u8).collect();
    String::from_utf8(bytes).ok()
}

#[cfg(target_os = "macos")]
fn macos_mount_path_matches(mnt_on: &str, child_path: &str) -> bool {
    fn strip(p: &str) -> &str {
        const DATA_PREFIX: &str = "/System/Volumes/Data";
        let trimmed = p.trim_end_matches('/');
        let trimmed = if trimmed.is_empty() { "/" } else { trimmed };
        trimmed.strip_prefix(DATA_PREFIX).filter(|rest| rest.starts_with('/')).unwrap_or(trimmed)
    }
    let (m, c) = (strip(mnt_on), strip(child_path));
    if m == "/" {
        return c.starts_with('/');
    }
    c.eq_ignore_ascii_case(m)
        || (c.len() > m.len()
            && c.as_bytes()[m.len()] == b'/'
            && c.as_bytes()[..m.len()].eq_ignore_ascii_case(m.as_bytes()))
}

/// Checks the macOS kernel's cached mount table via `getfsstat(..., MNT_NOWAIT)` (never contacts
/// remote servers or triggers autofs) so a non-local or `autofs` mountpoint at `child_path` is
/// rejected BEFORE `fstatat` / `openat` descends into it. Fails closed if `getfsstat` fails or
/// returns fewer/truncated entries.
#[cfg(target_os = "macos")]
fn macos_child_mount_is_local(child_path: &str) -> Result<(), LocalPathError> {
    for _ in 0..2 {
        // SAFETY: Passing NULL with size 0 queries the active mount count without blocking (`MNT_NOWAIT`).
        let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
        let Some(expected) = usize::try_from(count).ok().filter(|&c| c > 0) else {
            return Err(LocalPathError::NonLocalDrive);
        };
        let cap = expected.saturating_add(8);
        let Some(bufsize) = cap.checked_mul(std::mem::size_of::<libc::statfs>()).and_then(|b| libc::c_int::try_from(b).ok()) else {
            return Err(LocalPathError::NonLocalDrive);
        };
        let mut entries: Vec<std::mem::MaybeUninit<libc::statfs>> = Vec::with_capacity(cap);
        entries.resize_with(cap, std::mem::MaybeUninit::uninit);
        // SAFETY: `entries` has writable space for `bufsize` bytes of `libc::statfs`.
        let n = unsafe { libc::getfsstat(entries.as_mut_ptr().cast(), bufsize, libc::MNT_NOWAIT) };
        let Some(filled) = usize::try_from(n).ok().filter(|&c| c > 0) else {
            return Err(LocalPathError::NonLocalDrive);
        };
        if filled < expected || filled >= cap {
            continue;
        }
        for slot in &entries[..filled] {
            // SAFETY: `getfsstat` initialized the first `filled` `libc::statfs` entries.
            let stfs = unsafe { slot.assume_init_ref() };
            if is_local_macos_statfs(stfs) {
                continue;
            }
            let mnt_on = macos_cstr(&stfs.f_mntonname).ok_or(LocalPathError::NonLocalDrive)?;
            if macos_mount_path_matches(&mnt_on, child_path) {
                return Err(LocalPathError::NonLocalDrive);
            }
        }
        return Ok(());
    }
    Err(LocalPathError::NonLocalDrive)
}

#[cfg(target_os = "linux")]
fn parse_mountinfo_line(line: &str) -> Option<(&str, &str, &str, &str)> {
    let (left, right) = line.split_once(" - ")?;
    let mut l = left.split(' ');
    let (mount_id, parent_id, dev, root, mountpoint, mount_opts) =
        (l.next()?, l.next()?, l.next()?, l.next()?, l.next()?, l.next()?);
    if !matches!(mount_opts.split(',').next(), Some("ro" | "rw"))
        || [mount_id, parent_id, dev, root, mountpoint, mount_opts]
            .into_iter()
            .any(|f| f.is_empty() || f.as_bytes().iter().any(u8::is_ascii_whitespace))
        || l.any(|f| {
            let (tag, val_empty) = match f.split_once(':') {
                Some((tag, val)) => (tag, val.is_empty()),
                None => (f, false),
            };
            tag.is_empty()
                || val_empty
                || f.as_bytes().iter().any(u8::is_ascii_whitespace)
                || !tag.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
    {
        return None;
    }
    let (maj, min) = dev.split_once(':')?;
    if !mount_id.as_bytes().iter().all(u8::is_ascii_digit)
        || !parent_id.as_bytes().iter().all(u8::is_ascii_digit)
        || maj.is_empty()
        || min.is_empty()
        || !maj.as_bytes().iter().all(u8::is_ascii_digit)
        || !min.as_bytes().iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let mut r = right.split(' ');
    let (fstype, source, super_opts) = (r.next()?, r.next()?, r.next()?);
    if r.next().is_some()
        || [fstype, source, super_opts]
            .into_iter()
            .any(|f| f.is_empty() || f.as_bytes().iter().any(u8::is_ascii_whitespace))
    {
        return None;
    }
    Some((dev, mountpoint, fstype, source))
}

#[cfg(target_os = "linux")]
fn unescape_mountinfo_path(raw: &str) -> String {
    if !raw.contains('\\') {
        return raw.to_owned();
    }
    let b = raw.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
        {
            let v = ((b[i + 1] - b'0') << 6) | ((b[i + 2] - b'0') << 3) | (b[i + 3] - b'0');
            out.push(v);
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_owned())
}

/// Positive allowlist of genuine local Linux filesystems: rejects any unknown, network, autofs,
/// or non-local FUSE filesystem fail-closed.
#[cfg(target_os = "linux")]
fn is_local_linux_mountinfo(fstype: &str, source: &str) -> bool {
    const LOCAL_FS: &[&str] = &[
        "ext2", "ext3", "ext4", "xfs", "btrfs", "zfs", "f2fs", "jfs", "reiserfs", "bcachefs",
        "tmpfs", "ramfs", "overlay", "rootfs", "squashfs", "erofs", "vfat", "msdos", "exfat",
        "ntfs", "ntfs3", "hfs", "hfsplus", "apfs", "udf", "iso9660",
    ];
    let ft = fstype.to_ascii_lowercase();
    if LOCAL_FS.contains(&ft.as_str()) {
        return true;
    }
    if ft == "fuseblk" || ft == "fuse.fuse-overlayfs" {
        let src = source.to_ascii_lowercase();
        let remote = src.starts_with("//")
            || src.starts_with("\\\\")
            || src.contains("://")
            || (src.contains(':') && !src.starts_with('/'));
        if remote {
            return false;
        }
        return ft == "fuse.fuse-overlayfs" || source.starts_with("/dev/");
    }
    false
}

#[cfg(target_os = "linux")]
fn linux_mount_prefix_len(mountpoint: &str, path: &str) -> Option<usize> {
    let mp = mountpoint.trim_end_matches('/');
    if mp.is_empty() {
        return (mountpoint.starts_with('/') && path.starts_with('/')).then_some(1);
    }
    (path == mp || (path.len() > mp.len() && path.as_bytes()[mp.len()] == b'/' && path.starts_with(mp)))
        .then_some(mp.len())
}

/// Checks `/proc/self/mountinfo` fail-closed: returns `false` if `mountinfo` cannot be read,
/// is empty or truncated, contains any malformed line, does not classify the target mount/path, or
/// classifies it outside the positive local-filesystem allowlist.
#[cfg(target_os = "linux")]
fn linux_mountinfo_allows(dev: Option<libc::dev_t>, child_path: Option<&str>) -> bool {
    let Ok(text) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return false;
    };
    if text.is_empty() || !text.ends_with('\n') {
        return false;
    }
    let dev_key = dev.map(|d| format!("{}:{}", libc::major(d), libc::minor(d)));
    let (mut matched_exact, mut best_len, mut best_local) = (false, 0usize, false);
    for line in text.lines() {
        let Some((m_dev, m_point, fstype, source)) = parse_mountinfo_line(line) else {
            return false;
        };
        let dev_hit = dev_key.as_deref() == Some(m_dev);
        let mp = child_path.is_some().then(|| unescape_mountinfo_path(m_point));
        let path_hit = child_path.is_some_and(|p| mp.as_deref() == Some(p));
        let prefix_len = child_path.zip(mp.as_deref()).and_then(|(p, m)| linux_mount_prefix_len(m, p));
        if !(dev_hit || path_hit || prefix_len.is_some()) {
            continue;
        }
        let local = is_local_linux_mountinfo(fstype, source);
        if dev_hit || path_hit {
            matched_exact = true;
            if !local {
                return false;
            }
        }
        if let Some(len) = prefix_len {
            if len > best_len {
                best_len = len;
                best_local = local;
            } else if len == best_len {
                best_local &= local;
            }
        }
    }
    let cover_ok = best_len > 0 && best_local;
    if dev.is_some() { matched_exact && (child_path.is_none() || cover_ok) } else { cover_ok }
}

/// Pre-probe mount check invoked BEFORE `fstatat` / `openat` touches `child_path`.
pub(super) fn check_child_mount_pre_probe(child_path: &str) -> Result<(), LocalPathError> {
    #[cfg(target_os = "macos")]
    {
        macos_child_mount_is_local(child_path)
    }
    #[cfg(target_os = "linux")]
    {
        if linux_mountinfo_allows(None, Some(child_path)) {
            Ok(())
        } else {
            Err(LocalPathError::NonLocalDrive)
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = child_path;
        Ok(())
    }
}

/// Mount-crossing verification invoked when `st_dev` changes across a child step.
pub(super) fn check_child_mount_crossing(dev: libc::dev_t, child_path: &str) -> Result<(), LocalPathError> {
    #[cfg(target_os = "macos")]
    {
        let _ = dev;
        macos_child_mount_is_local(child_path)
    }
    #[cfg(target_os = "linux")]
    {
        if linux_mountinfo_allows(Some(dev), Some(child_path)) {
            Ok(())
        } else {
            Err(LocalPathError::NonLocalDrive)
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (dev, child_path);
        Ok(())
    }
}

pub(super) fn is_local_media_mount(fd: i32, dev: Option<libc::dev_t>) -> bool {
    #[cfg(not(target_os = "linux"))]
    let _ = dev;
    let mut stfs = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: `stfs` is valid writable memory for `fstatfs`.
    if unsafe { libc::fstatfs(fd, stfs.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: `fstatfs` succeeded and initialized `stfs`.
    let stfs = unsafe { stfs.assume_init() };
    #[cfg(target_os = "macos")]
    {
        is_local_macos_statfs(&stfs)
    }
    #[cfg(target_os = "linux")]
    {
        const FUSE_SUPER_MAGIC: u64 = 0x6573_5546;
        let magic = stfs.f_type as u64;
        if magic == FUSE_SUPER_MAGIC {
            let Some(d) = dev.or_else(|| fstat_of(fd).map(|s| s.st_dev)) else {
                return false;
            };
            return linux_mountinfo_allows(Some(d), None);
        }
        !matches!(
            magic,
            0x6969 | 0x517B | 0xFE53_4D42 | 0xFF53_4D42 // NFS, SMB, SMB2, CIFS
                | 0x0187 | 0x564C | 0x7375_7245 // AUTOFS, NCP, CODA
                | 0x5346_414F | 0x6B41_4653 | 0x0102_1997 // AFS, AFS_FS, 9p
                | 0x00C3_6400 | 0x0BD0_0BD0 | 0x6573_5543 // CEPH, Lustre, FUSE_CTL
        )
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = stfs;
        true
    }
}
