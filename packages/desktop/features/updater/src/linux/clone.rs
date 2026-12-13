//! Linux copy-on-write reflink (`FICLONE`), zero-userspace `copy_file_range(2)`, and buffered
//! fallback helpers for `ocpatch-v1` delta staging and `--install-linux` bootstrapping.
//!
//! - On reflink-capable filesystems (Btrfs, XFS with `reflink=1`, bcachefs, NFSv4.2),
//!   `rustix::fs::ioctl_ficlone` clones unchanged extents in O(1) with zero extra disk blocks.
//! - On non-reflink filesystems (ext4, F2FS, tmpfs) or cross-volume copies, `FICLONE` returns
//!   `EOPNOTSUPP` / `EXDEV` / `EINVAL`; a per-session `AtomicBool` latches reflink off cleanly so
//!   subsequent files skip straight to `rustix::fs::copy_file_range` (zero-userspace kernel copy)
//!   with a 64 KiB `pread`/`pwrite` fallback if `copy_file_range` is unavailable.
//! - Every destination file is opened strictly with `O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW |
//!   O_CLOEXEC` and normalized to `(src_mode & 0o755) | 0o600` (stripping setuid, setgid, sticky,
//!   group-write, and world-write bits).

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::FileExt as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rustix::fs::{FileType, Mode, OFlags};
use rustix::io::{Errno, retry_on_intr};

const IO_BUF_BYTES: usize = 64 * 1024;
const CFR_MAX_CHUNK: usize = 128 * 1024 * 1024;

/// Strips setuid/setgid/sticky and group/world write bits while preserving safe read/execute bits
/// and guaranteeing owner `rw-` (`0600..=0755`).
#[inline]
pub fn sanitize_file_mode(src_mode: u32) -> u32 {
    (src_mode & 0o755) | 0o600
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyMethod {
    Ficlone,
    CopyFileRange,
    ReadWrite,
}

impl CopyMethod {
    pub fn label(self) -> &'static str {
        match self {
            CopyMethod::Ficlone => "ficlone",
            CopyMethod::CopyFileRange => "copy_file_range",
            CopyMethod::ReadWrite => "read_write",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopyOutcome {
    pub bytes: u64,
    pub method: CopyMethod,
    pub cow_reused_bytes: u64,
}

/// Per-operation Linux file clone/copy session with clean `AtomicBool` capability latches and byte
/// telemetry for `apply.log` and stage diagnostics.
#[derive(Default)]
pub struct LinuxCloner {
    ficlone_unsupported: AtomicBool,
    cfr_unsupported: AtomicBool,
    cow_reused_bytes: AtomicU64,
    cfr_copied_bytes: AtomicU64,
    rw_copied_bytes: AtomicU64,
}

impl LinuxCloner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a cloner with pre-latched capability flags (useful when testing fallback paths).
    pub fn with_latches(ficlone_unsupported: bool, cfr_unsupported: bool) -> Self {
        Self {
            ficlone_unsupported: AtomicBool::new(ficlone_unsupported),
            cfr_unsupported: AtomicBool::new(cfr_unsupported),
            cow_reused_bytes: AtomicU64::new(0),
            cfr_copied_bytes: AtomicU64::new(0),
            rw_copied_bytes: AtomicU64::new(0),
        }
    }

    pub fn ficlone_disabled(&self) -> bool {
        self.ficlone_unsupported.load(Ordering::Relaxed)
    }

    pub fn cfr_disabled(&self) -> bool {
        self.cfr_unsupported.load(Ordering::Relaxed)
    }

    pub fn cow_reused_bytes(&self) -> u64 {
        self.cow_reused_bytes.load(Ordering::Relaxed)
    }

    pub fn cfr_copied_bytes(&self) -> u64 {
        self.cfr_copied_bytes.load(Ordering::Relaxed)
    }

    pub fn rw_copied_bytes(&self) -> u64 {
        self.rw_copied_bytes.load(Ordering::Relaxed)
    }

    /// `update_delta::CloneFileFn` implementation for Linux using `FICLONE` CoW reflinks.
    ///
    /// Returns:
    /// - `Ok(Some(file))`: destination created via `O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW |
    ///   O_CLOEXEC`, reflinked via `ioctl_ficlone`, and `fchmod`ed to `sanitize_file_mode(mode)`.
    /// - `Ok(None)`: `FICLONE` is unsupported on this filesystem/volume; latches reflink off for
    ///   the remainder of this session and removes the empty destination so `update-delta` falls
    ///   back cleanly.
    /// - `Err(err)`: hard I/O error (`AlreadyExists`, disk full, non-regular source, etc.).
    pub fn try_clone_for_delta(
        &self,
        src: &File,
        dst: &Path,
        safe_mode: u32,
    ) -> io::Result<Option<File>> {
        if self.ficlone_unsupported.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let src_st = rustix::fs::fstat(src).map_err(io::Error::from)?;
        if FileType::from_raw_mode(src_st.st_mode) != FileType::RegularFile {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "source is not a regular file"));
        }
        let size = src_st.st_size.max(0) as u64;
        let mode = sanitize_file_mode(safe_mode);
        let dst_file = open_dst_exclusive(dst)?;

        if size > 0
            && let Err(err) = retry_on_intr(|| rustix::fs::ioctl_ficlone(&dst_file, src))
        {
            drop(dst_file);
            fs::remove_file(dst).ok();
            if is_ficlone_unsupported(err) {
                self.ficlone_unsupported.store(true, Ordering::Relaxed);
                return Ok(None);
            }
            return Err(io::Error::from(err));
        }

        if let Err(err) = rustix::fs::fchmod(&dst_file, Mode::from_raw_mode(mode)) {
            drop(dst_file);
            fs::remove_file(dst).ok();
            return Err(io::Error::from(err));
        }
        self.cow_reused_bytes.fetch_add(size, Ordering::Relaxed);
        Ok(Some(dst_file))
    }

    /// Copies or CoW-reflinks regular file `src` into non-existent `dst` (`O_WRONLY | O_CREAT |
    /// O_EXCL | O_NOFOLLOW | O_CLOEXEC`), trying `FICLONE` -> `copy_file_range` -> 64 KiB
    /// `pread`/`pwrite` fallback and normalizing permissions to `(mode & 0o755) | 0o600`.
    pub fn copy_or_reflink(
        &self,
        src: &File,
        dst: &Path,
        mode_override: Option<u32>,
    ) -> io::Result<CopyOutcome> {
        let src_st = rustix::fs::fstat(src).map_err(io::Error::from)?;
        if FileType::from_raw_mode(src_st.st_mode) != FileType::RegularFile {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "source is not a regular file"));
        }
        let size = src_st.st_size.max(0) as u64;
        let target_mode = sanitize_file_mode(mode_override.unwrap_or(src_st.st_mode));
        let dst_file = open_dst_exclusive(dst)?;

        let result = self.populate_and_chmod(src, &dst_file, size, target_mode);
        if result.is_err() {
            drop(dst_file);
            fs::remove_file(dst).ok();
        }
        result
    }

    /// Opens `src_path` without following symlinks (`O_RDONLY | O_NOFOLLOW | O_CLOEXEC`) and
    /// copies or CoW-reflinks it to non-existent `dst_path`.
    pub fn copy_path_or_reflink(
        &self,
        src_path: &Path,
        dst_path: &Path,
        mode_override: Option<u32>,
    ) -> io::Result<CopyOutcome> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = retry_on_intr(|| rustix::fs::open(src_path, flags, Mode::empty()))
            .map_err(io::Error::from)?;
        let src = File::from(fd);
        self.copy_or_reflink(&src, dst_path, mode_override)
    }

    fn populate_and_chmod(
        &self,
        src: &File,
        dst_file: &File,
        size: u64,
        target_mode: u32,
    ) -> io::Result<CopyOutcome> {
        if size == 0 {
            rustix::fs::fchmod(dst_file, Mode::from_raw_mode(target_mode))
                .map_err(io::Error::from)?;
            return Ok(CopyOutcome { bytes: 0, method: CopyMethod::Ficlone, cow_reused_bytes: 0 });
        }

        // 1. O(1) CoW reflink via FICLONE (Btrfs, XFS reflink=1, bcachefs, NFSv4.2).
        if !self.ficlone_unsupported.load(Ordering::Relaxed) {
            match retry_on_intr(|| rustix::fs::ioctl_ficlone(dst_file, src)) {
                Ok(()) => {
                    rustix::fs::fchmod(dst_file, Mode::from_raw_mode(target_mode))
                        .map_err(io::Error::from)?;
                    self.cow_reused_bytes.fetch_add(size, Ordering::Relaxed);
                    return Ok(CopyOutcome {
                        bytes: size,
                        method: CopyMethod::Ficlone,
                        cow_reused_bytes: size,
                    });
                }
                Err(err) if is_ficlone_unsupported(err) => {
                    self.ficlone_unsupported.store(true, Ordering::Relaxed);
                }
                Err(err) => return Err(io::Error::from(err)),
            }
        }

        // 2. Zero-userspace kernel copy via copy_file_range(2) (ext4, F2FS, tmpfs).
        let mut in_off: u64 = 0;
        let mut out_off: u64 = 0;
        let mut used_cfr = false;
        let mut used_rw = false;

        if !self.cfr_unsupported.load(Ordering::Relaxed) {
            while in_off < size {
                let remaining = (size - in_off).min(CFR_MAX_CHUNK as u64) as usize;
                match retry_on_intr(|| {
                    rustix::fs::copy_file_range(
                        src,
                        Some(&mut in_off),
                        dst_file,
                        Some(&mut out_off),
                        remaining,
                    )
                }) {
                    Ok(0) => break,
                    Ok(n) => {
                        used_cfr = true;
                        self.cfr_copied_bytes.fetch_add(n as u64, Ordering::Relaxed);
                    }
                    Err(err) if is_cfr_unsupported(err) => {
                        self.cfr_unsupported.store(true, Ordering::Relaxed);
                        break;
                    }
                    Err(err) => return Err(io::Error::from(err)),
                }
            }
        }

        // 3. 64 KiB pread/pwrite fallback for remaining bytes (or when copy_file_range is absent).
        if in_off < size {
            let mut buf = vec![0u8; IO_BUF_BYTES];
            while in_off < size {
                let want = ((size - in_off) as usize).min(buf.len());
                let n = match src.read_at(&mut buf[..want], in_off) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                };
                dst_file.write_all_at(&buf[..n], out_off)?;
                in_off = in_off.saturating_add(n as u64);
                out_off = out_off.saturating_add(n as u64);
                used_rw = true;
                self.rw_copied_bytes.fetch_add(n as u64, Ordering::Relaxed);
            }
        }

        rustix::fs::fchmod(dst_file, Mode::from_raw_mode(target_mode))
            .map_err(io::Error::from)?;
        let method = if used_cfr && !used_rw {
            CopyMethod::CopyFileRange
        } else {
            CopyMethod::ReadWrite
        };
        Ok(CopyOutcome { bytes: out_off, method, cow_reused_bytes: 0 })
    }
}

fn open_dst_exclusive(dst: &Path) -> io::Result<File> {
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = retry_on_intr(|| rustix::fs::open(dst, flags, Mode::from_raw_mode(0o600)))
        .map_err(io::Error::from)?;
    Ok(File::from(fd))
}

fn is_ficlone_unsupported(err: Errno) -> bool {
    matches!(
        err,
        Errno::OPNOTSUPP
            | Errno::XDEV
            | Errno::INVAL
            | Errno::NOSYS
            | Errno::PERM
            | Errno::ACCESS
            | Errno::ROFS
            | Errno::TXTBSY
    )
}

fn is_cfr_unsupported(err: Errno) -> bool {
    matches!(
        err,
        Errno::NOSYS
            | Errno::XDEV
            | Errno::INVAL
            | Errno::OPNOTSUPP
            | Errno::PERM
            | Errno::ACCESS
            | Errno::ROFS
    )
}