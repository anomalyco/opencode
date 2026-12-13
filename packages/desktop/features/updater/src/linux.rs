//! Linux updater platform:
//! - **Unpacked user installs** (`<prefix>/bin/<slug>` + `install.json`): zero-temp streaming
//!   `ocpatch-v1` delta patching with `FICLONE` CoW reflinks (falling back cleanly on ext4/tmpfs)
//!   or `.tar.zst` unpack, persistent `ready-*` adoption & delta chaining, 1-syscall directory
//!   `RENAME_EXCHANGE`, overlapped `'M'`/`'G'`/`'R'` `--apply-update` handoff, and post-`'R'` XDG
//!   refresh.
//! - **Writable AppImages**: same-volume `ready-*` staging and overlapped `'M'`/`'G'`/`'R'`
//!   `--apply-update` supervisor.
//! - **`.deb` (single & multi-arch), `.rpm`, and non-writable AppImages**: direct package download
//!   link via `xdg-open` (or `gio open`), never elevating.

use std::ffi::{OsStr, OsString};
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

pub mod appimage;
pub mod clone;
pub mod detect;
pub mod dirfd;
pub mod env;
pub mod handoff;
pub mod receipt;
pub mod unpacked;

pub use self::detect::{InstallKind, detect_install, resolve_trusted_binary};
use self::dirfd::VerifiedDir;
use self::receipt::{StagedKind, StagedLinux, StagedMeta};
use super::engine::{DeltaBase, Engine, Facts, Found};
use super::feed;
use super::machine::Target;
use super::platform::{Platform, Report, StagePhase};
use super::protocol::{ArchiveFormat, DEFAULT_SERVICE_URL};

const PAYLOAD_NAME: &str = "update.AppImage";
const SYNC_RANGE_STEP: u64 = 4 * 1024 * 1024;
static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
struct Staged {
    kind: StagedKind,
    version: String,
    dir: PathBuf,
    path: PathBuf,
    sha256: String,
    meta: StagedMeta,
    needs_extract_and_run: bool,
}

pub struct Linux {
    engine: Engine,
    version: String,
    kind: InstallKind,
    target: String,
    launched_extracted: bool,
    staged: Mutex<Option<Staged>>,
    fallback_version: Mutex<Option<String>>,
}

/// The updater for an unpacked user install, AppImage, `.deb` or `.rpm` install on a release
/// channel (or with a debug feed override). Snap, Flatpak, distro packages and bare binaries
/// return `None` (`Disabled`).
pub fn platform(exe: &Path, version: &str, build_channel: &str, updates: PathBuf) -> Option<Linux> {
    if feed::env("SNAP").is_some()
        || feed::env("FLATPAK_ID").is_some()
        || Path::new("/.flatpak-info").exists()
    {
        eprintln!("updater: linux packaged under Snap/Flatpak; updater disabled");
        return None;
    }
    let service = match feed::debug_release_url() {
        Some(url) => url,
        None if build_channel != "local" => DEFAULT_SERVICE_URL.to_owned(),
        None => return None,
    };
    if !feed::allowed_update_url(&service) {
        eprintln!("updater: refusing insecure linux feed URL: {service}");
        return None;
    }
    let kind = detect_install(exe)?;
    let target = format!("{}-{}", feed::target_name(), kind.suffix());
    let launched_extracted = env::launched_extracted();
    eprintln!("updater: linux {} install, following {target}", kind.label());

    receipt::sweep_old_stages(&updates, &updates);
    let uid = dirfd::effective_uid();
    match &kind {
        InstallKind::AppImageInPlace { path, parent_id } => {
            if let Some(parent) = path.parent() {
                let vol_root = parent.join(receipt::target_volume_root_name(uid));
                receipt::sweep_old_stages(&vol_root, &updates);
            }
            receipt::sweep_swap_leftovers(path, *parent_id);
            receipt::sync_installed_receipt(&updates, path, version);
        }
        InstallKind::UnpackedInPlace { root, parent_id } => {
            if let Some(parent) = root.parent() {
                let vol_root = parent.join(receipt::target_volume_root_name(uid));
                receipt::sweep_old_stages(&vol_root, &updates);
            }
            receipt::sweep_swap_leftovers(root, *parent_id);
            let installed_bin = root.join("bin").join(detect::PACKAGE);
            receipt::sync_installed_receipt(&updates, &installed_bin, version);
        }
        InstallKind::AppImageExternal | InstallKind::Deb | InstallKind::Rpm => {}
    }

    let facts = Facts {
        version: version.to_owned(),
        channel: feed::feed_channel(),
        service,
        updates,
    };
    Some(Linux {
        engine: Engine::new(facts),
        version: version.to_owned(),
        kind,
        target,
        launched_extracted,
        staged: Mutex::new(None),
        fallback_version: Mutex::new(None),
    })
}

impl Linux {
    fn is_in_place(&self) -> bool {
        matches!(self.kind, InstallKind::AppImageInPlace { .. } | InstallKind::UnpackedInPlace { .. })
    }

    fn installed_exe_path(&self) -> Option<PathBuf> {
        match &self.kind {
            InstallKind::AppImageInPlace { path, .. } => Some(path.clone()),
            InstallKind::UnpackedInPlace { root, .. } => Some(root.join("bin").join(detect::PACKAGE)),
            InstallKind::AppImageExternal | InstallKind::Deb | InstallKind::Rpm => None,
        }
    }

    fn record_fallback(&self, version: &str) {
        if let Ok(mut slot) = self.fallback_version.lock() {
            *slot = Some(version.to_owned());
        }
    }

    fn clear_fallback(&self) {
        if let Ok(mut slot) = self.fallback_version.lock() {
            *slot = None;
        }
    }

    /// Adopts a persisted verified AppImage `ready-*` directory from `staged-linux.json` across
    /// restarts with `0 B` network I/O when its `(dev, ino, size, ctime_nsec)` still matches.
    fn try_adopt_persisted_appimage(&self, version: &str, expected_sha256: &str) -> Option<Staged> {
        let updates = &self.engine.facts.updates;
        let r = receipt::read_staged_receipt(updates)?;
        if r.kind != StagedKind::AppImage || r.version != version || r.sha256 != expected_sha256 {
            return None;
        }
        let ready_dir = r.ready_dir(updates)?;
        let uid = dirfd::effective_uid();
        if let Err(why) = receipt::verify_ready_meta(&ready_dir, &r.payload, r.meta(), uid) {
            eprintln!("updater: discarding invalid persisted stage ({why})");
            receipt::clear_staged_receipt(updates);
            fs::remove_dir_all(&ready_dir).ok();
            return None;
        }
        let path = ready_dir.join(&r.payload);
        if appimage::validate_appimage_header(&path).is_err() {
            receipt::clear_staged_receipt(updates);
            fs::remove_dir_all(&ready_dir).ok();
            return None;
        }
        eprintln!("updater: reused persisted staged AppImage {version}");
        let meta = r.meta();
        Some(Staged {
            kind: StagedKind::AppImage,
            version: r.version,
            dir: ready_dir,
            path,
            sha256: r.sha256,
            meta,
            needs_extract_and_run: r.needs_extract_and_run,
        })
    }

    fn stage_appimage(
        &self,
        appimage_path: &Path,
        expected_parent: (u64, u64),
        found: &Found,
        report: Report<'_>,
    ) -> Result<(), String> {
        let uid = dirfd::effective_uid();
        let already_in_mem = self.staged.lock().ok().and_then(|slot| {
            let st = slot.as_ref()?;
            (st.kind == StagedKind::AppImage
                && st.version == found.version
                && found.matches_sha256(&st.sha256))
            .then(|| (st.dir.clone(), st.meta))
        });
        if let Some((dir, meta)) = already_in_mem
            && receipt::verify_ready_meta(&dir, PAYLOAD_NAME, meta, uid).is_ok()
        {
            return Ok(());
        }
        if let Some(adopted) = self.try_adopt_persisted_appimage(&found.version, &found.target.sha256) {
            self.clear_fallback();
            let prev = self.staged.lock().ok().and_then(|mut s| s.replace(adopted));
            if let Some(prev) = prev {
                fs::remove_dir_all(prev.dir).ok();
            }
            return Ok(());
        }
        let fail = |e: String| -> String {
            self.record_fallback(&found.version);
            e
        };
        match appimage::check_writable(appimage_path) {
            Ok(parent_id) if parent_id == expected_parent => {}
            Ok(_) => return Err(fail("AppImage parent directory changed since launch".into())),
            Err(e) => return Err(fail(e)),
        }
        let dest_parent = appimage_path.parent().ok_or_else(|| "AppImage has no parent directory".to_owned())?;
        let updates = &self.engine.facts.updates;
        let stage_root = receipt::choose_stage_root(updates, dest_parent, expected_parent, uid).map_err(fail)?;
        let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let stage_dir = receipt::create_stage_dir(&stage_root, &found.version, seq).map_err(fail)?;

        let ready_name = format!("ready-{}-{}-{seq}", found.target.sha256, std::process::id());
        let ready_dir = stage_root.join(&ready_name);
        let allow_any_channel = cfg!(debug_assertions) && feed::loopback(&self.engine.facts.service);
        let target_mode = appimage::sanitize_exec_mode(
            fs::symlink_metadata(appimage_path).map(|m| m.mode()).unwrap_or(0o755),
        );
        let mut promoted = false;

        let stage_result = (|| -> Result<Staged, String> {
            let stage_vdir = VerifiedDir::open_private_0700(&stage_dir, uid)?;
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
            self.engine.download_target_streaming(
                &found.target,
                &mut file,
                &|done, total| report(StagePhase::Downloading { delta: false }, done, total),
                &mut on_chunk,
            )?;
            file.set_permissions(Permissions::from_mode(target_mode))
                .map_err(|e| format!("could not mark staged AppImage executable: {e}"))?;
            drop(file);
            stage_vdir.sync().ok();

            let staged_path = stage_dir.join(PAYLOAD_NAME);
            eprintln!("updater: downloaded {} ({} bytes, SHA-256 {} matches)", found.version, found.target.size, found.target.sha256);
            report(StagePhase::Verifying, 0, 0);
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
            let root = (stage_root != *updates).then(|| stage_root.to_str().map(str::to_owned)).flatten();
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

        match stage_result {
            Ok(staged) => {
                self.finish_stage(staged, &stage_root);
                Ok(())
            }
            Err(e) => {
                if promoted { fs::remove_dir_all(&ready_dir).ok(); } else { fs::remove_dir_all(&stage_dir).ok(); }
                self.record_fallback(&found.version);
                Err(e)
            }
        }
    }

    fn stage_unpacked(
        &self,
        install_root: &Path,
        expected_parent: (u64, u64),
        found: &Found,
        report: Report<'_>,
    ) -> Result<(), String> {
        let uid = dirfd::effective_uid();
        let updates = &self.engine.facts.updates;

        let in_mem = self.staged.lock().ok().and_then(|slot| {
            let st = slot.as_ref()?;
            (st.kind == StagedKind::Unpacked).then(|| st.clone())
        });
        let mut in_mem_base: Option<(String, String, PathBuf)> = None;
        if let Some(st) = &in_mem
            && receipt::verify_ready_unpacked(&st.dir, unpacked::UNPACKED_SUBDIR, detect::PACKAGE, st.meta, uid).is_ok()
        {
            if st.version == found.version && found.matches_sha256(&st.sha256) {
                return Ok(());
            }
            in_mem_base = Some((st.sha256.clone(), st.version.clone(), st.path.clone()));
        }

        let mut persisted_base: Option<(String, String, PathBuf)> = None;
        let mut persisted_ready_dir: Option<PathBuf> = None;
        if let Some(r) = receipt::read_staged_receipt(updates)
            && r.kind == StagedKind::Unpacked
            && let Some(ready_dir) = r.ready_dir(updates)
        {
            let owned_by_in_mem = in_mem.as_ref().is_some_and(|st| st.dir == ready_dir);
            if !owned_by_in_mem {
                match receipt::verify_ready_unpacked(&ready_dir, &r.payload, detect::PACKAGE, r.meta(), uid) {
                    Ok(()) if r.version == found.version && found.matches_sha256(&r.sha256) => {
                        eprintln!("updater: reused persisted staged unpacked install {}", found.version);
                        let meta = r.meta();
                        let adopted = Staged {
                            kind: StagedKind::Unpacked,
                            version: r.version,
                            path: ready_dir.join(&r.payload),
                            dir: ready_dir,
                            sha256: r.sha256,
                            meta,
                            needs_extract_and_run: false,
                        };
                        self.clear_fallback();
                        let prev = self.staged.lock().ok().and_then(|mut s| s.replace(adopted));
                        if let Some(prev) = prev {
                            fs::remove_dir_all(prev.dir).ok();
                        }
                        return Ok(());
                    }
                    Ok(()) => {
                        persisted_base = Some((r.sha256, r.version, ready_dir.join(&r.payload)));
                        persisted_ready_dir = Some(ready_dir);
                    }
                    Err(why) => {
                        eprintln!("updater: discarding invalid persisted unpacked stage ({why})");
                        receipt::clear_staged_receipt(updates);
                        fs::remove_dir_all(&ready_dir).ok();
                    }
                }
            }
        }

        let fail = |e: String| -> String {
            self.record_fallback(&found.version);
            e
        };
        match unpacked::check_writable(install_root) {
            Ok(parent_id) if parent_id == expected_parent => {}
            Ok(_) => return Err(fail("install parent directory changed since launch".into())),
            Err(e) => return Err(fail(e)),
        }
        let dest_parent = install_root.parent().ok_or_else(|| "install directory has no parent directory".to_owned())?;
        let stage_root = receipt::choose_stage_root(updates, dest_parent, expected_parent, uid).map_err(fail)?;
        let preferred_base = in_mem_base.or(persisted_base);
        let delta_base = preferred_base
            .as_ref()
            .map(|(sha256, version, root)| DeltaBase { sha256, version, root });
        let allow_any_channel = cfg!(debug_assertions) && feed::loopback(&self.engine.facts.service);

        if found.target.format != ArchiveFormat::TarZst {
            return Err(fail(format!("release {} does not publish {}", found.version, self.target)));
        }
        // Strip non-zst fallback targets so `stage_found` never treats an AppImage fallback as zip.
        let zst_found = Found { version: found.version.clone(), target: found.target.clone(), fallback: None };
        let stage_res = self.engine.stage_found(&zst_found, delta_base, install_root, |target, delta| {
            let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
            let stage_dir = receipt::create_stage_dir(&stage_root, &found.version, seq)?;
            let unpacked_dir = stage_dir.join(unpacked::UNPACKED_SUBDIR);
            let ready_name = format!("ready-{}-{}-{seq}", target.sha256, std::process::id());
            let ready_dir = stage_root.join(&ready_name);
            let mut promoted = false;

            let attempt = (|| -> Result<Staged, String> {
                let _stage_vdir = VerifiedDir::open_private_0700(&stage_dir, uid)?;
                if let Some((patch, source_dir)) = delta {
                    let cloner = clone::LinuxCloner::new();
                    let clone_hook: update_delta::CloneFileFn<'_> =
                        &|src, dst, mode| cloner.try_clone_for_delta(src, dst, mode);
                    let stats = self.engine.download_and_apply_delta(
                        &found.version,
                        patch,
                        target,
                        source_dir,
                        &unpacked_dir,
                        Some(clone_hook),
                        report,
                        |out_dir| {
                            unpacked::carry_install_receipt(install_root, out_dir)?;
                            unpacked::verify_staged_tree(
                                out_dir,
                                &stage_dir,
                                &found.version,
                                crate::build_channel(),
                                allow_any_channel,
                            )
                        },
                    )?;
                    unpacked::sync_tree_binaries(&unpacked_dir)?;
                    receipt::append_stage_log(
                        updates,
                        &format!(
                            "delta {} ({} B patch vs {} B full; copied={} cloned={} patched={} replaced={} cow_reused={} B written={} B ficlone_disabled={})",
                            found.version,
                            patch.size,
                            target.size,
                            stats.copied_files,
                            stats.cloned_files,
                            stats.patched_files,
                            stats.replaced_files,
                            stats.cow_reused_bytes,
                            stats.written_bytes,
                            cloner.ficlone_disabled(),
                        ),
                    );
                } else {
                    fs::create_dir(&unpacked_dir)
                        .map_err(|e| format!("could not create unpack dir: {e}"))?;
                    fs::set_permissions(&unpacked_dir, Permissions::from_mode(0o755)).ok();
                    self.engine.download_and_unpack_archive(
                        &found.version,
                        target,
                        (&stage_dir, &unpacked_dir),
                        true,
                        report,
                        |_, _| Err("zip archive unsupported for Linux unpacked install".into()),
                    )?;
                    unpacked::carry_install_receipt(install_root, &unpacked_dir)?;
                    report(StagePhase::Verifying, 0, 0);
                    unpacked::verify_staged_tree(
                        &unpacked_dir,
                        &stage_dir,
                        &found.version,
                        crate::build_channel(),
                        allow_any_channel,
                    )?;
                    unpacked::sync_tree_binaries(&unpacked_dir)?;
                    receipt::append_stage_log(
                        updates,
                        &format!("full tar.zst {} ({} B)", found.version, target.size),
                    );
                }

                if fs::symlink_metadata(&ready_dir).is_ok() {
                    return Err(format!("could not promote staged update: {} exists", ready_dir.display()));
                }
                fs::rename(&stage_dir, &ready_dir)
                    .map_err(|e| format!("could not promote staged update: {e}"))?;
                promoted = true;
                receipt::ensure_private_dir(&ready_dir, uid)?;
                let meta = receipt::stat_staged_unpacked_bin(
                    &ready_dir,
                    unpacked::UNPACKED_SUBDIR,
                    detect::PACKAGE,
                )?;
                let root_opt = (stage_root != *updates)
                    .then(|| stage_root.to_str().map(str::to_owned))
                    .flatten();
                receipt::write_staged_receipt(updates, &StagedLinux {
                    kind: StagedKind::Unpacked, version: found.version.clone(), sha256: target.sha256.clone(),
                    dir: ready_name.clone(), payload: unpacked::UNPACKED_SUBDIR.to_owned(), root: root_opt,
                    dev: meta.dev, ino: meta.ino, size: meta.size, ctime_nsec: meta.ctime_nsec,
                    needs_extract_and_run: false,
                })?;
                Ok(Staged {
                    kind: StagedKind::Unpacked, version: found.version.clone(), dir: ready_dir.clone(),
                    path: ready_dir.join(unpacked::UNPACKED_SUBDIR), sha256: target.sha256.clone(), meta,
                    needs_extract_and_run: false,
                })
            })();
            if attempt.is_err() {
                fs::remove_dir_all(if promoted { &ready_dir } else { &stage_dir }).ok();
            }
            attempt
        });

        match stage_res {
            Ok(staged) => {
                let keep_dir = staged.dir.clone();
                self.finish_stage(staged, &stage_root);
                if let Some(old_dir) = persisted_ready_dir
                    && old_dir != keep_dir
                {
                    fs::remove_dir_all(old_dir).ok();
                }
                Ok(())
            }
            Err(e) => {
                self.record_fallback(&found.version);
                Err(e)
            }
        }
    }

    fn finish_stage(&self, staged: Staged, stage_root: &Path) {
        self.clear_fallback();
        let keep_dir = staged.dir.clone();
        let prev = self.staged.lock().ok().and_then(|mut slot| slot.replace(staged));
        if let Some(prev) = prev
            && prev.dir != keep_dir
        {
            fs::remove_dir_all(prev.dir).ok();
        }
        let updates = &self.engine.facts.updates;
        receipt::sweep_old_stages(updates, updates);
        if stage_root != updates.as_path() {
            receipt::sweep_old_stages(stage_root, updates);
        }
    }

    fn hand_off(&self, relaunch: bool) -> Result<(), String> {
        rune::marks::mark("update.handoff.start");
        let (dest, expected_parent, unpacked_bin_name) = match &self.kind {
            InstallKind::AppImageInPlace { path, parent_id } => (path.as_path(), *parent_id, None),
            InstallKind::UnpackedInPlace { root, parent_id } => {
                (root.as_path(), *parent_id, Some(detect::PACKAGE))
            }
            InstallKind::AppImageExternal | InstallKind::Deb | InstallKind::Rpm => {
                return Err("Linux builds update from a download".to_owned());
            }
        };
        let staged = self
            .staged
            .lock()
            .ok()
            .and_then(|s| s.clone())
            .ok_or_else(|| "No staged update ready to install.".to_owned())?;

        let uid = dirfd::effective_uid();
        let invalidate = |reason: String| -> Result<(), String> {
            receipt::clear_staged_receipt(&self.engine.facts.updates);
            fs::remove_dir_all(&staged.dir).ok();
            if let Ok(mut slot) = self.staged.lock() {
                *slot = None;
            }
            if relaunch {
                self.record_fallback(&staged.version);
            }
            Err(reason)
        };

        let current_parent = if unpacked_bin_name.is_some() {
            match unpacked::check_writable(dest) {
                Ok(id) if id == expected_parent => id,
                Ok(_) => return invalidate("install parent directory changed since launch".into()),
                Err(e) => return invalidate(e),
            }
        } else {
            match appimage::check_writable(dest) {
                Ok(id) if id == expected_parent => id,
                Ok(_) => return invalidate("AppImage parent directory changed since launch".into()),
                Err(e) => return invalidate(e),
            }
        };

        if let Some(bin_name) = unpacked_bin_name {
            let subdir = staged.path.file_name().and_then(|n| n.to_str()).unwrap_or(unpacked::UNPACKED_SUBDIR);
            if let Err(e) = receipt::verify_ready_unpacked(&staged.dir, subdir, bin_name, staged.meta, uid) {
                return invalidate(e);
            }
        } else {
            let payload_name = staged.path.file_name().and_then(|n| n.to_str()).unwrap_or(PAYLOAD_NAME);
            if let Err(e) = receipt::verify_ready_meta(&staged.dir, payload_name, staged.meta, uid) {
                return invalidate(e);
            }
        }
        rune::marks::mark("update.handoff.verified");

        let args: Vec<OsString> = if relaunch {
            rune::tooling::without_relaunch_drops(std::env::args_os().skip(1).collect())
        } else {
            Vec::new()
        };
        let extract_and_run =
            unpacked_bin_name.is_none() && (self.launched_extracted || staged.needs_extract_and_run);

        if let Err(e) = handoff::spawn_supervisor(
            dest,
            &staged.path,
            &staged.dir,
            current_parent,
            staged.meta,
            &staged.version,
            &staged.sha256,
            &self.engine.facts.updates,
            relaunch,
            extract_and_run,
            unpacked_bin_name,
            &args,
        ) {
            if relaunch {
                self.record_fallback(&staged.version);
            }
            return Err(e);
        }

        if let Ok(mut slot) = self.staged.lock() {
            *slot = None;
        }
        rune::marks::mark("update.handoff.spawned");
        Ok(())
    }
}

impl Platform for Linux {
    fn version(&self) -> &str {
        &self.version
    }

    fn check(&self) -> Result<Option<Target>, String> {
        if let Some(exe_path) = self.installed_exe_path()
            && let Some(r) = receipt::read_installed_receipt(&self.engine.facts.updates)
            && receipt::file_id(&exe_path) == Some((r.dev, r.ino))
            && r.version != self.version
        {
            return Ok(Some(Target::Installed(r.version)));
        }
        let appimage_fallback = format!("{}-appimage", feed::target_name());
        let found = if matches!(self.kind, InstallKind::UnpackedInPlace { .. }) {
            self.engine.check_targets(&[&self.target, &appimage_fallback])?
        } else {
            self.engine.check_target(&self.target)?
        };
        let Some(found) = found else { return Ok(None) };
        let download_target = if matches!(self.kind, InstallKind::UnpackedInPlace { .. })
            && found.target.format != ArchiveFormat::TarZst
        {
            appimage_fallback.as_str()
        } else {
            self.target.as_str()
        };
        let external = || Target::External {
            version: found.version.clone(),
            url: self.engine.artifact_url(download_target),
        };
        if matches!(self.kind, InstallKind::UnpackedInPlace { .. })
            && found.target.format != ArchiveFormat::TarZst
        {
            eprintln!("updater: manifest for {} has no {}; offering download link ({download_target})", found.version, self.target);
            return Ok(Some(external()));
        }
        if !self.is_in_place() {
            return Ok(Some(external()));
        }
        let failed_same = self
            .fallback_version
            .lock()
            .ok()
            .is_some_and(|slot| slot.as_deref() == Some(found.version.as_str()));
        if failed_same {
            return Ok(Some(external()));
        }
        match &self.kind {
            InstallKind::AppImageInPlace { path, parent_id } => match appimage::check_writable(path) {
                Ok(cur) if cur == *parent_id => Ok(Some(Target::Restart(found.version))),
                Ok(_) => {
                    eprintln!("updater: AppImage parent directory for {} changed; offering download link", path.display());
                    Ok(Some(external()))
                }
                Err(why) => {
                    eprintln!("updater: AppImage at {} is not writable ({why}); offering download link", path.display());
                    Ok(Some(external()))
                }
            },
            InstallKind::UnpackedInPlace { root, parent_id } => match unpacked::check_writable(root) {
                Ok(cur) if cur == *parent_id => Ok(Some(Target::Restart(found.version))),
                Ok(_) => {
                    eprintln!("updater: install parent directory for {} changed; offering download link", root.display());
                    Ok(Some(external()))
                }
                Err(why) => {
                    eprintln!("updater: unpacked install at {} is not writable ({why}); offering download link", root.display());
                    Ok(Some(external()))
                }
            },
            InstallKind::AppImageExternal | InstallKind::Deb | InstallKind::Rpm => Ok(Some(external())),
        }
    }

    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        let found = self.engine.found().ok_or_else(|| "No update to download".to_owned())?;
        match &self.kind {
            InstallKind::AppImageInPlace { path, parent_id } => {
                self.stage_appimage(path, *parent_id, &found, report)
            }
            InstallKind::UnpackedInPlace { root, parent_id } => {
                self.stage_unpacked(root, *parent_id, &found, report)
            }
            InstallKind::AppImageExternal | InstallKind::Deb | InstallKind::Rpm => {
                Err("Linux builds update from a download".to_owned())
            }
        }
    }

    fn install(&self) -> Result<(), String> { self.hand_off(true) }
    fn relaunches(&self) -> bool { false }
    fn supports_install_on_quit(&self) -> bool { self.is_in_place() }
    fn installs_on_quit(&self) -> bool { self.is_in_place() && super::install_on_quit_enabled() }

    fn install_on_quit(&self) {
        if self.is_in_place()
            && let Err(e) = self.hand_off(false)
        {
            eprintln!("updater: couldn't install on quit: {e}");
        }
    }

    fn external(&self) -> bool { true }
    fn external_install(&self, url: &str) -> Result<(), String> { detect::open_external_url(url) }
    fn fallback_download_url(&self) -> Option<String> {
        if !self.is_in_place() { return None; }
        let use_appimage = matches!(self.kind, InstallKind::UnpackedInPlace { .. })
            && self.engine.found().is_some_and(|f| f.target.format != ArchiveFormat::TarZst);
        let slug = if use_appimage { format!("{}-appimage", feed::target_name()) } else { self.target.clone() };
        Some(self.engine.artifact_url(&slug))
    }
    fn has_staged(&self) -> bool { self.staged.lock().ok().is_some_and(|s| s.is_some()) }
    fn take_last_error(&self) -> Option<String> { receipt::take_apply_failure(&self.engine.facts.updates) }
}