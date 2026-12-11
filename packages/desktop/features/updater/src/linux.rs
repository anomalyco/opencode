//! Linux: writable AppImages update in-app from the release feed; `.deb`, `.rpm`, and
//! non-writable AppImages offer the direct package download link via `xdg-open`, never elevating.
//!
//! - **Writable AppImage** (`$APPIMAGE` is an absolute regular file owned by this user in a
//!   writable parent directory): downloads `linux-<arch>-appimage` into a private `0700` stage
//!   directory, verifies exact size, SHA-256, and `--appimage-extract-and-run --version`, swaps
//!   atomically in place via a sibling temp file, and relaunches via a detached helper (or swaps
//!   on quit when "Install updates on quit" is enabled). Falls back to the direct HTTPS download
//!   link if staging or installation fails.
//! - **Non-writable AppImage, `.deb`, `.rpm`**: checks the release feed for `linux-<arch>-<format>`
//!   and reports `Target::External` (`download-required`), opening the HTTPS download URL.
//! - **Snap, Flatpak, distro/bare binaries**: returns `None` (`Disabled`).

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

mod appimage;
mod dirfd;

use super::engine::{self, Engine, Facts};
use super::feed;
use super::machine::Target;
use super::platform::{Platform, Report, StagePhase};
use super::protocol::DEFAULT_SERVICE_URL;

/// What the `.deb` and `.rpm` install as (`apps/desktop/scripts/package-linux.sh`).
const PACKAGE: &str = if feed::STABLE { "opencode" } else { "opencode-rune" };
const PACKAGED_EXE: &str = if feed::STABLE { "/usr/bin/opencode" } else { "/usr/bin/opencode-rune" };

#[derive(Clone, Debug, PartialEq, Eq)]
enum InstallKind {
    /// Writable regular AppImage at `$APPIMAGE`: supports full in-app stage, swap, and relaunch.
    /// Stores the verified parent directory `(dev, ino)` recorded at launch.
    AppImageInPlace { path: PathBuf, parent_id: (u64, u64) },
    /// Non-writable or symlinked AppImage: offers the direct HTTPS AppImage download link.
    AppImageExternal,
    Deb,
    Rpm,
}

impl InstallKind {
    fn suffix(&self) -> &'static str {
        match self {
            InstallKind::AppImageInPlace { .. } | InstallKind::AppImageExternal => "appimage",
            InstallKind::Deb => "deb",
            InstallKind::Rpm => "rpm",
        }
    }

    fn label(&self) -> &'static str {
        match self {
            InstallKind::AppImageInPlace { .. } => "AppImage (in-place)",
            InstallKind::AppImageExternal => "AppImage (download link)",
            InstallKind::Deb => "Deb (download link)",
            InstallKind::Rpm => "Rpm (download link)",
        }
    }
}

struct Staged {
    version: String,
    dir: PathBuf,
    path: PathBuf,
    sha256: String,
}

pub struct Linux {
    engine: Engine,
    version: String,
    kind: InstallKind,
    /// The release target this install follows (`linux-x64-appimage`, `linux-x64-deb`, ...).
    target: String,
    staged: Mutex<Option<Staged>>,
    /// Release version whose in-app stage or install failed, so subsequent checks offer the direct
    /// HTTPS download link instead of looping back into a failing stage.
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
    eprintln!("updater: linux {} install, following {target}", kind.label());
    appimage::sweep_old_stages(&updates);
    if let InstallKind::AppImageInPlace { path: ref appimage_path, parent_id } = kind {
        appimage::sweep_swap_leftovers(appimage_path, parent_id);
        appimage::sync_installed_receipt(&updates, appimage_path, version);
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
        staged: Mutex::new(None),
        fallback_version: Mutex::new(None),
    })
}

fn detect_install(exe: &Path) -> Option<InstallKind> {
    if let Some(raw) = feed::env("APPIMAGE") {
        let path = PathBuf::from(&raw);
        if !path.is_absolute() || raw.contains('\0') || !path.is_file() {
            eprintln!("updater: ignoring invalid APPIMAGE path: {raw:?}");
            return None;
        }
        return match appimage::check_writable(&path) {
            Ok(parent_id) => Some(InstallKind::AppImageInPlace { path, parent_id }),
            Err(why) => {
                eprintln!(
                    "updater: AppImage at {} is not writable ({why}); using download link",
                    path.display()
                );
                Some(InstallKind::AppImageExternal)
            }
        };
    }
    let canonical = exe.canonicalize().ok();
    let is_packaged =
        exe == Path::new(PACKAGED_EXE) || canonical.as_deref() == Some(Path::new(PACKAGED_EXE));
    if !is_packaged {
        return None;
    }
    if Path::new(&format!("/var/lib/dpkg/info/{PACKAGE}.list")).is_file() {
        return Some(InstallKind::Deb);
    }
    let rpm_bin = Path::new("/usr/bin/rpm");
    if rpm_bin.is_file() {
        let rpm = Command::new(rpm_bin)
            .args(["-q", "--quiet", PACKAGE])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if rpm.is_ok_and(|s| s.success()) {
            return Some(InstallKind::Rpm);
        }
    }
    None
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

    /// Re-verifies the staged AppImage's SHA-256 while streaming into a sibling temp file and
    /// atomically swaps it into `$APPIMAGE`. When `on_quit` is true, skips `storage::write_json`
    /// (since `storage::close()` may already be running) and relies on the installed receipt
    /// promoted on next launch.
    fn apply_inner(&self, on_quit: bool) -> Result<(), String> {
        let (appimage_path, expected_parent) = self
            .appimage_target()
            .ok_or_else(|| "Linux builds update from a download".to_owned())?;
        let staged = self
            .staged
            .lock()
            .ok()
            .and_then(|mut s| s.take())
            .ok_or_else(|| "No staged update ready to install.".to_owned())?;
        let swap_result = (|| -> Result<(), String> {
            let current_parent = appimage::check_writable(appimage_path)?;
            if current_parent != expected_parent {
                return Err("AppImage parent directory changed since launch".into());
            }
            appimage::swap_atomic(&staged.path, appimage_path, &staged.sha256, expected_parent)
        })();
        if let Err(e) = swap_result {
            fs::remove_dir_all(&staged.dir).ok();
            if !on_quit {
                self.record_fallback(&staged.version);
            }
            return Err(e);
        }
        appimage::write_installed_receipt(
            &self.engine.facts.updates,
            appimage_path,
            &staged.version,
            &staged.sha256,
        );
        if !on_quit {
            engine::record_installed(&staged.version, &staged.sha256);
        }
        fs::remove_dir_all(&staged.dir).ok();
        Ok(())
    }
}

impl Platform for Linux {
    fn version(&self) -> &str {
        &self.version
    }

    fn check(&self) -> Result<Option<Target>, String> {
        if let Some(appimage_path) = self.appimage_path()
            && let Some(r) = appimage::read_installed_receipt(&self.engine.facts.updates)
            && appimage::file_id(appimage_path) == Some((r.dev, r.ino))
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
                eprintln!(
                    "updater: AppImage parent directory for {} changed; offering download link",
                    appimage_path.display()
                );
                return Ok(Some(external()));
            }
            Err(why) => {
                eprintln!(
                    "updater: AppImage at {} is not writable ({why}); offering download link",
                    appimage_path.display()
                );
                return Ok(Some(external()));
            }
        }
        Ok(Some(Target::Restart(found.version)))
    }

    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        let (appimage_path, expected_parent) = self
            .appimage_target()
            .ok_or_else(|| "Linux builds update from a download".to_owned())?;
        let found = self
            .engine
            .found()
            .ok_or_else(|| "No update to download".to_owned())?;
        let already_staged = self.staged.lock().ok().and_then(|slot| {
            let st = slot.as_ref()?;
            found.matches_sha256(&st.sha256).then(|| st.path.clone())
        });
        if already_staged.is_some_and(|p| p.is_file()) {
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
        let stage_dir = match appimage::create_stage_dir(&self.engine.facts.updates, &found.version) {
            Ok(dir) => dir,
            Err(e) => {
                self.record_fallback(&found.version);
                return Err(e);
            }
        };
        let staged_path = stage_dir.join("update.AppImage");
        let allow_any_channel =
            cfg!(debug_assertions) && feed::loopback(&self.engine.facts.service);
        let stage_result = (|| -> Result<Staged, String> {
            self.engine.download_target(&found.target, &staged_path, &|done, total| {
                report(StagePhase::Downloading { delta: false }, done, total);
            })?;
            eprintln!(
                "updater: downloaded {} ({} bytes, SHA-256 {} matches)",
                found.version, found.target.size, found.target.sha256
            );
            fs::set_permissions(&staged_path, fs::Permissions::from_mode(0o755))
                .map_err(|e| format!("could not mark staged AppImage executable: {e}"))?;
            report(StagePhase::Verifying, 0, 0);
            appimage::verify_version(
                &staged_path,
                &stage_dir,
                &found.version,
                &self.engine.facts.channel,
                allow_any_channel,
            )?;
            Ok(Staged {
                version: found.version.clone(),
                dir: stage_dir.clone(),
                path: staged_path,
                sha256: found.target.sha256.clone(),
            })
        })();
        match stage_result {
            Ok(staged) => {
                self.clear_fallback();
                let prev = self.staged.lock().ok().and_then(|mut slot| slot.replace(staged));
                if let Some(prev) = prev {
                    fs::remove_dir_all(prev.dir).ok();
                }
                Ok(())
            }
            Err(e) => {
                fs::remove_dir_all(&stage_dir).ok();
                self.record_fallback(&found.version);
                Err(e)
            }
        }
    }

    fn install(&self) -> Result<(), String> {
        let appimage_path = self
            .appimage_path()
            .ok_or_else(|| "Linux builds update from a download".to_owned())?;
        self.apply_inner(false)?;
        appimage::spawn_relaunch_helper(appimage_path)
    }

    fn supports_install_on_quit(&self) -> bool {
        self.appimage_path().is_some()
    }

    fn installs_on_quit(&self) -> bool {
        self.appimage_path().is_some() && super::install_on_quit_enabled()
    }

    fn install_on_quit(&self) {
        if self.appimage_path().is_none() {
            return;
        }
        if let Err(e) = self.apply_inner(true) {
            eprintln!("updater: couldn't install on quit: {e}");
        }
    }

    fn external(&self) -> bool {
        true
    }

    fn external_install(&self, url: &str) -> Result<(), String> {
        let Some(trimmed) = Engine::preflight_external_url(url)? else {
            return Ok(());
        };
        let opener = ["/usr/bin/xdg-open", "/bin/xdg-open"]
            .into_iter()
            .find(|p| Path::new(p).is_file())
            .unwrap_or("xdg-open");
        let status = Command::new(opener)
            .arg(trimmed)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        match status {
            Ok(s) if s.success() => Ok(()),
            Ok(s) => Err(format!("Could not open the download (xdg-open {s})")),
            Err(e) => Err(format!("Could not open the download: {e}")),
        }
    }

    fn fallback_download_url(&self) -> Option<String> {
        self.appimage_path()
            .map(|_| self.engine.artifact_url(&self.target))
    }
}
