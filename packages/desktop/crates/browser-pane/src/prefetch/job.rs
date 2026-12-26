//! The download loop of the engine job: probing the source, pacing, retrying, following another
//! app's download and warming a new engine.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use net_trust::sidecar::Prefer;
use rune::time::Instant;

use super::{Mode, Prefetch, log};
use crate::background;
use crate::download::Cut;
use crate::installer::{self, EngineStatus, Failure, Fault};
use crate::source;

/// How often a paused download asks again.
const PAUSED_RECHECK: Duration = Duration::from_secs(60);
/// A quiet job's tries at a source that answers with errors before it waits for the next run.
const MAX_ATTEMPTS: u32 = 6;
/// How long a running app waits between two reads of an index that publishes nothing for it.
const PROBE_RECHECK: Duration = Duration::from_secs(60 * 60);
/// How often a page that waits reads the progress of another app's download.
const FOLLOW_EVERY: Duration = Duration::from_millis(500);
/// How long the keyboard and mouse must have been still before a new engine's files are loaded.
const WARM_QUIET: Duration = Duration::from_secs(2);
/// How long the warm-up waits for that stillness before it leaves the first load to a page.
const WARM_PATIENCE: Duration = Duration::from_secs(60);
/// How long the warm-up's process may take (it takes a few seconds on a slow disk).
const WARM_LIMIT: Duration = Duration::from_secs(60);
/// How often a quiet job looks whether another app's download ended.
const BUSY_RECHECK: Duration = Duration::from_secs(5);
/// How long another app's download may show no new byte before this job stops following it.
const FOLLOW_STALLED: Duration = Duration::from_secs(90);
pub(super) struct Job {
    pub(super) ctl: Arc<Prefetch>,
}

impl Job {
    pub(super) fn run(self, root: &Path) {
        let mut attempts = 0;
        let low = Arc::new(AtomicBool::new(false));
        let mut unlisted = false;
        let mut reached_partial: Option<PathBuf> = None;
        let (mut reached, mut stalls) = (0, 0);
        loop {
            let Some(mode) = self.ctl.mode() else { break };
            self.pace_thread(mode, false, &low);
            let installed = installer::installed();
            if mode == Mode::Launch && let Some(engine) = installed.as_ref() {
                rune::marks::mark("browser.engine.probe.installed");
                self.ctl.end(EngineStatus::Installed);
                if let Some(version) = engine.version
                    && installer::pin_active_version(root, version).is_ok()
                {
                    installer::remove_old(root, version);
                }
                break;
            }
            if mode != Mode::Urgent && let Some(reason) = background::pause_reason(mode == Mode::Update) {
                log(&format!("browser engine: background download waits ({})", reason.describe()));
                self.ctl.note(EngineStatus::Paused(reason));
                self.ctl.wait(PAUSED_RECHECK, true);
                continue;
            }
            rune::marks::mark("browser.engine.probe.index");
            let release = match source::latest(if mode == Mode::Update { Prefer::Published } else { Prefer::Bundled }) {
                Err(_) if installed.is_some() && mode != Mode::Update => {
                    self.ctl.end(EngineStatus::Installed);
                    break;
                }
                Err(err @ (Fault::NotPublished | Fault::Incompatible { .. })) if self.ctl.watches_source() => {
                    rune::marks::mark("browser.engine.probe.not_published");
                    if !std::mem::replace(&mut unlisted, true) {
                        log(&format!("browser engine: {err}"));
                    }
                    self.ctl.unlisted(err);
                    self.ctl.wait(PROBE_RECHECK, false);
                    continue;
                }
                Err(err) => {
                    if self.failed(err, &mut attempts) {
                        break;
                    }
                    continue;
                }
                Ok(release) => release,
            };
            rune::marks::mark("browser.engine.index");
            if std::mem::take(&mut unlisted) {
                self.ctl.listed();
            }
            if installed.as_ref().is_some_and(|i| i.version.is_none_or(|v| v >= release.version)) {
                if mode == Mode::Update {
                    log(&format!("browser engine: {} is current", release.version));
                }
                self.ctl.end(EngineStatus::Installed);
                break;
            }
            match mode {
                Mode::Update => log(&format!("browser engine: downloading {} for the next start", release.version)),
                Mode::Launch => log(&format!("browser engine: downloading {} in the background", release.version)),
                Mode::Urgent => {}
            }
            let started = Instant::now();
            let mut active: Option<(PathBuf, u64)> = None;
            let err = match self.install_release(root, &release, &mut active, &low) {
                Ok(()) => {
                    rune::marks::mark("browser.engine.installed");
                    log(&format!("browser engine {} installed in {} µs", release.version, started.elapsed().as_micros()));
                    if mode != Mode::Update && installer::pin_active_version(root, release.version).is_ok() {
                        installer::remove_old(root, release.version);
                    } else {
                        installer::sweep_partials(root);
                    }
                    let quiet = self.ctl.mode().filter(|&now| now != Mode::Urgent);
                    self.ctl.end(EngineStatus::Installed);
                    if let Some(quiet) = quiet && let Some(engine) = installer::installed() {
                        self.warm(root, &engine, quiet);
                    }
                    break;
                }
                Err(Cut::Stopped) => continue,
                Err(cut) => {
                    if let Some((ref partial, _)) = active && reached_partial.as_ref() != Some(partial) {
                        reached_partial = Some(partial.clone());
                        (reached, attempts, stalls) = (0, 0, 0);
                    }
                    let (have, total) = active.as_ref().map_or((0, 0), |(partial, size)| {
                        (std::fs::metadata(partial).map_or(0, |m| m.len()).min(*size), *size)
                    });
                    if have > std::mem::replace(&mut reached, have) {
                        (attempts, stalls) = (0, 0);
                    }
                    let joined = mode != Mode::Urgent && self.ctl.mode() == Some(Mode::Urgent);
                    match cut {
                        Cut::Stalled => {
                            log(&format!(
                                "browser engine: the download went silent at {} of {} MB; connecting again",
                                have / 1_000_000,
                                total.div_ceil(1_000_000),
                            ));
                            stalls += 1;
                            if joined || stalls == 1 {
                                continue;
                            }
                            Fault::Interrupted { have, total }
                        }
                        Cut::Failed(err) if joined && network_fault(&err) => {
                            log(&format!("browser engine: {err}"));
                            continue;
                        }
                        Cut::Failed(err) | Cut::Rejected(err) => err,
                        Cut::Stopped => continue,
                    }
                }
            };
            if installer::installed().is_some_and(|i| i.version.is_some_and(|v| v >= release.version)) {
                self.ctl.end(EngineStatus::Installed);
                break;
            }
            if self.failed(err, &mut attempts) {
                break;
            }
        }
    }

    fn warm(&self, root: &Path, engine: &installer::Installed, mode: Mode) {
        let asked = Instant::now();
        loop {
            if mode == Mode::Launch && self.ctl.engine_starts() {
                return log("browser engine: not warmed (a page starts it)");
            }
            if background::input_idle().is_none_or(|idle| idle >= WARM_QUIET) {
                break;
            }
            if asked.elapsed() >= WARM_PATIENCE {
                return log("browser engine: not warmed (the keyboard and mouse stayed busy)");
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        // Hold a shared version lock across the warm-up process so a concurrent cleaner cannot
        // rename the folder out from under the spawned binary.
        let _pin = match engine.version {
            Some(version) => match installer::pin_version_guard(root, version) {
                Ok(guard) => Some(guard),
                Err(why) => return log(&format!("browser engine: not warmed (couldn't lock {version}: {why})")),
            },
            None => None,
        };
        let started = Instant::now();
        let mut command = std::process::Command::new(&engine.bin);
        command
            .arg("--print-cef-dir")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        background::idle_priority(&mut command);
        let child = match command.spawn() {
            Ok(child) => child,
            Err(err) => return log(&format!("browser engine: not warmed ({err})")),
        };
        let (ran, peak) = wait_warm_child(child, WARM_LIMIT.saturating_sub(started.elapsed()));
        let peak = peak.map_or_else(String::new, |bytes| format!(", peak {} MB", bytes.div_ceil(1_000_000)));
        log(&format!("browser engine: warmed in {} µs ({ran}{peak})", started.elapsed().as_micros()));
    }

    fn failed(&self, err: Fault, attempts: &mut u32) -> bool {
        log(&format!("browser engine: {err}"));
        *attempts += 1;
        let Some(mode) = self.ctl.mode() else { return true };
        if mode == Mode::Urgent {
            self.ctl.end(EngineStatus::Failed(err.into()));
            return true;
        }
        let Some(backoff) = retry_after(&err, *attempts, mode) else {
            log("browser engine: the background download stops for this run");
            return self.ctl.give_up();
        };
        let network = network_fault(&err);
        self.ctl.note(EngineStatus::Failed(Failure::retrying(err, Instant::now() + backoff)));
        self.ctl.wait(backoff, network);
        false
    }

    /// Another app holds `partial`: follow its progress until the lock releases (`true`) or
    /// `FOLLOW_STALLED` elapses without growth (`false`).
    pub(super) fn follow(&self, partial: &Path, size: u64, progress_base: u64, progress_total: u64) -> bool {
        log("browser engine: another app is downloading it; following that download");
        let mut grew = (Instant::now(), 0);
        loop {
            let Some(mode) = self.ctl.mode() else { return true };
            let have = std::fs::metadata(partial).map_or(0, |m| m.len()).min(size);
            self.ctl.report(EngineStatus::Downloading {
                downloaded_bytes: progress_base.saturating_add(have),
                total_bytes: Some(progress_total),
            });
            if unlocked(partial) {
                return true;
            }
            if have != grew.1 {
                grew = (Instant::now(), have);
            } else if grew.0.elapsed() >= FOLLOW_STALLED {
                return false;
            }
            if mode == Mode::Urgent {
                std::thread::sleep(FOLLOW_EVERY);
            } else {
                self.ctl.wait(BUSY_RECHECK, false);
            }
        }
    }
}

fn retry_after(fault: &Fault, attempts: u32, mode: Mode) -> Option<Duration> {
    let backoff = Duration::from_secs(15 << attempts.min(6)).min(Duration::from_secs(15 * 60));
    let more = attempts < MAX_ATTEMPTS;
    match fault {
        Fault::Unreachable { .. } | Fault::Interrupted { .. } => {
            (more || (mode == Mode::Launch && !source::local())).then_some(backoff)
        }
        Fault::Server { .. } | Fault::Blocked { .. } | Fault::Unexpected { .. } => more.then_some(backoff),
        Fault::Corrupt | Fault::Untrusted(_) => (attempts < 2).then_some(backoff),
        _ => None,
    }
}

fn network_fault(fault: &Fault) -> bool {
    matches!(
        fault,
        Fault::Unreachable { .. }
            | Fault::Interrupted { .. }
            | Fault::Server { .. }
            | Fault::Blocked { .. }
            | Fault::Unexpected { .. }
    )
}

const WARM_TIMEOUT_MSG: &str = "ended: it didn't exit";
const WARM_REAP_WAIT: Duration = Duration::from_millis(500);

/// Terminates `child` and polls `try_wait` in 10 ms slices up to `WARM_REAP_WAIT` so the install
/// thread cannot stall indefinitely (matching `transport::proc::reap_killed`).
fn kill_and_reap_bounded(child: &mut std::process::Child) {
    child.kill().ok();
    let deadline = Instant::now() + WARM_REAP_WAIT;
    loop {
        let interrupted = match child.try_wait() {
            Ok(None) => false,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => true,
            Ok(Some(_)) | Err(_) => break,
        };
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        if !interrupted {
            std::thread::sleep(rem.min(Duration::from_millis(10)));
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn wait_warm_child(mut child: std::process::Child, timeout: Duration) -> (String, Option<u64>) {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};

    let ran = match child.try_wait() {
        Ok(Some(status)) => status.to_string(),
        Err(err) => {
            kill_and_reap_bounded(&mut child);
            err.to_string()
        }
        Ok(None) => {
            let signaled = if timeout.is_zero() {
                false
            } else {
                let millis = u32::try_from(timeout.as_millis()).unwrap_or(INFINITE - 1).min(INFINITE - 1);
                // SAFETY: `child` owns a live process handle for the duration of this call.
                unsafe { WaitForSingleObject(HANDLE(child.as_raw_handle()), millis) == WAIT_OBJECT_0 }
            };
            let after = if signaled { child.try_wait() } else { Ok(None) };
            match after {
                Ok(Some(status)) => status.to_string(),
                Err(err) => {
                    kill_and_reap_bounded(&mut child);
                    err.to_string()
                }
                Ok(None) => {
                    kill_and_reap_bounded(&mut child);
                    WARM_TIMEOUT_MSG.to_owned()
                }
            }
        }
    };
    (ran, background::peak_memory(&child))
}

/// Blocks until child `pid` exits without reaping it (`WNOWAIT`), keeping its PID reserved by the
/// kernel until the watcher reaps it under `slot` (matching `transport::os_proc::wait_unreaped`).
#[cfg(unix)]
#[allow(unsafe_code)]
fn wait_unreaped(pid: u32) {
    loop {
        // SAFETY: `siginfo_t` is a C POD struct filled by `waitid`; `P_PID` with
        // `WEXITED | WNOWAIT` only observes our own child process without reaping it.
        let rc = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            libc::waitid(libc::P_PID, libc::id_t::from(pid), &raw mut info, libc::WEXITED | libc::WNOWAIT)
        };
        if rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return;
        }
    }
}

/// Waits up to `timeout` via `wait_unreaped` on a watcher thread (0 Hz), keeping `Child` in `slot`
/// until reaped so a timeout `kill()` cannot race with PID recycling.
#[cfg(unix)]
fn wait_warm_child(mut child: std::process::Child, timeout: Duration) -> (String, Option<u64>) {
    use std::sync::{Mutex, PoisonError, mpsc};

    loop {
        match child.try_wait() {
            Ok(Some(status)) => return (status.to_string(), background::peak_memory(&child)),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => {
                if err.raw_os_error() != Some(libc::ECHILD) {
                    kill_and_reap_bounded(&mut child);
                }
                return (err.to_string(), background::peak_memory(&child));
            }
            Ok(None) if timeout.is_zero() => {
                kill_and_reap_bounded(&mut child);
                return (WARM_TIMEOUT_MSG.to_owned(), background::peak_memory(&child));
            }
            Ok(None) => break,
        }
    }
    let pid = child.id();
    let slot = Arc::new(Mutex::new(Some(child)));
    let watcher = slot.clone();
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("opencode-browser-warm".into()).spawn(move || {
        wait_unreaped(pid);
        let result = loop {
            let next = {
                let mut guard = watcher.lock().unwrap_or_else(PoisonError::into_inner);
                let Some(child) = guard.as_mut() else { break None };
                match child.try_wait() {
                    Ok(Some(status)) => {
                        let peak = background::peak_memory(child);
                        Some((Some((status.to_string(), peak)), guard.take(), false))
                    }
                    Ok(None) => None,
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(err) => {
                        let reap = err.raw_os_error() != Some(libc::ECHILD);
                        let peak = background::peak_memory(child);
                        if reap {
                            child.kill().ok();
                        }
                        Some((Some((err.to_string(), peak)), guard.take(), reap))
                    }
                }
            };
            if let Some((result, child, reap)) = next {
                if reap && let Some(mut child) = child {
                    child.wait().ok();
                }
                break result;
            }
            std::thread::sleep(Duration::from_millis(50)); // Only if `waitid` returned early without exit.
        };
        tx.send(result).ok();
    });
    if spawned.is_err() {
        let taken = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(mut child) = taken {
            kill_and_reap_bounded(&mut child);
        }
        return (WARM_TIMEOUT_MSG.to_owned(), None);
    }
    if let Ok(Some(result)) = rx.recv_timeout(timeout) {
        return result;
    }
    let killed = slot.lock().unwrap_or_else(PoisonError::into_inner).as_mut().is_some_and(|c| {
        c.kill().ok();
        true
    });
    let result = rx.recv_timeout(WARM_REAP_WAIT).ok().flatten();
    result.filter(|_| !killed).unwrap_or_else(|| (WARM_TIMEOUT_MSG.to_owned(), None))
}

fn unlocked(partial: &Path) -> bool {
    match std::fs::OpenOptions::new().read(true).write(true).open(partial) {
        Ok(file) => file.try_lock().is_ok(),
        Err(err) => err.kind() == std::io::ErrorKind::NotFound,
    }
}
