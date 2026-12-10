//! Archive download, resumable partial staging, split-CEF linking/APFS-cloning, trust verification,
//! and background bandwidth/priority pacing for [`super::Job`].

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use rune::time::Instant;

use super::{Files, Job, Mode, log};
use crate::background;
use crate::cef_runtime;
use crate::download::{Body, Cut, Pace};
use crate::installer::{self, ENGINE_BUNDLE_NAME, EngineStatus, Fault, Version, err_write};
use crate::source::{self, Artifact, Payload, Release};
use crate::trust::Verifier;
use crate::unpack;

/// An update's bandwidth: 2 MB/s, about a minute for the whole engine.
const BACKGROUND_RATE: u64 = 2_000_000;
/// How often a running quiet download asks the OS whether to pause.
const PAUSE_CHECK: Duration = Duration::from_secs(5);
/// What a launch's fetch leaves free on the disk beyond what the engine needs: 1 GiB.
const LAUNCH_HEADROOM: u64 = 1 << 30;

static STAGING_SEQ: AtomicU64 = AtomicU64::new(1);

impl Job {
    /// Installs `release` into `root`: for a split release, reuses an already-verified CEF
    /// runtime under `<root>/cef/<cef_build>/` and downloads only the lightweight wrapper.
    pub(super) fn install_release(
        &self,
        root: &Path,
        release: &Release,
        active: &mut Option<(PathBuf, u64)>,
        low: &Arc<AtomicBool>,
    ) -> Result<(), Cut> {
        match &release.payload {
            Payload::Combined(artifact) => {
                self.install_engine(root, release.version, artifact, false, (0, artifact.size), active, low)
            }
            Payload::Split { cef, wrapper, fallback } => {
                #[cfg(target_os = "macos")]
                {
                    self.install_macos_split(root, release.version, cef, wrapper, fallback.as_ref(), active, low)
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = fallback;
                    let (mut progress_base, mut progress_total) = (0u64, wrapper.size);
                    if !cef_runtime::is_installed(root, release.version.cef) {
                        progress_total = cef.size.saturating_add(wrapper.size);
                        self.install_cef(root, release.version.cef, cef, (0, progress_total), active, low)?;
                        progress_base = cef.size;
                    } else {
                        log_reusing_cef(release.version.cef, wrapper.size);
                    }
                    self.install_engine(
                        root,
                        release.version,
                        wrapper,
                        true,
                        (progress_base, progress_total),
                        active,
                        low,
                    )
                }
            }
        }
    }

    /// Downloads, verifies, and moves CEF `cef_build` into `<root>/cef/<cef_build>`.
    fn install_cef(
        &self,
        root: &Path,
        cef_build: [u32; 3],
        artifact: &Artifact,
        progress: (u64, u64),
        active: &mut Option<(PathBuf, u64)>,
        low: &Arc<AtomicBool>,
    ) -> Result<(), Cut> {
        let cef_root = cef_runtime::cef_root(root);
        std::fs::create_dir_all(&cef_root).map_err(|e| Cut::Failed(err_write(&e)))?;
        cef_runtime::sweep_unpacking(&cef_root);
        let dest = cef_runtime::cef_dir(root, cef_build);
        if cef_runtime::is_complete(&dest) && source::accepts_cef_install(&dest) {
            return Ok(());
        }
        let name = cef_runtime::format_cef(cef_build);
        let partial = partial_path(&cef_root, &name, &artifact.sha256);
        *active = Some((partial.clone(), artifact.size));
        let staging = staging_path(&cef_root, &name);
        self.install_stage(
            &cef_root,
            &dest,
            &partial,
            &staging,
            cef_runtime::CEF_BUNDLE_NAME,
            artifact,
            progress,
            low,
            || cef_runtime::is_complete(&dest) && source::accepts_cef_install(&dest),
            || cef_runtime::discard(root, cef_build),
            |stage| {
                if !cef_runtime::is_complete(stage) {
                    return Err(Cut::Rejected(Fault::Corrupt));
                }
                #[cfg(windows)]
                unpack::grant_sandbox_rx(&stage.join(cef_runtime::CEF_BUNDLE_NAME))
                    .map_err(|e| Cut::Failed(Fault::Write(format!("sandbox permissions: {e}"))))?;
                Ok(())
            },
        )
    }

    /// macOS split install: downloads and unpacks the small wrapper first so we can check whether
    /// its `CodeResources` seals `Chromium Embedded Framework.framework` before fetching CEF, then
    /// APFS-clones CEF into `Contents/Frameworks/` and verifies the joined `.app` bundle.
    #[cfg(target_os = "macos")]
    #[allow(clippy::too_many_arguments)]
    fn install_macos_split(
        &self,
        root: &Path,
        version: Version,
        cef: &Artifact,
        wrapper: &Artifact,
        fallback: Option<&Artifact>,
        active: &mut Option<(PathBuf, u64)>,
        low: &Arc<AtomicBool>,
    ) -> Result<(), Cut> {
        std::fs::create_dir_all(root).map_err(|e| Cut::Failed(err_write(&e)))?;
        installer::sweep_unpacking(root);
        let dest = root.join(version.to_string());
        let already_installed = || installer::is_complete(&dest) && source::accepts_install(&dest);
        if already_installed() {
            return Ok(());
        }
        let cef_ready = cef_runtime::is_installed(root, version.cef);
        let progress_total = if cef_ready {
            log_reusing_cef(version.cef, wrapper.size);
            wrapper.size
        } else {
            wrapper.size.saturating_add(cef.size)
        };
        let tag = version.to_string();
        let partial = partial_path(root, &tag, &wrapper.sha256);
        *active = Some((partial.clone(), wrapper.size));
        let staging = staging_path(root, &tag);
        self.run_staged_fetch(root, &partial, &staging, wrapper.size, (0, progress_total), || {
            self.fetch_and_unpack(wrapper, &partial, &staging, (0, progress_total), low, false, &mut |_| {})
        })?;

        let app_bundle = staging.join(ENGINE_BUNDLE_NAME);
        if matches!(wrapper.trust, source::Trust::Publisher(_)) && !cef_runtime::seals_framework(&app_bundle) {
            std::fs::remove_dir_all(&staging).ok();
            std::fs::remove_file(&partial).ok();
            if let Some(combined) = fallback {
                log("browser engine: macOS split wrapper does not seal Chromium Embedded Framework.framework; falling back to combined archive");
                return self.install_engine(root, version, combined, false, (0, combined.size), active, low);
            }
            return Err(Cut::Rejected(Fault::Untrusted(installer::Distrust::Unsigned {
                file: ENGINE_BUNDLE_NAME.to_owned(),
            })));
        }

        if !cef_ready
            && let Err(cut) = self.install_cef(root, version.cef, cef, (wrapper.size, progress_total), active, low)
        {
            std::fs::remove_dir_all(&staging).ok();
            return Err(cut);
        }

        let cef_dir = cef_runtime::cef_dir(root, version.cef);
        if let Err(err) = cef_runtime::clone_into_bundle(&cef_dir, &app_bundle) {
            std::fs::remove_dir_all(&staging).ok();
            if matches!(err, Fault::Corrupt) {
                cef_runtime::discard(root, version.cef);
            }
            return Err(Cut::Failed(err));
        }

        self.ctl.report(EngineStatus::Verifying);
        self.keep_pace(low);
        if let Err(err) = crate::trust::verify_bundle(&wrapper.trust, &app_bundle) {
            std::fs::remove_dir_all(&staging).ok();
            std::fs::remove_file(&partial).ok();
            cef_runtime::discard(root, version.cef);
            if let Some(combined) = fallback {
                log(&format!(
                    "browser engine: joined macOS split bundle failed signature verification ({err}); falling back to combined archive"
                ));
                return self.install_engine(root, version, combined, false, (0, combined.size), active, low);
            }
            return Err(Cut::Rejected(err));
        }
        rune::marks::mark("browser.engine.verified");

        if !installer::is_complete(&staging) {
            std::fs::remove_dir_all(&staging).ok();
            std::fs::remove_file(&partial).ok();
            return Err(Cut::Rejected(Fault::Corrupt));
        }
        if let Err(e) = std::fs::write(staging.join(installer::TRUST_MARKER), wrapper.trust.marker(&wrapper.sha256)) {
            std::fs::remove_dir_all(&staging).ok();
            return Err(Cut::Failed(err_write(&e)));
        }
        let done = replace_dest(&dest, &staging, &already_installed, || installer::discard(root, version));
        if done.is_ok() {
            std::fs::remove_file(&partial).ok();
        }
        std::fs::remove_dir_all(&staging).ok();
        done
    }

    /// Downloads, verifies, optionally pairs with cached CEF via hard links on Windows/Linux, and
    /// moves `version` into `<root>/<version>`.
    #[allow(clippy::too_many_arguments)]
    fn install_engine(
        &self,
        root: &Path,
        version: Version,
        artifact: &Artifact,
        split_cef: bool,
        progress: (u64, u64),
        active: &mut Option<(PathBuf, u64)>,
        low: &Arc<AtomicBool>,
    ) -> Result<(), Cut> {
        std::fs::create_dir_all(root).map_err(|e| Cut::Failed(err_write(&e)))?;
        installer::sweep_unpacking(root);
        let dest = root.join(version.to_string());
        if installer::is_complete(&dest) && source::accepts_install(&dest) {
            return Ok(());
        }
        let tag = version.to_string();
        let partial = partial_path(root, &tag, &artifact.sha256);
        *active = Some((partial.clone(), artifact.size));
        let staging = staging_path(root, &tag);
        self.install_stage(
            root,
            &dest,
            &partial,
            &staging,
            ENGINE_BUNDLE_NAME,
            artifact,
            progress,
            low,
            || installer::is_complete(&dest) && source::accepts_install(&dest),
            || installer::discard(root, version),
            |stage| {
                #[cfg(not(target_os = "macos"))]
                if split_cef {
                    let cef_dir = cef_runtime::cef_dir(root, version.cef);
                    cef_runtime::link_into_bundle(&cef_dir, &stage.join(ENGINE_BUNDLE_NAME)).map_err(|err| {
                        if matches!(err, Fault::Corrupt) {
                            cef_runtime::discard(root, version.cef);
                        }
                        Cut::Failed(err)
                    })?;
                }
                #[cfg(target_os = "macos")]
                let _ = split_cef;
                if !installer::is_complete(stage) {
                    return Err(Cut::Rejected(Fault::Corrupt));
                }
                #[cfg(windows)]
                unpack::grant_sandbox_rx(&stage.join(ENGINE_BUNDLE_NAME))
                    .map_err(|e| Cut::Failed(Fault::Write(format!("sandbox permissions: {e}"))))?;
                #[cfg(target_os = "linux")]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let bin = installer::bin_in(stage);
                    for program in [bin.with_file_name("opencode-browser-engine-helper"), bin] {
                        if !program.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o100 != 0) {
                            return Err(Cut::Rejected(Fault::Corrupt));
                        }
                    }
                }
                Ok(())
            },
        )
    }

    fn run_staged_fetch(
        &self,
        parent: &Path,
        partial: &Path,
        staging: &Path,
        size: u64,
        progress: (u64, u64),
        work: impl FnOnce() -> Result<(), Cut>,
    ) -> Result<(), Cut> {
        self.prepare_stage(parent, partial, staging, size)?;
        self.ctl.files(Files::Open);
        let result = work();
        self.ctl.files(Files::Closed);
        if matches!(result, Err(Cut::Failed(Fault::Busy))) && self.follow(partial, size, progress.0, progress.1) {
            std::fs::remove_dir_all(staging).ok();
            return Err(Cut::Stopped);
        }
        if matches!(result, Err(Cut::Rejected(_))) {
            std::fs::remove_file(partial).ok();
        }
        if let Err(cut) = result {
            if !(matches!(cut, Cut::Stopped) && self.ctl.mode().is_none()) {
                std::fs::remove_dir_all(staging).ok();
            }
            return Err(cut);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn install_stage(
        &self,
        parent: &Path,
        dest: &Path,
        partial: &Path,
        staging: &Path,
        bundle_name: &str,
        artifact: &Artifact,
        progress: (u64, u64),
        low: &Arc<AtomicBool>,
        already_installed: impl Fn() -> bool,
        discard_existing: impl FnOnce(),
        finalize: impl FnOnce(&Path) -> Result<(), Cut>,
    ) -> Result<(), Cut> {
        self.run_staged_fetch(parent, partial, staging, artifact.size, progress, || {
            self.fetch_artifact(artifact, partial, staging, bundle_name, progress, low, finalize)
        })?;
        let done = replace_dest(dest, staging, &already_installed, discard_existing);
        if done.is_ok() {
            std::fs::remove_file(partial).ok();
        }
        if !(matches!(done, Err(Cut::Stopped)) && self.ctl.mode().is_none()) {
            std::fs::remove_dir_all(staging).ok();
        }
        done
    }

    #[allow(clippy::too_many_arguments)]
    fn fetch_and_unpack(
        &self,
        artifact: &Artifact,
        partial: &Path,
        staging: &Path,
        (progress_base, progress_total): (u64, u64),
        low: &Arc<AtomicBool>,
        allow_stream_unpack: bool,
        on_file: &mut dyn FnMut(&Path),
    ) -> Result<(), Cut> {
        let mut progress = |downloaded_bytes: u64, _total: u64| {
            self.ctl.report(EngineStatus::Downloading {
                downloaded_bytes: progress_base.saturating_add(downloaded_bytes),
                total_bytes: Some(progress_total),
            });
        };
        let mut checked = Instant::now();
        let mut pace = || self.pace_for(&mut checked, low);
        let mut unpacked = |file: &Path| {
            self.keep_pace(low);
            on_file(file);
        };
        let tar_zst = artifact.url.split('?').next().is_some_and(|u| u.ends_with(".tar.zst"));
        #[cfg(not(target_os = "macos"))]
        if !tar_zst {
            return Err(Cut::Rejected(Fault::Corrupt));
        }
        let mut body = Body::open(&artifact.url, partial, artifact.size, &mut progress, &mut pace, low).map_err(Cut::Failed)?;
        let stream_unpack = allow_stream_unpack && tar_zst && body.resumed_at() == 0;
        if body.resumed_at() > 0 {
            log(&format!(
                "browser engine: the download goes on from {} of {} MB",
                body.resumed_at() / 1_000_000,
                artifact.size.div_ceil(1_000_000),
            ));
        }
        let streamed = if stream_unpack {
            unpack::tar_zst(&mut body, staging, &mut unpacked).map_err(unpack::UnpackError::cut)
        } else {
            std::io::copy(&mut body, &mut std::io::sink())
                .map(|_| ())
                .map_err(|_| Cut::Failed(Fault::Interrupted { have: 0, total: artifact.size }))
        };
        if let Err(cut) = streamed {
            return Err(body.cut().cloned().unwrap_or(cut));
        }
        let sha256 = body.finish()?;
        rune::marks::mark("browser.engine.downloaded");
        self.ctl.report(EngineStatus::Verifying);
        if sha256 != artifact.sha256 {
            return Err(Cut::Rejected(Fault::Corrupt));
        }
        self.keep_pace(low);
        if tar_zst && !stream_unpack {
            let mut archive = std::io::BufReader::new(std::fs::File::open(partial).map_err(|e| Cut::Failed(err_write(&e)))?);
            unpack::tar_zst(&mut archive, staging, &mut unpacked).map_err(unpack::UnpackError::cut)?;
        }
        #[cfg(target_os = "macos")]
        if !tar_zst {
            unzip(partial, staging)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn fetch_artifact(
        &self,
        artifact: &Artifact,
        partial: &Path,
        staging: &Path,
        bundle_name: &str,
        progress: (u64, u64),
        low: &Arc<AtomicBool>,
        finalize: impl FnOnce(&Path) -> Result<(), Cut>,
    ) -> Result<(), Cut> {
        let verifier = Verifier::new(&artifact.trust);
        self.fetch_and_unpack(artifact, partial, staging, progress, low, true, &mut |file| verifier.file(file))?;
        self.keep_pace(low);
        verifier.finish(&staging.join(bundle_name)).map_err(Cut::Rejected)?;
        rune::marks::mark("browser.engine.verified");
        finalize(staging)?;
        std::fs::write(staging.join(installer::TRUST_MARKER), artifact.trust.marker(&artifact.sha256))
            .map_err(|e| Cut::Failed(err_write(&e)))?;
        Ok(())
    }

    fn prepare_stage(&self, parent: &Path, partial: &Path, staging: &Path, size: u64) -> Result<(), Cut> {
        let have = std::fs::metadata(partial).map_or(0, |m| m.len()).min(size);
        let need = (size - have).saturating_add(size.saturating_mul(3));
        let headroom = if self.ctl.mode() == Some(Mode::Launch) { LAUNCH_HEADROOM } else { 0 };
        if let Some(free) = background::free_space(parent).filter(|&free| free < need.saturating_add(headroom)) {
            return Err(Cut::Failed(Fault::NoSpace { need, free }));
        }
        std::fs::remove_dir_all(staging).ok();
        std::fs::create_dir_all(staging).map_err(|e| Cut::Failed(err_write(&e)))
    }

    fn pace_for(&self, checked: &mut Instant, low: &Arc<AtomicBool>) -> Pace {
        let Some(mode) = self.ctl.mode() else { return Pace::Stop };
        self.pace_thread(mode, true, low);
        if mode == Mode::Urgent {
            return Pace::Full;
        }
        if checked.elapsed() >= PAUSE_CHECK {
            *checked = Instant::now();
            if background::pause_reason(mode == Mode::Update).is_some() {
                return Pace::Stop;
            }
        }
        if mode == Mode::Update { Pace::Limit(BACKGROUND_RATE) } else { Pace::Quiet }
    }

    pub(super) fn pace_thread(&self, mode: Mode, working: bool, low: &AtomicBool) {
        let want = match mode {
            Mode::Urgent => false,
            Mode::Launch => true,
            Mode::Update => working,
        };
        if low.swap(want, Ordering::Relaxed) != want {
            background::set_background_priority(want);
        }
    }

    fn keep_pace(&self, low: &AtomicBool) {
        if let Some(mode) = self.ctl.mode() {
            self.pace_thread(mode, true, low);
        }
    }
}

fn log_reusing_cef(cef: [u32; 3], wrapper_bytes: u64) {
    log(&format!(
        "browser engine: reusing installed CEF {} (downloading {} KB wrapper)",
        cef_runtime::format_cef(cef),
        wrapper_bytes.div_ceil(1_000),
    ));
}

#[cfg(target_os = "macos")]
fn unzip(archive: &Path, staging: &Path) -> Result<(), Cut> {
    let ok = std::process::Command::new("/usr/bin/ditto")
        .args(["-x", "-k"])
        .arg(archive)
        .arg(staging)
        .status()
        .is_ok_and(|s| s.success());
    if ok { Ok(()) } else { Err(Cut::Rejected(Fault::Corrupt)) }
}

fn partial_path(parent: &Path, tag: &str, sha256: &str) -> PathBuf {
    parent.join(format!(".{tag}-{}.part", &sha256[..16]))
}

fn staging_path(parent: &Path, tag: &str) -> PathBuf {
    parent.join(format!(".{tag}.staging-{}-{}", std::process::id(), STAGING_SEQ.fetch_add(1, Ordering::Relaxed)))
}

fn replace_dest(
    dest: &Path,
    staging: &Path,
    already_installed: &impl Fn() -> bool,
    discard_existing: impl FnOnce(),
) -> Result<(), Cut> {
    if std::fs::symlink_metadata(dest).is_ok() && !already_installed() {
        if installer::is_reparse_or_symlink(dest) {
            return Err(Cut::Failed(Fault::Write("refusing to replace a link at the engine install path".into())));
        }
        discard_existing();
    }
    match std::fs::rename(staging, dest) {
        Ok(()) => Ok(()),
        Err(_) if already_installed() => Ok(()),
        Err(e) => Err(Cut::Failed(err_write(&e))),
    }
}