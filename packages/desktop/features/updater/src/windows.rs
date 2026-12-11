//! Windows: a per-user install that replaces itself folder by folder.
//!
//! The install model, which the Windows installer lays out:
//!
//! ```text
//! %LOCALAPPDATA%\Programs\OpenCode Rune\            the install root: Start menu shortcut,
//!   opencode-desktop.exe                            taskbar pin, toast activator and
//!                                                   uninstall entry all point in here
//! %LOCALAPPDATA%\Programs\.OpenCode Rune.staged\    the next version, verified, beside it
//! %LOCALAPPDATA%\Programs\.OpenCode Rune.old-<pid>\ the previous one while the swap runs
//! %LOCALAPPDATA%\rune-opencode\Cache\Updates\       downloads, the helper's copy and its log
//! %LOCALAPPDATA%\rune-opencode\Cache\Updates\ready  the version staged, so a restart knows it
//! ```
//!
//! Why: a per-user folder needs no administrator to replace, as Hex's and VS Code's user
//! installs; Windows locks a running program's files, so the swap waits for the app to exit;
//! renaming a folder is atomic within a volume, and staging beside the root keeps it on the same
//! volume; the root's path never changes, so nothing that points into it needs updating; and
//! the previous folder stays until the new one is in place, so a failed swap puts it back.
//!
//! A check reads the feed's `windows-x64-zst` (or `windows-arm64-zst`) `.tar.zst` target,
//! falling back to the legacy `windows-x64` / `windows-arm64` `.zip` target. The download's size
//! and SHA-256 must match the manifest's, every program and library
//! in it must carry a trusted Authenticode signature from [`EXPECTED_PUBLISHER`], and it unpacks
//! beside the root. Clicking Update / Install and restart hard-links the staged version's own
//! executable into the updates folder (a copy across volumes) and starts it as the helper (`--apply-update`, see
//! `apply.rs`), which waits for this process to exit, swaps the folders and starts the new
//! version with the same arguments. Windows never installs on plain quit (`platform.ts:30`).
//!
//! Only the setup's install replaces itself: its root carries the setup's receipt
//! (`install.json`, `win_install::write_receipt`), which the helper's swap carries into each new
//! version. Any other copy (a zip run in place, a folder this user can't write) keeps checking
//! and offers the setup's download instead. `DisableUpdates` under
//! `SOFTWARE\Policies\Anomaly\OpenCode` (machine or user) turns the updater off.

pub(super) mod bundle;
pub(super) mod receipt;

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use super::engine::{self, Engine, Facts};
use super::feed;
use super::platform::{Platform, Report, StagePhase};
use super::protocol::Target;

pub const EXE: &str = "opencode-desktop.exe";

/// Who signs every program and library of a release: the signing certificate's subject name as
/// `CertGetNameStringW` reads it (`CERT_NAME_SIMPLE_DISPLAY_TYPE`: the CN), the identity Azure
/// Artifact Signing gives OpenCode's and Hex's Windows builds too. The release workflow's
/// `verify-windows` job reads it from here.
pub const EXPECTED_PUBLISHER: &str = "Anomaly Innovations, Inc https://anoma.ly/";

pub use authenticode::ACCEPTED_PUBLISHERS;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

static SEQ: AtomicU64 = AtomicU64::new(1);

struct Staged {
    version: String,
    sha256: String,
    dir: PathBuf,
}

/// Whose builds an update may carry.
enum Trust {
    /// Programs and libraries Windows trusts, signed by [`EXPECTED_PUBLISHER`]: the release feed,
    /// and a debug build's feed anywhere but this machine.
    Publisher,
    /// Anything, signed or not: a debug build's loopback feed, since local builds aren't signed.
    Anything,
}

pub struct Windows {
    engine: Engine,
    version: String,
    root: PathBuf,
    trust: Trust,
    /// The setup's receipt (`install.json`) names this install, so it replaces itself; any other
    /// copy only links to the setup.
    owned: bool,
    staged: Mutex<Option<Staged>>,
    /// The arguments to start the new version with.
    args: Vec<std::ffi::OsString>,
}

/// The updater for the install `exe` runs from: on with the release feed in a build that
/// [`EXPECTED_PUBLISHER`] signed, or with `OPENCODE_RUNE_UPDATE_FEED` in a debug build. Runs on
/// the updater's worker thread: it reads the exe's signature and sweeps the install's siblings.
pub fn platform(exe: &Path, version: &str, build_channel: &str, updates: PathBuf) -> Option<Windows> {
    let (service, trust) = match feed::debug_feed() {
        Some(url) if feed::loopback(&url) => (url, Trust::Anything),
        Some(url) => (url, Trust::Publisher),
        None if release_signed(exe, build_channel) => (feed::WINDOWS_SERVICE_URL.to_owned(), Trust::Publisher),
        None => return None,
    };
    if !feed::allowed_update_url(&service) {
        log(&format!("updater: off: refusing insecure feed URL {service}"));
        return None;
    }
    if updates_disabled_by_policy() {
        log(&format!(r"updater: off (DisableUpdates is set under {POLICY_KEY})"));
        return None;
    }
    let root = exe.parent()?.to_path_buf();
    let owned = owned(&root, &trust);
    sweep(&root, &updates);
    let _ = receipt::at(&root);
    let facts = Facts { version: version.to_owned(), channel: feed::feed_channel(), service, updates };
    let args = rune::tooling::without_relaunch_drops(std::env::args_os().skip(1).collect());
    Some(Windows { engine: Engine::new(facts), version: version.to_owned(), root, trust, owned, staged: Mutex::new(None), args })
}

/// `HKEY_LOCAL_MACHINE` (or `HKEY_CURRENT_USER`) `\SOFTWARE\Policies\Anomaly\OpenCode`, value
/// `DisableUpdates`: an administrator turned updates off, so this install never checks.
const POLICY_KEY: &str = r"SOFTWARE\Policies\Anomaly\OpenCode";

fn updates_disabled_by_policy() -> bool {
    [windows_registry::LOCAL_MACHINE, windows_registry::CURRENT_USER]
        .into_iter()
        .any(|hive| hive.open(POLICY_KEY).and_then(|key| key.get_u32("DisableUpdates")).is_ok_and(|v| v != 0))
}

/// Whether this install is the setup's: its receipt names it, or (a setup from before the
/// receipt) an Apps & features entry of the app does, and then its receipt is written now. A
/// debug build testing a local feed counts as one.
fn owned(root: &Path, trust: &Trust) -> bool {
    if matches!(trust, Trust::Anything) || win_install::has_receipt(root) {
        return true;
    }
    if !win_install::installed_by_setup(root) {
        log(&format!("updater: {} has no install receipt; updates link to the setup", root.display()));
        return false;
    }
    match win_install::write_receipt(root) {
        Ok(()) => {
            log(&format!("updater: wrote the install receipt for {}", root.display()));
            true
        }
        Err(e) => {
            log(&format!("updater: {e}; updates link to the setup"));
            false
        }
    }
}

/// Only a build the release's publisher signed reads the release feed. A development build
/// (channel `local`), a pull request's and any other unsigned build never do, so none of them
/// replaces itself with a release by surprise.
fn release_signed(exe: &Path, build_channel: &str) -> bool {
    if build_channel == "local" {
        return false;
    }
    let started = rune::time::Instant::now();
    let signer = authenticode::embedded_signer(exe);
    if signer.as_deref().is_some_and(|name| authenticode::publisher_matches(name, EXPECTED_PUBLISHER)) {
        return true;
    }
    let found = signer.map_or_else(|| "no trusted signature".to_owned(), |s| format!("signed by {s}"));
    log(&format!("updater: off: this build requires one of {} ({found}, read in {} µs)", ACCEPTED_PUBLISHERS.join(" or "), started.elapsed().as_micros()));
    false
}

impl Platform for Windows {
    fn version(&self) -> &str {
        &self.version
    }

    fn check(&self) -> Result<Option<super::machine::Target>, String> {
        // A racing launch can own the workspace on the old image. That process must never
        // replace the newer tree it is no longer running from, even on an offline check.
        if let Some(installed) = receipt::at(&self.root)
            && installed.version != self.version
        {
            return Ok(Some(super::machine::Target::Installed(installed.version)));
        }
        let Some(version) = self.engine.check()? else { return Ok(None) };
        // Never overwrite an install that isn't the setup's, or one this user can't replace.
        if !self.owned || check_replaceable(&self.root).is_err() {
            let url = self.engine.artifact_url(&format!("{}-setup", feed::target_name()));
            return Ok(Some(super::machine::Target::External { version, url }));
        }
        Ok(Some(super::machine::Target::Restart(version)))
    }

    fn stage(&self, report: Report<'_>) -> Result<(), String> {
        let found = self.engine.found().ok_or_else(|| "No update to download".to_owned())?;
        let matched_staged = std::iter::once(&found.target)
            .chain(found.fallback.as_ref())
            .find_map(|t| receipt::staged_dir_if_matches(&self.root, &found.version, &t.sha256).map(|dir| (t.sha256.clone(), dir)));
        if let Some((sha256, staged_dir)) = matched_staged {
            self.verify_quick(&staged_dir)?;
            first_start(&staged_dir.join(EXE));
            let previous = self.staged.lock().unwrap_or_else(|e| e.into_inner()).replace(Staged { version: found.version, sha256, dir: staged_dir });
            // The guard is gone by now, so the old `Staged` drops outside the mutex.
            drop(previous);
            return Ok(());
        }
        // Only the path is read under the guard; the disk `stat` runs once the mutex is free.
        let staged_exe = self.staged.lock().ok().and_then(|staged| staged.as_ref().filter(|st| found.matches_sha256(&st.sha256)).map(|st| st.dir.join(EXE)));
        if staged_exe.is_some_and(|exe| exe.is_file()) {
            return Ok(());
        }
        check_replaceable(&self.root)?;
        let staged = self.engine.stage_found(&found, |target, patch| {
            self.stage_in_dir(&found.version, target, |download, unpack| {
                if let Some(patch) = patch {
                    self.engine.download_and_apply_delta(&found.version, patch, target, &self.root, (download, unpack), report, |app| {
                        self.verify(app)?;
                        self.verify_reconstructed_version(app, &found.version)
                    })?;
                    Ok(unpack.to_path_buf())
                } else {
                    self.engine.download_and_unpack_archive(&found.version, target, (download, unpack), false, report, unpack_zip)?;
                    let app = locate(unpack)?;
                    report(StagePhase::Verifying, 0, 0);
                    self.verify(&app)?;
                    Ok(app)
                }
            })
        })?;
        log(&format!("updater: {} staged in {}", staged.version, staged.dir.display()));
        let previous = self.staged.lock().ok().and_then(|mut slot| slot.replace(staged));
        drop(previous);
        Ok(())
    }

    fn install(&self) -> Result<(), String> {
        self.hand_off(true)
    }

    fn supports_install_on_quit(&self) -> bool {
        self.owned
    }

    /// Opt-in install-on-quit (`packages/gui-plugins/src/updater/platform.ts`, `opencode#66501`).
    fn installs_on_quit(&self) -> bool {
        self.owned && super::install_on_quit_enabled()
    }

    fn install_on_quit(&self) {
        if let Err(e) = self.hand_off(false) {
            log(&format!("updater: couldn't install on quit: {e}"));
        }
    }

    fn take_last_error(&self) -> Option<String> {
        let installed = receipt::at(&self.root).map(|r| r.version);
        receipt::take_apply_failure(&self.engine.facts.updates, &self.version, installed.as_deref())
    }

    fn external(&self) -> bool {
        true
    }

    fn external_install(&self, url: &str) -> Result<(), String> {
        let Some(url) = Engine::preflight_external_url(url)? else {
            return Ok(());
        };
        match Command::new(system32("rundll32.exe")).arg("url.dll,FileProtocolHandler").arg(url).creation_flags(CREATE_NO_WINDOW).status() {
            Ok(s) if s.success() => Ok(()),
            Ok(s) => Err(format!("Could not open the download ({s})")),
            Err(e) => Err(format!("Could not open the download: {e}")),
        }
    }
}

impl Windows {
    /// Allocates isolated download and sibling same-volume staging directories, runs
    /// `build(download, unpack)` to produce the verified install folder, atomically renames it to a
    /// PID-tagged `ready-*` sibling, writes the stage receipt, flushes, warms via `first_start`,
    /// and cleans up temporary directories.
    fn stage_in_dir(
        &self,
        version: &str,
        target: &Target,
        build: impl FnOnce(&Path, &Path) -> Result<PathBuf, String>,
    ) -> Result<Staged, String> {
        let updates = &self.engine.facts.updates;
        std::fs::create_dir_all(updates).map_err(|e| format!("could not create update dir: {e}"))?;
        let pid = std::process::id();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let download = updates.join(format!("download-{pid}-{seq}"));
        let unpack = beside(&self.root, &format!("staging-{pid}-{seq}"));
        let result: Result<Staged, String> = (|| {
            std::fs::create_dir_all(&download).map_err(|e| format!("could not create download dir: {e}"))?;
            std::fs::create_dir_all(&unpack).map_err(|e| format!("could not create unpack dir: {e}"))?;
            let app = build(&download, &unpack)?;
            // Always stage into a PID-tagged sibling directory so another profile sharing this
            // install root sees our live PID in `sweep()` and never retires our active stage, and
            // an obstructed legacy `.ready-<sha256>` (locked file or reparse point) is never touched.
            let dest = beside(&self.root, &format!("ready-{}-{pid}-{seq}", target.sha256));
            if std::fs::symlink_metadata(&dest).is_ok() {
                return Err(format!("could not stage the update: stage path {} already exists", dest.display()));
            }
            std::fs::rename(&app, &dest).map_err(|e| format!("could not stage the update: {e}"))?;
            receipt::stage(&dest, version, &target.sha256)?;
            flush(&dest);
            first_start(&dest.join(EXE));
            Ok(Staged { version: version.to_owned(), sha256: target.sha256.clone(), dir: dest })
        })();
        std::fs::remove_dir_all(&download).ok();
        std::fs::remove_dir_all(&unpack).ok();
        result
    }

    /// Confirms the reconstructed binary reports the expected release version (and channel on
    /// signed release feeds) via `--version`, catching any mismatched or mislabelled patch.
    fn verify_reconstructed_version(&self, app: &Path, expected_version: &str) -> Result<(), String> {
        let mut child = Command::new(app.join(EXE))
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("could not run reconstructed {EXE} --version: {e}"))?;
        let deadline = rune::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        return Err(format!("reconstructed {EXE} --version exited with {status}"));
                    }
                    let mut raw = String::new();
                    if let Some(mut stdout) = child.stdout.take() {
                        use std::io::Read as _;
                        stdout.read_to_string(&mut raw).ok();
                    }
                    let reported = raw.trim();
                    let expected = format!("opencode-rune {expected_version} ({})", self.engine.facts.channel);
                    let matches = match self.trust {
                        Trust::Publisher => reported == expected,
                        Trust::Anything => reported == expected || reported.starts_with(&format!("opencode-rune {expected_version} (")),
                    };
                    if !matches {
                        return Err(format!("reconstructed binary reported '{reported}', expected '{expected}'"));
                    }
                    return Ok(());
                }
                Ok(None) if rune::time::Instant::now() >= deadline => {
                    child.kill().ok();
                    child.wait().ok();
                    return Err(format!("reconstructed {EXE} --version timed out"));
                }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
                Err(e) => return Err(format!("failed waiting on reconstructed {EXE} --version: {e}")),
            }
        }
    }

    /// Every program and library in `app` must be signed by the release's publisher (or, from a
    /// local feed in a debug build, may be unsigned).
    fn verify(&self, app: &Path) -> Result<(), String> {
        if !app.join(EXE).is_file() {
            return Err(format!("the update has no {EXE}"));
        }
        let mut files = Vec::new();
        binaries(app, &mut files);
        for file in &files {
            let name = file.strip_prefix(app).unwrap_or(file).display().to_string();
            match (authenticode::signer(file), &self.trust) {
                (Ok(signer), _) if authenticode::publisher_matches(&signer, EXPECTED_PUBLISHER) => {}
                (Ok(signer), Trust::Anything) => log(&format!("updater: {name} is signed by {signer}; allowed from a local feed")),
                (Err(e), Trust::Anything) => log(&format!("updater: {name}: {e}; allowed from a local feed")),
                (Ok(signer), Trust::Publisher) => return Err(format!("{name} is signed by {signer}; expected {}", ACCEPTED_PUBLISHERS.join(" or "))),
                (Err(e), Trust::Publisher) => return Err(format!("the update couldn't be verified: {name}: {e}")),
            }
        }
        log(&format!("updater: checked the signatures of {} files", files.len()));
        Ok(())
    }

    /// Starts the staged version's executable as the helper, which swaps the folders once this
    /// process exits.
    fn hand_off(&self, relaunch: bool) -> Result<(), String> {
        // The marks time each step between the click and a started helper, the wait a person
        // has before the app even starts to quit (310-665 ms in nine real updates of 25 Nov,
        // no step named): `--launch-trace` writes them with the process's other marks.
        rune::marks::mark("update.handoff.start");
        let staged = self.staged.lock().ok().and_then(|s| s.as_ref().map(|s| (s.version.clone(), s.sha256.clone(), s.dir.clone()))).ok_or_else(|| "No staged update ready to install.".to_owned())?;
        let (version, sha256, dir) = staged;
        if receipt::at(&self.root).is_some_and(|r| r.version == version && r.sha256 == sha256) {
            return Ok(());
        }
        self.verify_quick(&dir)?;
        rune::marks::mark("update.handoff.verified");
        // The swap replaces the whole folder, so the setup's receipt goes into the next version.
        let receipt_src = self.root.join(win_install::RECEIPT);
        match std::fs::copy(&receipt_src, dir.join(win_install::RECEIPT)) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && receipt_src.is_dir() => {}
            Err(e) => return Err(format!("could not carry the install receipt: {e}")),
        }
        rune::marks::mark("update.handoff.receipt");
        let updates = &self.engine.facts.updates;
        let helper = updates.join(format!("opencode-update-helper-{}.exe", std::process::id()));
        // A hard link to the staged executable, not a copy of it: the helper is then the new
        // version's own file. A copy is 170 MB that Windows flushes to the disk and scans before
        // the copy's first start: 918,904 us from here to a started helper, against 88,747 us
        // for a link (medians of 5, dev-475, a folder Windows Defender scans), and the version
        // the helper starts is then a file Windows has loaded and scanned already (its start:
        // 23,962 us against 81,811 us). The swap renames folders, which a file running through
        // another link doesn't hold (the transacted and the plain renames both). A copy when
        // the updates folder is on another volume, where a link can't be made.
        std::fs::remove_file(&helper).ok();
        std::fs::hard_link(dir.join(EXE), &helper)
            .or_else(|_| std::fs::copy(dir.join(EXE), &helper).map(drop))
            .map_err(|e| format!("could not prepare the update: {e}"))?;
        rune::marks::mark("update.handoff.linked");
        let mut cmd = Command::new(&helper);
        cmd.arg("--apply-update")
            .arg("--wait")
            .arg(std::process::id().to_string())
            .arg("--root")
            .arg(&self.root)
            .arg("--staged")
            .arg(&dir)
            .arg("--exe")
            .arg(EXE)
            .arg("--version")
            .arg(&version)
            .arg("--sha256")
            .arg(&sha256)
            .arg("--updates")
            .arg(updates)
            .arg("--cwd")
            .arg(std::env::current_dir().unwrap_or_else(|_| self.root.clone()));
        if relaunch {
            cmd.arg("--relaunch");
        }
        // A working folder inside the install would hold it open against the swap.
        cmd.arg("--").args(&self.args).current_dir(updates).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        // Out of any job the app runs in, so the helper outlives it.
        let flags = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;
        let child = cmd.creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB).spawn().or_else(|_| cmd.creation_flags(flags).spawn()).map_err(|e| format!("could not start the update: {e}"))?;
        rune::marks::mark("update.handoff.spawned");
        log(&format!("updater: helper {} (pid {}) installs {version} after this process exits{}", helper.display(), child.id(), if relaunch { ", then restarts" } else { "" }));
        Ok(())
    }

    /// The staged executable, which runs as the helper, is still there and still trusted.
    fn verify_quick(&self, dir: &Path) -> Result<(), String> {
        let exe = dir.join(EXE);
        if !exe.is_file() {
            return Err(format!("the staged update lost {}", exe.display()));
        }
        match (authenticode::signer(&exe), &self.trust) {
            (Ok(signer), Trust::Publisher) if !authenticode::publisher_matches(&signer, EXPECTED_PUBLISHER) => Err(format!("the staged update is signed by {signer}; expected {}", ACCEPTED_PUBLISHERS.join(" or "))),
            (Err(e), Trust::Publisher) => Err(format!("the staged update couldn't be verified: {e}")),
            _ => Ok(()),
        }
    }
}

/// Has Windows write every program and library of the staged build to the disk, while the update
/// still shows as downloading.
///
/// Windows doesn't map a file as an image while bytes of it are only in its file cache: the
/// first run of a build `tar` had just unpacked waited 775 to 1,481 ms for that (the 146 MiB
/// library, n = 8), against 26 to 29 ms once the files were flushed (the setup does the same,
/// `apps/installer/src/install.rs` `flush`). Without it the first process to load the staged
/// library pays the wait: `first_start` below, or the update helper at the click (1.1 to 1.7 s
/// in six real updates whose staging step didn't run the build).
fn flush(dir: &Path) {
    let started = rune::time::Instant::now();
    let mut files = Vec::new();
    binaries(dir, &mut files);
    let flushed = files.iter().filter(|path| std::fs::OpenOptions::new().write(true).open(path).and_then(|file| file.sync_all()).is_ok()).count();
    log(&format!("updater: {flushed} of {} staged programs and libraries are on the disk after {} us", files.len(), started.elapsed().as_micros()));
}

/// Runs the staged build once, with `--version`, where nobody waits for it: so Windows has made
/// a process from its exe AND has loaded its library before the person clicks.
///
/// A packaged build is a thin exe that loads the app from a library beside it
/// (`apps/desktop-thin`). Two things are slow the first time and not after, and both were paid
/// between the click and the new window:
/// - Windows Defender checks a new exe the first time a process is made from it, inside
///   `CreateProcess` (391-1,654 ms for a thin exe it has not seen; 25-48 ms for one it has). It
///   keeps the answer for the file, also through a hard link and a renamed folder.
/// - Windows makes the image of a file that was just written the first time it is loaded: the
///   146 MiB library's first load took 87-492 ms right after the unpack (60-182 ms when the
///   file was flushed first), and 1-4 ms once its image had been made.
///
/// A suspended process that is ended before it runs (what this did while the app was one exe:
/// 694,598 -> 2,280 us at the click) pays the first only: the library is loaded by the exe's own
/// code. `--version` prints and exits before storage, the instance claim or a window
/// (`launch::print_version_if_asked`). A build that doesn't exit is ended after ten seconds.
fn first_start(exe: &Path) {
    let started = rune::time::Instant::now();
    let child = Command::new(exe).arg("--version").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW).spawn();
    match child {
        Ok(mut child) => {
            let exited = (0..1_000).any(|_| {
                let done = matches!(child.try_wait(), Ok(Some(_)));
                if !done {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                done
            });
            if !exited {
                child.kill().ok();
                child.wait().ok();
            }
            log(&format!("updater: the staged {EXE} ran once ({}) in {} us", if exited { "its library loaded" } else { "ended after 10 s" }, started.elapsed().as_micros()));
        }
        Err(e) => log(&format!("updater: the staged {EXE} could not be run ahead: {e}")),
    }
}

fn system32(exe: &str) -> PathBuf {
    std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from).join("System32").join(exe)
}

fn dir_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn parse_pid_prefix(rest: &str) -> Option<u32> {
    rest.split_once('-')?.0.parse().ok()
}

/// `<root's parent>\.<root's name>.<what>`: beside the install, on its volume.
pub fn beside(root: &Path, what: &str) -> PathBuf {
    root.parent().unwrap_or(root).join(format!(".{}.{what}", dir_name(root)))
}

fn check_replaceable(root: &Path) -> Result<(), String> {
    let parent = root.parent().ok_or_else(|| "The install folder has no parent folder.".to_owned())?;
    engine::probe_writable_dir(parent)
        .map_err(|_| format!("{} is not writable, so OpenCode can't update itself there.", parent.display()))
}

/// Windows' own bsdtar reads zip archives (a GNU tar earlier on PATH doesn't). It reads its
/// arguments in the ANSI code page, where a path with other characters (a user folder named
/// `测试`) arrives as `??` and the update fails: so no path goes in an argument. The archive
/// comes on standard input and the target is the working directory.
fn unpack_zip(zip: &Path, into: &Path) -> Result<(), String> {
    let archive = std::fs::File::open(zip).map_err(|e| format!("could not open update archive: {e}"))?;
    let out = Command::new(system32("tar.exe"))
        .args(["-xf", "-"])
        .current_dir(into)
        .stdin(archive)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("failed to run tar: {e}"))?;
    if !out.status.success() {
        return Err(format!("could not unpack update archive: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

/// True when `entry` is a directory (following symlinks/junctions to match `Path::is_dir`),
/// reading `WIN32_FIND_DATAW` with zero extra syscalls for non-link entries.
fn entry_is_dir(entry: &std::fs::DirEntry) -> bool {
    entry.file_type().is_ok_and(|ft| if ft.is_symlink() { entry.path().is_dir() } else { ft.is_dir() })
}

/// The unpacked install folder: the archive's root, or its one folder.
fn locate(unpacked: &Path) -> Result<PathBuf, String> {
    if unpacked.join(EXE).is_file() {
        return Ok(unpacked.to_path_buf());
    }
    let dirs: Vec<PathBuf> = std::fs::read_dir(unpacked)
        .map_err(|e| format!("could not read unpacked dir: {e}"))?
        .flatten()
        .filter(entry_is_dir)
        .map(|e| e.path())
        .collect();
    match dirs.as_slice() {
        [one] if one.join(EXE).is_file() => Ok(one.clone()),
        _ => Err(format!("the update archive has no {EXE}")),
    }
}

/// Every `.exe` and `.dll` under `dir`.
fn binaries(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        if entry_is_dir(&e) {
            binaries(&e.path(), out);
        } else {
            let name = e.file_name();
            if Path::new(&name).extension().is_some_and(|x| x.eq_ignore_ascii_case("exe") || x.eq_ignore_ascii_case("dll")) {
                out.push(e.path());
            }
        }
    }
}

/// Clears what an earlier update left: the previous version's folder, unfinished unpacks and
/// downloads, and the helper's links or copies.
fn sweep(root: &Path, updates: &Path) {
    let mut root_intact = root.join(EXE).is_file();
    if !root_intact && repair_interrupted(root) {
        root_intact = root.join(EXE).is_file();
    }
    let mut helper_running = false;
    if let Ok(entries) = std::fs::read_dir(updates) {
        for e in entries.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.strip_prefix("download-").and_then(parse_pid_prefix).is_some_and(bundle::process_gone) {
                std::fs::remove_dir_all(e.path()).ok();
            } else if let Some(rest) = n.strip_prefix("opencode-update-helper-") {
                // A helper's copy can't be removed while it runs. A hard-linked helper can (its
                // file has another name, the staged executable's), so the app it waits on, the
                // pid in its name, stands for it, and its link stays until that app is gone.
                let waiting = rest.strip_suffix(".exe").and_then(|pid| pid.parse::<u32>().ok()).is_some_and(|pid| pid != std::process::id() && !bundle::process_gone(pid));
                if waiting || std::fs::remove_file(e.path()).is_err() {
                    helper_running = true;
                }
            }
        }
    }
    let name = dir_name(root);
    let keep_ready = receipt::staged()
        .and_then(|st| st.staged_path(root).file_name().map(|n| n.to_string_lossy().into_owned()));
    if let Some(parent) = root.parent()
        && let Ok(entries) = std::fs::read_dir(parent)
    {
        let (old_prefix, staging_prefix, ready_prefix) = (format!(".{name}.old-"), format!(".{name}.staging-"), format!(".{name}.ready-"));
        let entries: Vec<(String, PathBuf)> = entries.flatten().map(|e| (e.file_name().to_string_lossy().into_owned(), e.path())).collect();
        let swap_in_progress = entries
            .iter()
            .any(|(n, _)| n.strip_prefix(&old_prefix).and_then(|pid| pid.parse::<u32>().ok()).is_some_and(|pid| !bundle::process_gone(pid)));
        for (n, path) in &entries {
            if root_intact && n.strip_prefix(&old_prefix).and_then(|p| p.parse::<u32>().ok()).is_some_and(bundle::process_gone)
                || n.strip_prefix(&staging_prefix).and_then(parse_pid_prefix).is_some_and(bundle::process_gone)
            {
                // A locked image does not protect the assets beside it. Never remove even one
                // entry on a refusal; another launch tries again. Stages belong to their helper.
                bundle::retire(path).ok();
            } else if root_intact
                && !swap_in_progress
                && !helper_running
                && let Some(rest) = n.strip_prefix(&ready_prefix)
                && keep_ready.as_deref().is_none_or(|k| !k.eq_ignore_ascii_case(n))
            {
                // Reclaim orphaned `.ready-*` folders from skipped releases (matching official
                // `installer.nsh:152-215` `removeStagedUpdates`), keeping any stage owned by a
                // still-living process (including another profile sharing this install root).
                let live_owner = rest.split_once('-').and_then(|(_, tail)| parse_pid_prefix(tail))
                    .is_some_and(|pid| pid == std::process::id() || !bundle::process_gone(pid));
                if !live_owner {
                    bundle::retire(path).ok();
                }
            }
        }
    }
}

/// If a non-transacted helper was killed in the window after moving `root` to `.old-<pid>` and
/// before placing the verified stage, restore `root` from the verified stage (or `.old-<pid>`)
/// once that helper PID is gone, before any `.old-*` retirement can run.
fn repair_interrupted(root: &Path) -> bool {
    if root.exists() {
        return false;
    }
    let Some(parent) = root.parent() else { return false };
    let name = dir_name(root);
    let Ok(entries) = std::fs::read_dir(parent) else { return false };
    let old_prefix = format!(".{name}.old-");
    let mut dead_old: Option<PathBuf> = None;
    for e in entries.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if let Some(pid) = n.strip_prefix(&old_prefix).and_then(|p| p.parse::<u32>().ok())
            && bundle::process_gone(pid)
        {
            let path = e.path();
            if path.join(EXE).is_file() {
                dead_old = Some(path);
                break;
            }
        }
    }
    let Some(old) = dead_old else { return false };
    if let Some(st) = receipt::staged() {
        let staged_dir = st.staged_path(root);
        if bundle::matches_id(&staged_dir, &st.bundle) && std::fs::rename(&staged_dir, root).is_ok() {
            log(&format!("updater: completed interrupted swap of {} into {}", st.version, root.display()));
            return true;
        }
    }
    if std::fs::rename(&old, root).is_ok() {
        log(&format!("updater: restored {} from {}", root.display(), old.display()));
        return true;
    }
    false
}

fn log(message: &str) {
    eprintln!("{message}");
}

