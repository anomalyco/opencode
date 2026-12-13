//! macOS: team builds update from their channel on Anomaly's release feed. A download is
//! verified (size, SHA-256, code signature, signing team, Gatekeeper) and staged into a `0700`
//! user-owned folder (under `~/Library/Caches/<bundle id>/Updates`, or on the target bundle's
//! own volume when it differs so `renamex_np(RENAME_SWAP)` is always same-volume O(1)). Restart
//! to update and install-on-quit run an O(1) receipt-backed check (`verify_quick`, falling back
//! to full `verify_bundle` on any mismatch) and spawn the staged bundle's own pre-warmed
//! executable as `--apply-update` (`mac/handoff`), returning in milliseconds so the app exits
//! promptly while the native helper waits via `kqueue`, swaps atomically via `RENAME_SWAP`,
//! registers via `LSRegisterURL`, and reopens via `NSWorkspace` without `-n` (preserving any
//! pinned "Keep in Dock" tile). Local dev bundles (`anomaly.opencode-rune.dev`) and bare `cargo`
//! binaries never update. A bundle this user can't replace (translocated, read-only) keeps
//! checking and links to the DMG; `DisableUpdates` in the app's defaults domain turns updates off.

use std::ffi::OsString;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

mod bundle;
mod clone;
pub mod handoff;
mod receipt;

use super::engine::{self, DeltaBase, Engine, Facts};
use super::feed;
use super::platform::{Platform, Report, StagePhase};
use super::protocol::Target;
use self::bundle::{check_replaceable, find_app_bundle, read_plist_identity, swap, unpack_zip, warm_staged_bundle};
use self::receipt::{
    StagedMeta, clear_staged_receipt, current_euid, ensure_private_dir, file_dev, file_id,
    is_private_owned_dir, read_installed_receipt, read_staged_receipt, staged_meta,
    sweep_old_stages, sweep_swap_leftovers, sync_installed_receipt, take_apply_failure,
    write_installed_receipt, write_staged_receipt,
};

pub use self::bundle::{BundleInfo, bundle_info, bundle_root_from_exe, verify_bundle};

/// Channel bundle IDs eligible for team updates (`packages/desktop/src/main/identity.ts`;
/// beta retains its pre-consolidation ID `anomaly.opencode-rune.beta`).
pub const TEAM_BUNDLE_ID: &str = match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
    Some(ch) if matches!(ch.as_bytes(), b"stable") => "ai.opencode.desktop",
    Some(ch) if matches!(ch.as_bytes(), b"beta") => "anomaly.opencode-rune.beta",
    _ => "ai.opencode.desktop.dev",
};

/// Only the bundle the team release feed publishes updates (never local dev builds,
/// `ai.opencode.desktop.local`, or a pull request's). A staged update must carry the running
/// bundle's own id (`verify_bundle`).
pub fn is_updatable_bundle_id(bundle_id: &str) -> bool {
    bundle_id == TEAM_BUNDLE_ID
}
const EXPECTED_SIGNING_TEAM: &str = "5NZ4Q7NXJ4";

/// Whether an administrator turned updates off: `DisableUpdates` in the app's defaults domain,
/// set by a configuration profile (managed preferences) or `defaults write`.
fn updates_disabled_by_policy(bundle_id: &str) -> bool {
    let user = feed::env("USER").unwrap_or_default();
    let domains = [
        bundle_id.to_owned(),
        format!("/Library/Preferences/{bundle_id}"),
        format!("/Library/Managed Preferences/{bundle_id}"),
        format!("/Library/Managed Preferences/{user}/{bundle_id}"),
    ];
    domains.iter().any(|domain| {
        Command::new("/usr/bin/defaults")
            .args(["read", domain, "DisableUpdates"])
            .output()
            .is_ok_and(|out| out.status.success() && matches!(String::from_utf8_lossy(&out.stdout).trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
    })
}

static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
struct Staged {
    version: String,
    dir: PathBuf,
    app: PathBuf,
    sha256: String,
    meta: Option<StagedMeta>,
}

pub struct Mac {
    engine: Engine,
    bundle: BundleInfo,
    exe_rel: PathBuf,
    check_team: Option<String>,
    check_gatekeeper: bool,
    staged: Mutex<Option<Staged>>,
}

fn target_volume_stage_dir(app: &Path) -> Option<PathBuf> {
    let parent = app.parent()?;
    Some(parent.join(format!(".OpenCode-Rune.updates-{}", current_euid())))
}

/// The updater for the running bundle, when it's a team build; `None` keeps it off.
pub fn platform(exe: &Path, build_channel: &str, updates: PathBuf) -> Option<Mac> {
    let exe = exe.canonicalize().ok()?;
    let app = bundle_root_from_exe(&exe)?;
    let exe_rel = exe.strip_prefix(&app).ok()?.to_path_buf();
    let bundle = bundle_info(&app).ok()?;
    if !is_updatable_bundle_id(&bundle.id) {
        return None;
    }
    if updates_disabled_by_policy(&bundle.id) {
        eprintln!("updater: off (DisableUpdates is set for {})", bundle.id);
        return None;
    }
    let service = feed::debug_release_url().unwrap_or_else(|| feed::DEFAULT_SERVICE_URL.to_owned());
    if !feed::allowed_update_url(&service) {
        return None;
    }
    let local_loopback_test = feed::debug_skip_gatekeeper() && feed::loopback(&service) && bundle.team.is_none();
    // Always Anomaly's team, never whichever team signed the running bundle.
    let (check_team, check_gatekeeper) = if local_loopback_test { (None, false) } else { (Some(EXPECTED_SIGNING_TEAM.to_owned()), true) };
    sweep_old_stages(&updates, &updates);
    if let Some(vol_dir) = target_volume_stage_dir(&app) {
        sweep_old_stages(&vol_dir, &updates);
    }
    sweep_swap_leftovers(&app);
    sync_installed_receipt(&updates, &exe, &app.join(&exe_rel));
    let channel = feed::feed_channel_for(&service, build_channel);
    let facts = Facts { version: bundle.version.clone(), channel, service, updates };
    Some(Mac::new(facts, bundle, exe_rel, check_team, check_gatekeeper))
}

impl Mac {
    pub fn new(facts: Facts, bundle: BundleInfo, exe_rel: PathBuf, check_team: Option<String>, check_gatekeeper: bool) -> Self {
        Mac { engine: Engine::new(facts), bundle, exe_rel, check_team, check_gatekeeper, staged: Mutex::new(None) }
    }

    /// Chooses the staging root: when the running `.app` lives on a different volume than
    /// `~/Library/Caches/<id>/Updates` and its parent directory is writable, stages inside a
    /// `0700` user-owned `.OpenCode-Rune.updates-<uid>/` directory on the target volume so
    /// `renamex_np(RENAME_SWAP)` is guaranteed same-volume O(1) with zero `ditto` copy.
    fn stage_root(&self) -> PathBuf {
        let updates = &self.engine.facts.updates;
        std::fs::create_dir_all(updates).ok();
        let Some(app_dev) = file_dev(&self.bundle.path) else { return updates.clone() };
        let Some(updates_dev) = file_dev(updates) else { return updates.clone() };
        if app_dev == updates_dev {
            return updates.clone();
        }
        let Some(parent) = self.bundle.path.parent() else { return updates.clone() };
        if engine::probe_writable_dir(parent).is_err() {
            return updates.clone();
        }
        let Some(vol_dir) = target_volume_stage_dir(&self.bundle.path) else { return updates.clone() };
        match ensure_private_dir(&vol_dir) {
            Ok(()) => vol_dir,
            Err(_) => updates.clone(),
        }
    }

    /// O(1) receipt-backed pre-handoff check: verifies `ready_dir` is `0700` owned by `geteuid()`,
    /// confirms `(dev, ino, size, ctime_nsec)` of the staged `.app` and executable match the
    /// metadata recorded immediately after full `verify_bundle(..., check_gatekeeper = true)` +
    /// `first_run()`, and checks `CFBundleIdentifier` / `CFBundleShortVersionString` by parsing
    /// `Info.plist` natively in Rust (zero subprocesses).
    fn verify_quick(&self, staged: &Staged) -> Result<(), String> {
        let Some(expected) = staged.meta else {
            return Err("staged bundle has no O(1) metadata receipt".to_owned());
        };
        if !is_private_owned_dir(&staged.dir) {
            return Err(format!("staged dir {} is not a private 0700 user-owned directory", staged.dir.display()));
        }
        let actual = staged_meta(&staged.app, &staged.app.join(&self.exe_rel))
            .ok_or_else(|| "could not stat staged bundle or executable".to_owned())?;
        if actual != expected {
            return Err("staged bundle inode, size, or ctime changed since verification".to_owned());
        }
        let (id, version) = read_plist_identity(&staged.app)?;
        if id != self.bundle.id {
            return Err(format!("staged Info.plist bundle ID {id} did not match {}", self.bundle.id));
        }
        if version != staged.version {
            return Err(format!("staged Info.plist version {version} did not match {}", staged.version));
        }
        Ok(())
    }

    fn verify_staged(&self, staged: &Staged, check_gatekeeper: bool) -> Result<(), String> {
        match self.verify_quick(staged) {
            Ok(()) => Ok(()),
            Err(why) => {
                eprintln!("updater: fast receipt check fell back to full verification ({why})");
                verify_bundle(&staged.app, &self.bundle.id, self.check_team.as_deref(), check_gatekeeper)
            }
        }
    }

    /// Swaps the staged bundle in synchronously without opening it.
    pub fn apply(&self) -> Result<(), String> {
        let staged = self.staged.lock().ok().and_then(|mut s| s.take()).ok_or_else(|| "No staged update ready to install.".to_owned())?;
        if let Err(e) = self.verify_staged(&staged, self.check_gatekeeper) {
            clear_staged_receipt(&self.engine.facts.updates);
            std::fs::remove_dir_all(&staged.dir).ok();
            return Err(e);
        }
        swap(&staged.app, &self.bundle.path)?;
        clear_staged_receipt(&self.engine.facts.updates);
        write_installed_receipt(&self.engine.facts.updates, &self.bundle.path.join(&self.exe_rel), &staged.version, &staged.sha256);
        engine::record_installed(&staged.version, &staged.sha256);
        std::fs::remove_dir_all(&staged.dir).ok();
        Ok(())
    }

    /// Verifies the staged bundle (O(1) fast path, falling back to full `verify_bundle` on any
    /// mismatch) and spawns the staged bundle's own pre-warmed executable as detached
    /// `--apply-update`. Returns in milliseconds so the app can quit immediately while the native
    /// helper waits on `kqueue`, swaps via `RENAME_SWAP`, and (when `relaunch`) reopens via
    /// `NSWorkspace` without `-n`.
    fn hand_off(&self, relaunch: bool) -> Result<(), String> {
        rune::marks::mark("update.handoff.start");
        let staged = self
            .staged
            .lock()
            .ok()
            .and_then(|s| s.clone())
            .ok_or_else(|| "No staged update ready to install.".to_owned())?;
        let check_gatekeeper = relaunch && self.check_gatekeeper;
        if let Err(e) = self.verify_staged(&staged, check_gatekeeper) {
            clear_staged_receipt(&self.engine.facts.updates);
            std::fs::remove_dir_all(&staged.dir).ok();
            if let Ok(mut slot) = self.staged.lock() {
                *slot = None;
            }
            return Err(e);
        }
        rune::marks::mark("update.handoff.verified");

        let helper_exe = staged.app.join(&self.exe_rel);
        let args: Vec<OsString> = if relaunch {
            rune::tooling::without_relaunch_drops(std::env::args_os().skip(1).collect())
                .into_iter()
                .filter(|a| !a.to_str().is_some_and(|s| s.starts_with("-psn_")))
                .collect()
        } else {
            Vec::new()
        };

        let mut cmd = Command::new(&helper_exe);
        cmd.arg("--apply-update")
            .arg("--wait")
            .arg(std::process::id().to_string())
            .arg("--dest")
            .arg(&self.bundle.path)
            .arg("--staged")
            .arg(&staged.app)
            .arg("--ready-dir")
            .arg(&staged.dir)
            .arg("--exe-rel")
            .arg(&self.exe_rel)
            .arg("--version")
            .arg(&staged.version)
            .arg("--sha256")
            .arg(&staged.sha256)
            .arg("--updates")
            .arg(&self.engine.facts.updates);
        if relaunch {
            cmd.arg("--relaunch");
            if !handoff::current_app_is_active() {
                cmd.arg("--no-activate");
            }
        }
        cmd.arg("--")
            .args(&args)
            .current_dir("/")
            .env_remove("RUNE_RELAUNCH_AFTER")
            .env_remove("RUNE_INSTANCE_HANDED")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);

        cmd.spawn()
            .map(drop)
            .map_err(|e| format!("could not start the update helper: {e}"))?;
        if let Ok(mut slot) = self.staged.lock() {
            *slot = None;
        }
        rune::marks::mark("update.handoff.spawned");
        Ok(())
    }
}

impl Platform for Mac {
    fn version(&self) -> &str {
        &self.bundle.version
    }

    fn check(&self) -> Result<Option<super::machine::Target>, String> {
        if let Some(r) = read_installed_receipt(&self.engine.facts.updates)
            && file_id(&self.bundle.path.join(&self.exe_rel)) == Some((r.dev, r.ino))
            && r.version != self.bundle.version
        {
            return Ok(Some(super::machine::Target::Installed(r.version)));
        }
        let Some(version) = self.engine.check()? else { return Ok(None) };
        // A bundle this user can't replace (translocated, read-only, another user's) is never
        // overwritten: the update links to the DMG instead.
        if let Err(why) = check_replaceable(&self.bundle.path) {
            eprintln!("updater: {why}; offering the download instead");
            let url = self.engine.artifact_url(&format!("{}-dmg", feed::target_name()));
            return Ok(Some(super::machine::Target::External { version, url }));
        }
        Ok(Some(super::machine::Target::Restart(version)))
    }

    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        let found = self.engine.found().ok_or_else(|| "No update to download".to_owned())?;
        let in_mem = self.staged.lock().ok().and_then(|slot| {
            let st = slot.as_ref()?;
            Some((st.version.clone(), st.sha256.clone(), st.dir.clone(), st.app.clone()))
        });
        if let Some((version, sha256, _, app)) = &in_mem
            && version == &found.version
            && found.matches_sha256(sha256)
            && app.exists()
        {
            return Ok(());
        }
        let mut persisted_base: Option<(String, String, PathBuf)> = None;
        if let Some(r) = read_staged_receipt(&self.engine.facts.updates)
            && let Some(ready_dir) = r.ready_dir(&self.engine.facts.updates)
        {
            let owned_by_active = in_mem.as_ref().is_some_and(|(_, _, dir, _)| *dir == ready_dir);
            if !owned_by_active {
                let verified_app = find_app_bundle(&ready_dir.join("unpacked")).ok().filter(|app| {
                    file_id(&app.join(&self.exe_rel)) == Some((r.exe_dev, r.exe_ino))
                        && verify_bundle(app, &self.bundle.id, self.check_team.as_deref(), self.check_gatekeeper).is_ok()
                        && bundle_info(app).is_ok_and(|info| info.version == r.version)
                });
                match verified_app {
                    Some(app) if found.matches_sha256(&r.sha256) && r.version == found.version => {
                        let meta = ensure_private_dir(&ready_dir)
                            .ok()
                            .and_then(|()| staged_meta(&app, &app.join(&self.exe_rel)))
                            .or_else(|| r.meta());
                        let warm_app = app.clone();
                        let warm_exe_rel = self.exe_rel.clone();
                        let adopted = Staged { version: found.version.clone(), dir: ready_dir.clone(), app, sha256: r.sha256, meta };
                        let prev = self.staged.lock().ok().and_then(|mut slot| slot.replace(adopted));
                        if let Some(prev) = prev && prev.dir != ready_dir {
                            std::fs::remove_dir_all(prev.dir).ok();
                        }
                        // Re-warm AMFI/syspolicyd + Metal PSO cache asynchronously once on adoption:
                        // macOS drops its in-memory vnode execution cache across reboots, so a
                        // post-reboot Restart to Update click would otherwise hit a ~1.3 s cold spike.
                        std::thread::Builder::new()
                            .name("updater-adopt-warm".into())
                            .spawn(move || warm_staged_bundle(&warm_app, &warm_exe_rel))
                            .ok();
                        eprintln!("updater: reused persisted staged bundle {}", found.version);
                        return Ok(());
                    }
                    Some(app) if !found.matches_sha256(&r.sha256) => {
                        persisted_base = Some((r.sha256, r.version, app));
                    }
                    _ => {
                        clear_staged_receipt(&self.engine.facts.updates);
                        std::fs::remove_dir_all(&ready_dir).ok();
                    }
                }
            }
        }
        let preferred_base = in_mem
            .filter(|(_, _, _, app)| app.exists())
            .map(|(version, sha256, _, app)| (sha256, version, app))
            .or(persisted_base);
        let delta_base = preferred_base
            .as_ref()
            .map(|(sha256, version, root)| DeltaBase { sha256, version, root });
        check_replaceable(&self.bundle.path)?;
        let clone_hook: update_delta::CloneFileFn<'_> = &clone::try_clone_regular_file;
        let staged = self.engine.stage_found(&found, delta_base, &self.bundle.path, |target, delta| {
            self.stage_in_dir(&found.version, target, |dir, unpacked| {
                if let Some((patch, source_dir)) = delta {
                    let name = self.bundle.path.file_name().ok_or_else(|| "app bundle has no name".to_owned())?;
                    let app = unpacked.join(name);
                    self.engine.download_and_apply_delta(
                        &found.version,
                        patch,
                        target,
                        source_dir,
                        app.as_path(),
                        Some(clone_hook),
                        report,
                        |app| {
                            verify_bundle(app, &self.bundle.id, self.check_team.as_deref(), self.check_gatekeeper)?;
                            let info = bundle_info(app)?;
                            if info.version != found.version {
                                return Err(format!("reconstructed bundle version {} did not match expected {}", info.version, found.version));
                            }
                            Ok(())
                        },
                    )?;
                    Ok(app)
                } else {
                    self.engine.download_and_unpack_archive(&found.version, target, (dir, unpacked), true, report, unpack_zip)?;
                    let app = find_app_bundle(unpacked)?;
                    report(StagePhase::Verifying, 0, 0);
                    verify_bundle(&app, &self.bundle.id, self.check_team.as_deref(), self.check_gatekeeper)?;
                    Ok(app)
                }
            })
        })?;
        let keep_dir = staged.dir.clone();
        let stage_root = keep_dir.parent().map(Path::to_path_buf);
        let prev = self.staged.lock().ok().and_then(|mut slot| slot.replace(staged));
        if let Some(prev) = prev && prev.dir != keep_dir {
            std::fs::remove_dir_all(prev.dir).ok();
        }
        sweep_old_stages(&self.engine.facts.updates, &self.engine.facts.updates);
        if let Some(root) = stage_root && root != self.engine.facts.updates {
            sweep_old_stages(&root, &self.engine.facts.updates);
        }
        Ok(())
    }

    fn install(&self) -> Result<(), String> {
        self.hand_off(true)
    }

    /// Handled by the detached `--apply-update` helper after this process exits (not `Tx::relaunch`,
    /// which runs `open -n` while the old process is still alive and causes macOS Dock to spawn a
    /// second icon when the app is pinned with "Keep in Dock").
    fn relaunches(&self) -> bool {
        false
    }

    fn supports_install_on_quit(&self) -> bool {
        true
    }

    /// Opt-in install-on-quit (`packages/gui-plugins/src/updater/platform.ts`, `opencode#66501`).
    /// Because Rune swaps the signed bundle directly via its detached helper on quit (no
    /// Squirrel.Mac), turning the setting off mid-session always disarms quit-install cleanly.
    fn installs_on_quit(&self) -> bool {
        super::install_on_quit_enabled()
    }

    fn install_on_quit(&self) {
        if let Err(e) = self.hand_off(false) {
            eprintln!("updater: couldn't install on quit: {e}");
        }
    }

    fn auto_install(&self) -> bool {
        feed::env("OPENCODE_RUNE_AUTO_INSTALL_ON_READY").as_deref() == Some("1")
    }

    fn external(&self) -> bool {
        true
    }

    fn external_install(&self, url: &str) -> Result<(), String> {
        let Some(url) = Engine::preflight_external_url(url)? else {
            return Ok(());
        };
        match Command::new("/usr/bin/open").arg(url).status() {
            Ok(s) if s.success() => Ok(()),
            Ok(s) => Err(format!("Could not open the download (open {s})")),
            Err(e) => Err(format!("Could not open the download: {e}")),
        }
    }

    fn has_staged(&self) -> bool {
        self.staged.lock().ok().is_some_and(|s| s.is_some())
    }

    fn take_last_error(&self) -> Option<String> {
        take_apply_failure(&self.engine.facts.updates)
    }
}

impl Mac {
    /// Creates a fresh `stage-<pid>-<seq>` workspace (on the target volume when it differs from
    /// `updates`), runs `build(dir, unpacked)` to produce the verified `.app` bundle, warms its
    /// executable via `first_run`, enforces `0700` permissions, promotes it to
    /// `ready-<sha256>-<pid>-<seq>`, records `staged-bundle.json` with full O(1) verification
    /// metadata, and cleans up on error.
    fn stage_in_dir(
        &self,
        version: &str,
        target: &Target,
        build: impl FnOnce(&Path, &Path) -> Result<PathBuf, String>,
    ) -> Result<Staged, String> {
        let updates = &self.engine.facts.updates;
        let root = self.stage_root();
        std::fs::create_dir_all(&root).map_err(|e| format!("could not create update dir: {e}"))?;
        let pid = std::process::id();
        let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = root.join(format!("stage-{pid}-{seq}"));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).map_err(|e| format!("could not create stage dir: {e}"))?;
        ensure_private_dir(&dir)?;
        let ready_name = format!("ready-{}-{pid}-{seq}", target.sha256);
        let ready_dir = root.join(&ready_name);
        let mut promoted = false;
        let result = (|| {
            let unpacked = dir.join("unpacked");
            std::fs::create_dir_all(&unpacked).map_err(|e| format!("could not create unpack dir: {e}"))?;
            let app = build(&dir, &unpacked)?;
            warm_staged_bundle(&app, &self.exe_rel);
            let app_rel = app
                .strip_prefix(&dir)
                .map_err(|_| "staged app bundle escaped stage directory".to_owned())?
                .to_path_buf();
            if std::fs::symlink_metadata(&ready_dir).is_ok() {
                return Err(format!("could not promote staged bundle: {} already exists", ready_dir.display()));
            }
            std::fs::rename(&dir, &ready_dir).map_err(|e| format!("could not promote staged bundle: {e}"))?;
            promoted = true;
            ensure_private_dir(&ready_dir)?;
            let ready_app = ready_dir.join(app_rel);
            let meta = staged_meta(&ready_app, &ready_app.join(&self.exe_rel))
                .ok_or_else(|| format!("could not inspect staged bundle {}", ready_app.display()))?;
            write_staged_receipt(updates, &root, &ready_name, meta, version, &target.sha256)?;
            Ok(Staged { version: version.to_owned(), dir: ready_dir.clone(), app: ready_app, sha256: target.sha256.clone(), meta: Some(meta) })
        })();
        if result.is_err() {
            if promoted {
                std::fs::remove_dir_all(&ready_dir).ok();
            } else {
                std::fs::remove_dir_all(&dir).ok();
            }
        }
        result
    }
}