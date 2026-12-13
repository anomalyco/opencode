//! Linux: writable AppImages update in-app via same-volume `ready-*` staging and the overlapped
//! `'M'`/`'G'`/`'R'` `--apply-update` supervisor; `.deb` (single & multi-arch), `.rpm`, and
//! non-writable AppImages offer the direct package download link via `xdg-open` (or `gio open`),
//! never elevating.

use std::ffi::{OsStr, OsString};
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

pub mod appimage;
pub mod detect;
pub mod dirfd;
pub mod env;
pub mod handoff;
pub mod receipt;

pub use self::detect::{InstallKind, detect_install, resolve_trusted_binary};
use self::dirfd::VerifiedDir;
use self::receipt::{StagedLinux, StagedMeta};
use super::engine::{Engine, Facts};
use super::feed;
use super::machine::Target;
use super::platform::{Platform, Report, StagePhase};
use super::protocol::DEFAULT_SERVICE_URL;

const PAYLOAD_NAME: &str = "update.AppImage";
const SYNC_RANGE_STEP: u64 = 4 * 1024 * 1024;
static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
struct Staged {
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

/// The updater for an AppImage, `.deb` or `.rpm` install on a release channel (or with a debug
/// feed override). Snap, Flatpak, distro packages and bare binaries return `None` (`Disabled`).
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
    if let InstallKind::AppImageInPlace { path: ref appimage_path, parent_id } = kind {
        if let Some(parent) = appimage_path.parent() {
            let vol_root = parent.join(receipt::target_volume_root_name(dirfd::effective_uid()));
            receipt::sweep_old_stages(&vol_root, &updates);
        }
        receipt::sweep_swap_leftovers(appimage_path, parent_id);
        receipt::sync_installed_receipt(&updates, appimage_path, version);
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
    fn appimage_target(&self) -> Option<(&Path, (u64, u64))> {
        match &self.kind {
            InstallKind::AppImageInPlace { path, parent_id } => Some((path.as_path(), *parent_id)),
            InstallKind::AppImageExternal | InstallKind::Deb | InstallKind::Rpm => None,
        }
    }

    fn appimage_path(&self) -> Option<&Path> {
        self.appimage_target().map(|(path, _)| path)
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

    /// Adopts a persisted verified `ready-*` directory from `staged-linux.json` across restarts
    /// with `0 B` network I/O when its `(dev, ino, size, ctime_nsec)` and `0700` dir still match.
    fn try_adopt_persisted(&self, version: &str, expected_sha256: &str) -> Option<Staged> {
        let updates = &self.engine.facts.updates;
        let r = receipt::read_staged_receipt(updates)?;
        let ready_dir = r.ready_dir(updates)?;
        let uid = dirfd::effective_uid();
        if r.version != version || r.sha256 != expected_sha256 {
            return None;
        }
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
            version: r.version,
            dir: ready_dir,
            path,
            sha256: r.sha256,
            meta,
            needs_extract_and_run: r.needs_extract_and_run,
        })
    }

    fn hand_off(&self, relaunch: bool) -> Result<(), String> {
        rune::marks::mark("update.handoff.start");
        let (appimage_path, expected_parent) = self
            .appimage_target()
            .ok_or_else(|| "Linux builds update from a download".to_owned())?;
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

        let current_parent = match appimage::check_writable(appimage_path) {
            Ok(id) if id == expected_parent => id,
            Ok(_) => return invalidate("AppImage parent directory changed since launch".into()),
            Err(e) => return invalidate(e),
        };
        let payload_name = staged.path.file_name().and_then(|n| n.to_str()).unwrap_or(PAYLOAD_NAME);
        if let Err(e) = receipt::verify_ready_meta(&staged.dir, payload_name, staged.meta, uid) {
            return invalidate(e);
        }
        rune::marks::mark("update.handoff.verified");

        let args: Vec<OsString> = if relaunch {
            rune::tooling::without_relaunch_drops(std::env::args_os().skip(1).collect())
        } else {
            Vec::new()
        };
        let extract_and_run = self.launched_extracted || staged.needs_extract_and_run;

        if let Err(e) = handoff::spawn_supervisor(
            appimage_path,
            &staged.path,
            &staged.dir,
            current_parent,
            staged.meta,
            &staged.version,
            &staged.sha256,
            &self.engine.facts.updates,
            relaunch,
            extract_and_run,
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
        if let Some(appimage_path) = self.appimage_path()
            && let Some(r) = receipt::read_installed_receipt(&self.engine.facts.updates)
            && receipt::file_id(appimage_path) == Some((r.dev, r.ino))
            && r.version != self.version
        {
            return Ok(Some(Target::Installed(r.version)));
        }
        let Some(found) = self.engine.check_target(&self.target)? else {
            return Ok(None);
        };
        let external = || Target::External {
            version: found.version.clone(),
            url: self.engine.artifact_url(&self.target),
        };
        let Some((appimage_path, expected_parent)) = self.appimage_target() else {
            return Ok(Some(external()));
        };
        let failed_same = self
            .fallback_version
            .lock()
            .ok()
            .is_some_and(|slot| slot.as_deref() == Some(found.version.as_str()));
        if failed_same {
            return Ok(Some(external()));
        }
        match appimage::check_writable(appimage_path) {
            Ok(parent_id) if parent_id == expected_parent => {}
            Ok(_) => {
                eprintln!("updater: AppImage parent directory for {} changed; offering download link", appimage_path.display());
                return Ok(Some(external()));
            }
            Err(why) => {
                eprintln!("updater: AppImage at {} is not writable ({why}); offering download link", appimage_path.display());
                return Ok(Some(external()));
            }
        }
        Ok(Some(Target::Restart(found.version)))
    }

    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        let (appimage_path, expected_parent) = self
            .appimage_target()
            .ok_or_else(|| "Linux builds update from a download".to_owned())?;
        let found = self.engine.found().ok_or_else(|| "No update to download".to_owned())?;
        let uid = dirfd::effective_uid();

        let already_in_mem = self.staged.lock().ok().and_then(|slot| {
            let st = slot.as_ref()?;
            (st.version == found.version && found.matches_sha256(&st.sha256)).then(|| (st.dir.clone(), st.meta))
        });
        if let Some((dir, meta)) = already_in_mem
            && receipt::verify_ready_meta(&dir, PAYLOAD_NAME, meta, uid).is_ok()
        {
            return Ok(());
        }
        if let Some(adopted) = self.try_adopt_persisted(&found.version, &found.target.sha256) {
            self.clear_fallback();
            let prev = self.staged.lock().ok().and_then(|mut s| s.replace(adopted));
            if let Some(prev) = prev {
                fs::remove_dir_all(prev.dir).ok();
            }
            return Ok(());
        }
        match appimage::check_writable(appimage_path) {
            Ok(parent_id) if parent_id == expected_parent => {}
            Ok(_) => {
                self.record_fallback(&found.version);
                return Err("AppImage parent directory changed since launch".into());
            }
            Err(e) => {
                self.record_fallback(&found.version);
                return Err(e);
            }
        }

        let dest_parent = appimage_path.parent().ok_or_else(|| "AppImage has no parent directory".to_owned())?;
        let updates = &self.engine.facts.updates;
        let stage_root = match receipt::choose_stage_root(updates, dest_parent, expected_parent, uid) {
            Ok(r) => r,
            Err(e) => {
                self.record_fallback(&found.version);
                return Err(e);
            }
        };
        let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let stage_dir = match receipt::create_stage_dir(&stage_root, &found.version, seq) {
            Ok(d) => d,
            Err(e) => {
                self.record_fallback(&found.version);
                return Err(e);
            }
        };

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
                self.clear_fallback();
                let keep_dir = staged.dir.clone();
                let prev = self.staged.lock().ok().and_then(|mut slot| slot.replace(staged));
                if let Some(prev) = prev && prev.dir != keep_dir {
                    fs::remove_dir_all(prev.dir).ok();
                }
                receipt::sweep_old_stages(updates, updates);
                if stage_root != *updates {
                    receipt::sweep_old_stages(&stage_root, updates);
                }
                Ok(())
            }
            Err(e) => {
                if promoted { fs::remove_dir_all(&ready_dir).ok(); } else { fs::remove_dir_all(&stage_dir).ok(); }
                self.record_fallback(&found.version);
                Err(e)
            }
        }
    }

    fn install(&self) -> Result<(), String> { self.hand_off(true) }
    fn relaunches(&self) -> bool { false }
    fn supports_install_on_quit(&self) -> bool { self.appimage_path().is_some() }
    fn installs_on_quit(&self) -> bool { self.appimage_path().is_some() && super::install_on_quit_enabled() }

    fn install_on_quit(&self) {
        if self.appimage_path().is_some()
            && let Err(e) = self.hand_off(false)
        {
            eprintln!("updater: couldn't install on quit: {e}");
        }
    }

    fn external(&self) -> bool { true }
    fn external_install(&self, url: &str) -> Result<(), String> { detect::open_external_url(url) }
    fn fallback_download_url(&self) -> Option<String> { self.appimage_path().map(|_| self.engine.artifact_url(&self.target)) }
    fn has_staged(&self) -> bool { self.staged.lock().ok().is_some_and(|s| s.is_some()) }
    fn take_last_error(&self) -> Option<String> { receipt::take_apply_failure(&self.engine.facts.updates) }
}