//! Streaming single-file `ocpatch-v1` delta support for Linux `AppImageInPlace` updates.
//!
//! `ocpatch-v1` patches directory trees, so an AppImage delta packages a single-entry bundle
//! (`update.AppImage`, with `app.AppImage` accepted as an alias for interoperability). Staging
//! builds an ephemeral `0700` base view (`delta-base`) via `LinuxCloner::copy_path_or_reflink`
//! (O(1) CoW reflink on Btrfs/XFS, `copy_file_range` on ext4/tmpfs — never mutating the source
//! inode's `st_nlink` or `st_ctime`) and output directory (`delta-out`)
//! inside the private `stage_dir`, streams the HTTP patch directly through `VerifiedBodyReader`
//! into `update_delta::apply_patch_reader_with` with `LinuxCloner` CoW reflinks (zero temp
//! `.ocpatch` file on disk), verifies exact output size and SHA-256 against `target.sha256`,
//! atomically renames the reconstructed AppImage to `stage_dir/update.AppImage`, and removes
//! `delta-base` / `delta-out` unconditionally via RAII drop guards.

use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, Permissions};
use std::io::Read as _;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use rustix::fs::{FileType, Mode, OFlags};
use rustix::io::retry_on_intr;
use sha2::{Digest as _, Sha256};

use super::appimage::{self, RemoveDirGuard};
use super::clone::LinuxCloner;
use super::dirfd::{self, VerifiedDir};
use super::receipt::{self, StagedKind, StagedLinux};
use super::{PAYLOAD_NAME, STAGE_SEQ, SYNC_RANGE_STEP, Staged};
use crate::engine::{self, Engine, Found};
use crate::platform::{Report, StagePhase};
use crate::protocol::{Patch, Target};

pub const APPIMAGE_DELTA_ENTRY: &str = "update.AppImage";
const APPIMAGE_DELTA_ALIAS: &str = "app.AppImage";
const HASH_BUF_BYTES: usize = 64 * 1024;

/// Computes `(size, lowercase_sha256)` of a regular non-symlink file opened strictly with
/// `O_RDONLY | O_NOFOLLOW | O_CLOEXEC`.
pub fn sha256_regular_file(path: &Path) -> Result<(u64, String), String> {
    let fd = retry_on_intr(|| {
        rustix::fs::open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
    })
    .map_err(|e| format!("could not open {} for SHA-256: {e}", path.display()))?;
    let mut file = File::from(fd);
    let st = rustix::fs::fstat(&file)
        .map_err(|e| format!("could not stat {}: {e}", path.display()))?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err(format!("{} is not a regular file", path.display()));
    }
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_BUF_BYTES];
    let mut total: u64 = 0;
    loop {
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("could not read {} for SHA-256: {e}", path.display())),
        };
        total = total.saturating_add(n as u64);
        hasher.update(&buf[..n]);
    }
    Ok((total, engine::hex(&hasher.finalize())))
}

/// Selects a matching `ocpatch-v1` delta patch against the currently running AppImage.
///
/// Fast-paths `None` when the target publishes no patches. Prefers the recorded installed release
/// SHA-256 when present, otherwise hashes the running AppImage directly so first-time or
/// side-loaded AppImages still match exact `from_sha256` patches before falling back to
/// `from_version`.
pub fn select_running_appimage_patch(
    target: &Target,
    appimage_path: &Path,
    running_version: &str,
) -> Option<Patch> {
    if target.patches.is_empty() {
        return None;
    }
    if let Some(installed) = engine::read_installed_sha(running_version) {
        return target.select_patch(Some(&installed), running_version).cloned();
    }
    if let Ok((_, running_sha)) = sha256_regular_file(appimage_path) {
        return target.select_patch(Some(&running_sha), running_version).cloned();
    }
    target.select_patch(None, running_version).cloned()
}

fn create_private_subdir(parent: &Path, name: &str) -> Result<PathBuf, String> {
    let dir = parent.join(name);
    let mut b = DirBuilder::new();
    b.mode(0o700);
    b.create(&dir).map_err(|e| format!("could not create {name}: {e}"))?;
    fs::set_permissions(&dir, Permissions::from_mode(0o700))
        .map_err(|e| format!("could not secure {name}: {e}"))?;
    Ok(dir)
}

fn find_single_appimage_output(out_dir: &Path) -> Result<PathBuf, String> {
    let mut found: Option<PathBuf> = None;
    let entries = fs::read_dir(out_dir)
        .map_err(|e| format!("could not inspect AppImage delta output: {e}"))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("could not read AppImage delta output entry: {e}"))?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Err("AppImage delta produced non-UTF-8 entry".into());
        };
        if name_str != APPIMAGE_DELTA_ENTRY && name_str != APPIMAGE_DELTA_ALIAS {
            return Err(format!("AppImage delta produced unexpected entry '{name_str}'"));
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| format!("could not stat AppImage delta output: {e}"))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("AppImage delta output is not a regular file".into());
        }
        if found.replace(path).is_some() {
            return Err("AppImage delta produced multiple output files".into());
        }
    }
    found.ok_or_else(|| "AppImage delta produced no AppImage file".to_owned())
}

/// Streams an `ocpatch-v1` AppImage delta from HTTP directly into `staged_path` with zero
/// temporary `.ocpatch` file on disk, verifies exact output byte size and SHA-256 against
/// `target.sha256`, applies `target_mode`, and flushes via `sync_file_range` + `fdatasync`.
#[allow(clippy::too_many_arguments)]
pub fn apply_appimage_delta(
    engine: &Engine,
    version: &str,
    patch: &Patch,
    target: &Target,
    base_appimage: &Path,
    stage_dir: &Path,
    staged_path: &Path,
    target_mode: u32,
    report: Report<'_>,
) -> Result<(update_delta::ApplyStats, bool), String> {
    let base_dir = create_private_subdir(stage_dir, "delta-base")?;
    let _base_guard = RemoveDirGuard(base_dir.clone());
    let out_dir = create_private_subdir(stage_dir, "delta-out")?;
    let _out_guard = RemoveDirGuard(out_dir.clone());

    let cloner = LinuxCloner::new();
    // Populate the ephemeral delta base view via CoW reflink (Btrfs/XFS) or `copy_file_range`
    // instead of hardlinking `base_appimage`, so we never bump `st_nlink` or mutate `st_ctime`
    // on a verified `ready-*` or running AppImage inode.
    let primary_base = base_dir.join(APPIMAGE_DELTA_ENTRY);
    cloner
        .copy_path_or_reflink(base_appimage, &primary_base, Some(0o600))
        .map_err(|e| format!("could not prepare AppImage delta base: {e}"))?;
    // Hardlinking our own ephemeral `primary_base` to the alias costs 0 B and never touches `base_appimage`.
    fs::hard_link(&primary_base, base_dir.join(APPIMAGE_DELTA_ALIAS)).ok();

    let clone_hook: update_delta::CloneFileFn<'_> =
        &|src, dst, mode| cloner.try_clone_for_delta(src, dst, mode);

    let stats = engine.download_and_apply_delta(
        version,
        patch,
        target,
        &base_dir,
        &out_dir,
        Some(clone_hook),
        report,
        |reconstructed_dir| {
            let reconstructed = find_single_appimage_output(reconstructed_dir)?;
            let (actual_size, actual_sha) = sha256_regular_file(&reconstructed)?;
            if actual_size != target.size {
                return Err(format!(
                    "AppImage delta reconstructed {actual_size} bytes, expected {}",
                    target.size
                ));
            }
            if !actual_sha.eq_ignore_ascii_case(&target.sha256) {
                return Err("AppImage delta reconstructed file SHA-256 mismatch".into());
            }
            fs::rename(&reconstructed, staged_path)
                .map_err(|e| format!("could not move reconstructed AppImage into stage: {e}"))?;
            fs::set_permissions(staged_path, Permissions::from_mode(target_mode))
                .map_err(|e| format!("could not mark reconstructed AppImage executable: {e}"))?;
            let f = File::open(staged_path)
                .map_err(|e| format!("could not open reconstructed AppImage for sync: {e}"))?;
            let len = f.metadata().map(|m| m.size()).unwrap_or(actual_size);
            appimage::sync_file_range_write(&f, 0, len);
            f.sync_data()
                .map_err(|e| format!("fdatasync failed for reconstructed AppImage: {e}"))?;
            Ok(())
        },
    )?;

    if stats.symlinks != 0
        || stats.copied_files + stats.patched_files + stats.replaced_files != 1
        || stats.total_bytes != target.size
    {
        return Err("AppImage delta manifest did not describe a single target file".into());
    }
    Ok((stats, cloner.ficlone_disabled()))
}
/// Executes a single AppImage staging attempt (either streaming `ocpatch-v1` delta or full
/// streaming download), verifies and warms it with `--version` + `OPENCODE_STAGE_WARM=1`, promotes
/// `stage_dir -> ready_dir`, and writes `staged-linux.json`. Cleans up unconditionally on error.
#[allow(clippy::too_many_arguments)]
pub(super) fn stage_appimage_attempt(
    engine: &Engine,
    stage_root: &Path,
    target_mode: u32,
    uid: u32,
    allow_any_channel: bool,
    found: &Found,
    delta: Option<(&Patch, &Path)>,
    report: Report<'_>,
) -> Result<Staged, String> {
    let updates = &engine.facts.updates;
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage_dir = receipt::create_stage_dir(stage_root, &found.version, seq)?;
    let ready_name = format!("ready-{}-{}-{seq}", found.target.sha256, std::process::id());
    let ready_dir = stage_root.join(&ready_name);
    let mut promoted = false;

    let attempt = (|| -> Result<Staged, String> {
        let stage_vdir = VerifiedDir::open_private_0700(&stage_dir, uid)?;
        let staged_path = stage_dir.join(PAYLOAD_NAME);

        if let Some((patch, base_appimage)) = delta {
            let (stats, ficlone_disabled) = apply_appimage_delta(
                engine,
                &found.version,
                patch,
                &found.target,
                base_appimage,
                &stage_dir,
                &staged_path,
                target_mode,
                report,
            )?;
            stage_vdir.sync().ok();
            receipt::append_stage_log(
                updates,
                &format!(
                    "appimage delta {} ({} B patch vs {} B full; copied={} cloned={} patched={} replaced={} cow_reused={} B written={} B ficlone_disabled={ficlone_disabled})",
                    found.version,
                    patch.size,
                    found.target.size,
                    stats.copied_files,
                    stats.cloned_files,
                    stats.patched_files,
                    stats.replaced_files,
                    stats.cow_reused_bytes,
                    stats.written_bytes,
                ),
            );
        } else {
            let payload_cname = dirfd::entry_name_cstring(OsStr::new(PAYLOAD_NAME), "payload")?;
            let mut file = stage_vdir
                .create_new_file(&payload_cname, 0o600)
                .map_err(|e| format!("could not create staged AppImage: {e}"))?;
            let mut last_flushed: u64 = 0;
            let mut on_chunk = |f: &fs::File, off: u64, len: u64| {
                let end = off.saturating_add(len);
                if end.saturating_sub(last_flushed) >= SYNC_RANGE_STEP {
                    appimage::sync_file_range_write(f, last_flushed, end - last_flushed);
                    last_flushed = end;
                }
            };
            engine.download_target_streaming(
                &found.target,
                &mut file,
                &|done, total| report(StagePhase::Downloading { delta: false }, done, total),
                &mut on_chunk,
            )?;
            file.set_permissions(Permissions::from_mode(target_mode))
                .map_err(|e| format!("could not mark staged AppImage executable: {e}"))?;
            drop(file);
            stage_vdir.sync().ok();
            eprintln!(
                "updater: downloaded {} ({} bytes, SHA-256 {} matches)",
                found.version, found.target.size, found.target.sha256
            );
            receipt::append_stage_log(
                updates,
                &format!("appimage full {} ({} B)", found.version, found.target.size),
            );
            report(StagePhase::Verifying, 0, 0);
        }

        let needs_extract = appimage::verify_version(
            &staged_path,
            &stage_dir,
            &found.version,
            crate::build_channel(),
            allow_any_channel,
        )?;

        if fs::symlink_metadata(&ready_dir).is_ok() {
            return Err(format!("could not promote staged AppImage: {} exists", ready_dir.display()));
        }
        fs::rename(&stage_dir, &ready_dir).map_err(|e| format!("could not promote staged AppImage: {e}"))?;
        promoted = true;
        receipt::ensure_private_dir(&ready_dir, uid)?;
        let meta = receipt::stat_staged_payload(&ready_dir, PAYLOAD_NAME)?;
        let root = (stage_root != updates.as_path()).then(|| stage_root.to_str().map(str::to_owned)).flatten();
        receipt::write_staged_receipt(
            updates,
            &StagedLinux {
                kind: StagedKind::AppImage,
                version: found.version.clone(),
                sha256: found.target.sha256.clone(),
                dir: ready_name.clone(),
                payload: PAYLOAD_NAME.to_owned(),
                root,
                dev: meta.dev,
                ino: meta.ino,
                size: meta.size,
                ctime_nsec: meta.ctime_nsec,
                needs_extract_and_run: needs_extract,
            },
        )?;
        Ok(Staged {
            kind: StagedKind::AppImage,
            version: found.version.clone(),
            dir: ready_dir.clone(),
            path: ready_dir.join(PAYLOAD_NAME),
            sha256: found.target.sha256.clone(),
            meta,
            needs_extract_and_run: needs_extract,
        })
    })();
    if attempt.is_err() {
        fs::remove_dir_all(if promoted { &ready_dir } else { &stage_dir }).ok();
    }
    attempt
}