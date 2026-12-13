//! Reversible atomic AppImage swap with zero missing-executable window (`RENAME_EXCHANGE` ->
//! `linkat`+`renameat` -> copy-backup+`renameat` + `EXDEV` verified sibling fallback) and
//! `POSIX_FADV_WILLNEED` prewarming.

use std::ffi::{CString, OsStr};
use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use rustix::fs::Mode;
use sha2::{Digest as _, Sha256};

use super::super::appimage;
use super::super::dirfd::{self, VerifiedDir};
use super::super::receipt::StagedMeta;
use crate::engine;

const PREWARM_PAYLOAD_BYTES: u64 = 32 * 1024 * 1024;

pub(super) enum RollbackKind {
    Exchange,
    HardlinkInReady { bak_name: CString },
    SiblingBackup { bak_name: CString },
}

pub(super) struct SwapRecord {
    pub(super) dest_dir: VerifiedDir,
    pub(super) ready_dir: VerifiedDir,
    pub(super) dest_name: CString,
    pub(super) staged_name: CString,
    pub(super) method: &'static str,
    pub(super) rollback: RollbackKind,
}

impl SwapRecord {
    /// Atomically reverses the swap, restoring the previous AppImage back to `dest`.
    pub(super) fn rollback(self) -> Result<(), String> {
        let res = match &self.rollback {
            RollbackKind::Exchange => self
                .ready_dir
                .exchange_with(&self.staged_name, &self.dest_dir, &self.dest_name),
            RollbackKind::HardlinkInReady { bak_name } => {
                self.ready_dir.rename_to(bak_name, &self.dest_dir, &self.dest_name)
            }
            RollbackKind::SiblingBackup { bak_name } => {
                self.dest_dir.rename_entry(bak_name, &self.dest_name)
            }
        };
        if let Err(e) = res {
            return Err(format!("rollback swap ({}) failed: {e}", self.method));
        }
        self.dest_dir.sync().ok();
        self.ready_dir.sync().ok();
        Ok(())
    }

    /// Removes any sibling backup left inside `dest_dir` after the replacement is live.
    pub(super) fn retire_sibling_backup(&self) {
        if let RollbackKind::SiblingBackup { bak_name } = &self.rollback {
            self.dest_dir.unlink_entry(bak_name).ok();
            self.dest_dir.sync().ok();
        }
    }
}

/// Best-effort `POSIX_FADV_WILLNEED` on the staged payload head (32 MiB) plus profile DB, WAL,
/// handoff, and `launch-pages.bin`.
pub(super) fn prewarm_files(staged_file: &File, data_dir: Option<&Path>, updates_dir: &Path) {
    dirfd::fadvise_willneed(staged_file, 0, PREWARM_PAYLOAD_BYTES);
    if let Some(dir) = data_dir {
        for name in [
            "opencode.sqlite",
            "opencode.sqlite-wal",
            "opencode.sqlite-shm",
            "opencode.sqlite-boot",
            "opencode.sqlite-handoff",
        ] {
            if let Ok(f) = File::open(dir.join(name)) {
                dirfd::fadvise_willneed(&f, 0, 0);
            }
        }
    }
    if let Some(cache_dir) = updates_dir.parent()
        && let Ok(f) = File::open(cache_dir.join("launch-pages.bin"))
    {
        dirfd::fadvise_willneed(&f, 0, 0);
    }
}

/// Copies `dest_dir/dest_name` into a brand-new `dest_dir/bak_name` and flushes it so the
/// subsequent `renameat` into `dest_name` has zero missing-executable window on filesystems
/// without `RENAME_EXCHANGE` or `linkat` (FAT/exFAT).
fn copy_dest_backup(
    dest_dir: &VerifiedDir,
    dest_name: &CString,
    bak_name: &CString,
    target_mode: u32,
) -> Result<(), String> {
    dest_dir.unlink_entry(bak_name).ok();
    let mut src = dest_dir
        .open_regular_ro(dest_name)
        .map_err(|e| format!("could not open current AppImage for backup: {e}"))?;
    let mut dst = dest_dir
        .create_new_file(bak_name, 0o600)
        .map_err(|e| format!("could not create rollback backup: {e}"))?;
    let copy_res = (|| -> io::Result<()> {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n])?;
        }
        dst.set_permissions(fs::Permissions::from_mode(target_mode))?;
        dst.sync_data()
    })();
    drop(dst);
    if let Err(e) = copy_res {
        dest_dir.unlink_entry(bak_name).ok();
        return Err(format!("could not copy rollback backup: {e}"));
    }
    Ok(())
}

/// Pins `dest`'s parent directory and `ready_dir`, verifies `staged` matches `expected_meta`,
/// sanitizes permissions, prewarms page cache, and performs an atomic reversible swap into `dest`
/// with zero missing-executable window.
#[allow(clippy::too_many_arguments)]
pub(super) fn prewarm_and_swap(
    dest: &Path,
    ready_dir_path: &Path,
    staged_name_str: &str,
    expected_parent: (u64, u64),
    expected_meta: StagedMeta,
    expected_sha256: &str,
    data_dir: Option<&Path>,
    updates_dir: &Path,
    do_prewarm: bool,
) -> Result<SwapRecord, String> {
    let dest_parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "AppImage has no parent directory".to_owned())?;
    let dest_file_name = dest.file_name().ok_or_else(|| "AppImage has no file name".to_owned())?;
    let dest_name = dirfd::entry_name_cstring(dest_file_name, "AppImage file name")?;
    let staged_name = dirfd::entry_name_cstring(OsStr::new(staged_name_str), "staged payload")?;
    let uid = dirfd::effective_uid();

    let dest_dir = VerifiedDir::open_pinned(dest_parent, expected_parent, uid)?;
    let ready_dir = VerifiedDir::open_private_0700(ready_dir_path, uid)?;

    let dest_stat = dest_dir
        .stat_entry(&dest_name)
        .map_err(|e| format!("target AppImage is missing: {e}"))?;
    if !dest_stat.is_regular {
        return Err("target AppImage is not a regular file".into());
    }
    if uid != 0 && dest_stat.uid != uid {
        return Err(format!("{} is owned by another user", dest.display()));
    }
    let target_mode = appimage::sanitize_exec_mode(dest_stat.mode);

    let staged_stat = ready_dir
        .stat_entry(&staged_name)
        .map_err(|e| format!("staged AppImage is missing: {e}"))?;
    if !staged_stat.is_regular || staged_stat.uid != uid {
        return Err("staged AppImage is not a user-owned regular file".into());
    }
    let actual_meta = StagedMeta {
        dev: staged_stat.dev,
        ino: staged_stat.ino,
        size: staged_stat.size,
        ctime_nsec: staged_stat.ctime_nsec,
    };
    if actual_meta != expected_meta {
        return Err("staged AppImage metadata changed before swap".into());
    }

    let staged_file = ready_dir
        .open_regular_ro(&staged_name)
        .map_err(|e| format!("could not open staged AppImage: {e}"))?;
    if (staged_stat.mode & 0o7777) != target_mode {
        rustix::fs::fchmod(&staged_file, Mode::from_raw_mode(target_mode))
            .map_err(|e| format!("could not set mode on staged AppImage: {}", io::Error::from(e)))?;
    }
    if do_prewarm {
        prewarm_files(&staged_file, data_dir, updates_dir);
    }

    dest_dir.verify_pinned(dest_parent, expected_parent, uid)?;

    // 1. O(1) atomic RENAME_EXCHANGE (zero missing-executable window).
    match ready_dir.exchange_with(&staged_name, &dest_dir, &dest_name) {
        Ok(()) => {
            dest_dir.sync().ok();
            ready_dir.sync().ok();
            return Ok(SwapRecord {
                dest_dir,
                ready_dir,
                dest_name,
                staged_name,
                method: "rename_exchange",
                rollback: RollbackKind::Exchange,
            });
        }
        Err(e) if matches!(e.raw_os_error(), Some(libc::EXDEV)) => {
            return swap_cross_device(
                staged_file,
                dest_dir,
                ready_dir,
                dest_file_name,
                dest_name,
                staged_name,
                target_mode,
                expected_sha256,
            );
        }
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)) => {}
        Err(e) => return Err(format!("could not swap AppImage into place: {e}")),
    }

    // 2. O(1) hardlink backup + atomic renameat (zero missing-executable window).
    let bak_in_ready = c"rollback.bak".to_owned();
    ready_dir.unlink_entry(&bak_in_ready).ok();
    if dest_dir.link_to(&dest_name, &ready_dir, &bak_in_ready).is_ok() {
        match ready_dir.rename_to(&staged_name, &dest_dir, &dest_name) {
            Ok(()) => {
                dest_dir.sync().ok();
                ready_dir.sync().ok();
                return Ok(SwapRecord {
                    dest_dir,
                    ready_dir,
                    dest_name,
                    staged_name,
                    method: "linkat_renameat",
                    rollback: RollbackKind::HardlinkInReady { bak_name: bak_in_ready },
                });
            }
            Err(e) => {
                ready_dir.unlink_entry(&bak_in_ready).ok();
                return Err(format!("could not rename staged AppImage into place: {e}"));
            }
        }
    }

    // 3. Copy-backup + atomic renameat (FAT/exFAT without RENAME_EXCHANGE/linkat: zero missing-exe window).
    let bak_str = format!(".{}.rollback-{}.bak", dest_file_name.to_string_lossy(), std::process::id());
    let bak_name = dirfd::entry_name_cstring(OsStr::new(&bak_str), "rollback backup name")?;
    copy_dest_backup(&dest_dir, &dest_name, &bak_name, target_mode)?;
    if let Err(e) = ready_dir.rename_to(&staged_name, &dest_dir, &dest_name) {
        dest_dir.unlink_entry(&bak_name).ok();
        return Err(format!("could not move staged AppImage into place: {e}"));
    }
    dest_dir.sync().ok();
    ready_dir.sync().ok();
    Ok(SwapRecord {
        dest_dir,
        ready_dir,
        dest_name,
        staged_name,
        method: "copy_backup_renameat",
        rollback: RollbackKind::SiblingBackup { bak_name },
    })
}

#[allow(clippy::too_many_arguments)]
fn swap_cross_device(
    mut staged_file: File,
    dest_dir: VerifiedDir,
    ready_dir: VerifiedDir,
    dest_file_name: &OsStr,
    dest_name: CString,
    staged_name: CString,
    target_mode: u32,
    expected_sha256: &str,
) -> Result<SwapRecord, String> {
    let tmp_str = format!(".{}.update-{}-xdev.tmp", dest_file_name.to_string_lossy(), std::process::id());
    let tmp_name = dirfd::entry_name_cstring(OsStr::new(&tmp_str), "xdev sibling temp")?;
    dest_dir.unlink_entry(&tmp_name).ok();
    let mut dst = dest_dir
        .create_new_file(&tmp_name, 0o600)
        .map_err(|e| format!("could not create cross-device sibling temp: {e}"))?;

    let copy_res = (|| -> Result<(), String> {
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = staged_file
                .read(&mut buf)
                .map_err(|e| format!("could not read staged AppImage: {e}"))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            dst.write_all(&buf[..n])
                .map_err(|e| format!("could not write sibling temp: {e}"))?;
        }
        if engine::hex(&hasher.finalize()) != expected_sha256 {
            return Err("staged AppImage SHA-256 mismatch during cross-device swap".into());
        }
        dst.set_permissions(fs::Permissions::from_mode(target_mode))
            .map_err(|e| format!("could not chmod sibling temp: {e}"))?;
        dst.sync_data()
            .map_err(|e| format!("could not sync sibling temp: {e}"))?;
        Ok(())
    })();
    drop(dst);
    if let Err(e) = copy_res {
        dest_dir.unlink_entry(&tmp_name).ok();
        return Err(e);
    }

    if dest_dir.exchange_with(&tmp_name, &dest_dir, &dest_name).is_ok() {
        dest_dir.sync().ok();
        return Ok(SwapRecord {
            dest_dir,
            ready_dir,
            dest_name,
            staged_name,
            method: "xdev_sibling_exchange",
            rollback: RollbackKind::SiblingBackup { bak_name: tmp_name },
        });
    }

    let bak_str = format!(".{}.rollback-{}.bak", dest_file_name.to_string_lossy(), std::process::id());
    let bak_name = dirfd::entry_name_cstring(OsStr::new(&bak_str), "xdev rollback name")?;
    dest_dir.unlink_entry(&bak_name).ok();
    let backup_via_link = dest_dir.link_to(&dest_name, &dest_dir, &bak_name).is_ok();
    if !backup_via_link
        && let Err(e) = copy_dest_backup(&dest_dir, &dest_name, &bak_name, target_mode)
    {
        dest_dir.unlink_entry(&tmp_name).ok();
        return Err(e);
    }
    if let Err(e) = dest_dir.rename_entry(&tmp_name, &dest_name) {
        dest_dir.unlink_entry(&bak_name).ok();
        dest_dir.unlink_entry(&tmp_name).ok();
        return Err(format!("could not move sibling temp into place: {e}"));
    }
    dest_dir.sync().ok();
    Ok(SwapRecord {
        dest_dir,
        ready_dir,
        dest_name,
        staged_name,
        method: if backup_via_link { "xdev_linkat_renameat" } else { "xdev_copy_backup_renameat" },
        rollback: RollbackKind::SiblingBackup { bak_name },
    })
}