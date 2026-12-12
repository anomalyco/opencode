//! macOS: team builds update from their channel on Anomaly's release feed. A download is
//! verified (size, SHA-256, code signature, signing team, Gatekeeper) and staged into a private
//! folder under `~/Library/Caches/<bundle id>/Updates` (using APFS copy-on-write cloning and
//! persistent `ready-*` reuse across restarts); Restart to update or quitting with a ready update
//! checks the staged bundle again and swaps it in atomically (the old bundle comes back when the
//! move fails), and Restart to update hands off to a detached non-GUI helper that waits for this
//! process to exit before reopening the swapped bundle via Launch Services without `-n`, so macOS
//! reuses any pinned ("Keep in Dock") Dock tile instead of spawning a second icon. Local dev
//! bundles (`anomaly.opencode-rune.dev`) and bare `cargo` binaries never update. A bundle this
//! user can't replace (translocated, read-only) keeps checking and links to the DMG;
//! `DisableUpdates` in the app's defaults domain turns updates off.

use std::ffi::OsString;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

mod bundle;
mod clone;
mod receipt;

use super::engine::{self, DeltaBase, Engine, Facts};
use super::feed;
use super::platform::{Platform, Report, StagePhase};
use super::protocol::Target;
use self::bundle::{check_replaceable, find_app_bundle, first_run, swap, unpack_zip};
use self::receipt::{
    clear_staged_receipt, file_id, read_installed_receipt, read_staged_receipt, sweep_old_stages,
    sweep_swap_leftovers, sync_installed_receipt, write_installed_receipt, write_staged_receipt,
};

pub use self::bundle::{BundleInfo, bundle_info, bundle_root_from_exe, verify_bundle};

/// Stable uses OpenCode Desktop's production ID (`packages/desktop/src/main/identity.ts`).
pub const TEAM_BUNDLE_ID: &str = if feed::STABLE { "ai.opencode.desktop" } else { "anomaly.opencode-rune" };

/// Only the bundle the team release feed publishes updates (never local dev builds,
/// `anomaly.opencode-rune.dev`, or a pull request's). A staged update must carry the running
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

struct Staged {
    version: String,
    dir: PathBuf,
    app: PathBuf,
    sha256: String,
}

pub struct Mac {
    engine: Engine,
    bundle: BundleInfo,
    exe_rel: PathBuf,
    check_team: Option<String>,
    check_gatekeeper: bool,
    staged: Mutex<Option<Staged>>,
}

/// The updater for the running bundle, when it's a team build; `None` keeps it off.
pub fn platform(exe: &Path, updates: PathBuf) -> Option<Mac> {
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
    sweep_old_stages(&updates);
    sweep_swap_leftovers(&app);
    sync_installed_receipt(&updates, &exe, &app.join(&exe_rel));
    let facts = Facts { version: bundle.version.clone(), channel: feed::feed_channel(), service, updates };
    Some(Mac::new(facts, bundle, exe_rel, check_team, check_gatekeeper))
}

impl Mac {
    pub fn new(facts: Facts, bundle: BundleInfo, exe_rel: PathBuf, check_team: Option<String>, check_gatekeeper: bool) -> Self {
        Mac { engine: Engine::new(facts), bundle, exe_rel, check_team, check_gatekeeper, staged: Mutex::new(None) }
    }

    /// Swaps the staged bundle in, without opening it (`install` spawns the post-exit relaunch
    /// helper). Writes a receipt keyed by the placed executable's `(dev, ino)` into `Updates/`
    /// after `swap` succeeds so the record survives even when `apply` runs after `storage::close()`.
    pub fn apply(&self) -> Result<(), String> {
        self.apply_inner(false)
    }

    fn apply_inner(&self, on_quit: bool) -> Result<(), String> {
        let staged = self.staged.lock().ok().and_then(|mut s| s.take()).ok_or_else(|| "No staged update ready to install.".to_owned())?;
        // On quit, `spctl --assess` already passed during `stage()` and can stall online past
        // `exit_deadline`, so verify bundle ID, `codesign --verify --strict --deep`, and signing
        // team locally; also skip `engine::record_installed` because `storage::close()` has run
        // (`sync_installed_receipt` promotes `installed-bundle.json` on next boot).
        let check_gatekeeper = if on_quit { false } else { self.check_gatekeeper };
        if let Err(e) = verify_bundle(&staged.app, &self.bundle.id, self.check_team.as_deref(), check_gatekeeper) {
            clear_staged_receipt(&self.engine.facts.updates);
            std::fs::remove_dir_all(&staged.dir).ok();
            return Err(e);
        }
        swap(&staged.app, &self.bundle.path)?;
        clear_staged_receipt(&self.engine.facts.updates);
        write_installed_receipt(&self.engine.facts.updates, &self.bundle.path.join(&self.exe_rel), &staged.version, &staged.sha256);
        if !on_quit {
            engine::record_installed(&staged.version, &staged.sha256);
        }
        std::fs::remove_dir_all(&staged.dir).ok();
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
        if let Some(r) = read_staged_receipt(&self.engine.facts.updates) {
            let ready_dir = self.engine.facts.updates.join(&r.dir);
            let owned_by_active = in_mem.as_ref().is_some_and(|(_, _, dir, _)| *dir == ready_dir);
            if !owned_by_active {
                let verified_app = find_app_bundle(&ready_dir.join("unpacked")).ok().filter(|app| {
                    file_id(&app.join(&self.exe_rel)) == Some((r.exe_dev, r.exe_ino))
                        && verify_bundle(app, &self.bundle.id, self.check_team.as_deref(), self.check_gatekeeper).is_ok()
                        && bundle_info(app).is_ok_and(|info| info.version == r.version)
                });
                match verified_app {
                    Some(app) if found.matches_sha256(&r.sha256) && r.version == found.version => {
                        let adopted = Staged { version: found.version.clone(), dir: ready_dir.clone(), app, sha256: r.sha256 };
                        let prev = self.staged.lock().ok().and_then(|mut slot| slot.replace(adopted));
                        if let Some(prev) = prev && prev.dir != ready_dir {
                            std::fs::remove_dir_all(prev.dir).ok();
                        }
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
        let prev = self.staged.lock().ok().and_then(|mut slot| slot.replace(staged));
        if let Some(prev) = prev && prev.dir != keep_dir {
            std::fs::remove_dir_all(prev.dir).ok();
        }
        sweep_old_stages(&self.engine.facts.updates);
        Ok(())
    }

    fn install(&self) -> Result<(), String> {
        self.apply()?;
        self.spawn_relaunch_helper()
    }

    /// Handled by `spawn_relaunch_helper` after this process exits (not `Tx::relaunch`, which
    /// runs `open -n` while the old process is still alive and causes macOS Dock to spawn a
    /// second icon when the app is pinned with "Keep in Dock").
    fn relaunches(&self) -> bool {
        false
    }

    fn supports_install_on_quit(&self) -> bool {
        true
    }

    /// Opt-in install-on-quit (`packages/gui-plugins/src/updater/platform.ts`, `opencode#66501`).
    /// Because Rune swaps the signed bundle directly at quit (no Squirrel.Mac), turning the
    /// setting off mid-session always disarms quit-install cleanly.
    fn installs_on_quit(&self) -> bool {
        super::install_on_quit_enabled()
    }

    fn install_on_quit(&self) {
        if let Err(e) = self.apply_inner(true) {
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
}

/// Detached POSIX shell helper spawned by `Mac::spawn_relaunch_helper`.
///
/// Running `/usr/bin/open -n` while the old app is still alive starts a second concurrent
/// instance while the exiting process still owns any pinned ("Keep in Dock") tile, leaving the
/// updated app stuck on a separate transient Dock icon. Waiting for the exiting PID to terminate
/// and clear Launch Services first, then opening the swapped bundle without `-n`, reuses the
/// existing Dock tile.
const RELAUNCH_HELPER_SCRIPT: &str = r#"pid="$1"
bundle="$2"
shift 2
i=0
while /bin/kill -0 "$pid" 2>/dev/null; do
    i=$((i + 1))
    if [ "$i" -ge 600 ]; then
        exit 0
    fi
    /bin/sleep 0.05
done
if [ -x /usr/bin/lsappinfo ]; then
    j=0
    while /usr/bin/lsappinfo find "pid=$pid" 2>/dev/null | /usr/bin/grep -q "ASN:"; do
        j=$((j + 1))
        if [ "$j" -ge 40 ]; then
            break
        fi
        /bin/sleep 0.05
    done
    # Sweep any stale lease-less (`Hold::Memory`) sibling registered at the same bundle path so
    # `/usr/bin/open "$bundle"` launches the swapped binary instead of activating the old sibling.
    for asn in $(/usr/bin/lsappinfo find "bundlepath=$bundle" 2>/dev/null | /usr/bin/tr ' ' '\n' | /usr/bin/sed -n 's/^\(ASN:[^:"]*\).*/\1/p'); do
        spid=$(/usr/bin/lsappinfo info -only pid "$asn" 2>/dev/null | /usr/bin/sed -n 's/.*pid = \([0-9][0-9]*\).*/\1/p')
        if [ -n "$spid" ] && [ "$spid" != "$$" ]; then
            /bin/kill -TERM "$spid" 2>/dev/null || true
        fi
    done
    k=0
    while /usr/bin/lsappinfo find "bundlepath=$bundle" 2>/dev/null | /usr/bin/grep -q "ASN:"; do
        k=$((k + 1))
        if [ "$k" -ge 40 ]; then
            break
        fi
        /bin/sleep 0.05
    done
fi
/bin/sleep 0.1
attempt=0
while [ "$attempt" -lt 10 ]; do
    if [ "$#" -gt 0 ]; then
        /usr/bin/open --env "RUNE_RELAUNCH_AFTER=$pid" "$bundle" --args "$@" && exit 0
    else
        /usr/bin/open --env "RUNE_RELAUNCH_AFTER=$pid" "$bundle" && exit 0
    fi
    attempt=$((attempt + 1))
    /bin/sleep 0.15
done
"#;

impl Mac {
    /// Creates a fresh `updates/stage-<pid>-<seq>` workspace, runs `build(dir, unpacked)` to
    /// produce the verified `.app` bundle, warms its executable via `first_run`, promotes it to
    /// `updates/ready-<sha256>-<pid>-<seq>`, records `staged-bundle.json`, and cleans up on error.
    fn stage_in_dir(
        &self,
        version: &str,
        target: &Target,
        build: impl FnOnce(&Path, &Path) -> Result<PathBuf, String>,
    ) -> Result<Staged, String> {
        let root = &self.engine.facts.updates;
        std::fs::create_dir_all(root).map_err(|e| format!("could not create update dir: {e}"))?;
        let pid = std::process::id();
        let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = root.join(format!("stage-{pid}-{seq}"));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).map_err(|e| format!("could not create stage dir: {e}"))?;
        let ready_name = format!("ready-{}-{pid}-{seq}", target.sha256);
        let ready_dir = root.join(&ready_name);
        let mut promoted = false;
        let result = (|| {
            let unpacked = dir.join("unpacked");
            std::fs::create_dir_all(&unpacked).map_err(|e| format!("could not create unpack dir: {e}"))?;
            let app = build(&dir, &unpacked)?;
            first_run(&app.join(&self.exe_rel));
            let app_rel = app
                .strip_prefix(&dir)
                .map_err(|_| "staged app bundle escaped stage directory".to_owned())?
                .to_path_buf();
            if std::fs::symlink_metadata(&ready_dir).is_ok() {
                return Err(format!("could not promote staged bundle: {} already exists", ready_dir.display()));
            }
            std::fs::rename(&dir, &ready_dir).map_err(|e| format!("could not promote staged bundle: {e}"))?;
            promoted = true;
            let ready_app = ready_dir.join(app_rel);
            write_staged_receipt(root, &ready_name, &ready_app.join(&self.exe_rel), version, &target.sha256)?;
            Ok(Staged { version: version.to_owned(), dir: ready_dir.clone(), app: ready_app, sha256: target.sha256.clone() })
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

    /// Spawns a detached non-GUI `/bin/sh` helper that waits for this process to exit and leave
    /// Launch Services, then reopens `self.bundle.path` via `/usr/bin/open` without `-n`.
    fn spawn_relaunch_helper(&self) -> Result<(), String> {
        let pid = std::process::id().to_string();
        let args: Vec<OsString> = rune::tooling::without_relaunch_drops(std::env::args_os().skip(1).collect())
            .into_iter()
            .filter(|a| !a.to_str().is_some_and(|s| s.starts_with("-psn_")))
            .collect();
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", RELAUNCH_HELPER_SCRIPT, "opencode-updater-relaunch"])
            .arg(&pid)
            .arg(&self.bundle.path)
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
            .map_err(|e| format!("could not start the relaunch helper: {e}"))
    }
}