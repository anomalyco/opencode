//! The one engine download job of the process, shared by every window's host: started quietly
//! once a launch is over and finds no engine this build accepts (`Mode::Launch`), by a page that
//! waits for the engine (`Mode::Urgent`), or once a run after the first page opens to fetch a
//! newer release (`Mode::Update`), and never twice. A page that opens while it runs joins it and
//! shows where it is.
//!
//! A launch's fetch runs on a background-priority thread and says nothing to the windows: it
//! waits while the OS reports a metered connection or its battery saver, leaves the disk some
//! room, waits for the network when the source is out of reach, and stops for the run when a try
//! can't help (no room, bytes that don't check out twice). An update also runs throttled and
//! waits on battery power. When a page waits the job goes on at full speed and normal priority,
//! and what it does shows in the pane.
//!
//! The job reads the source's index, then streams the archive into place: the bytes land in a
//! partial file that a later try (or a later run) resumes, unpack as they arrive, and the folder
//! moves into place only once the archive's hash and the trust rule pass. The partial file is
//! locked while it downloads, so a second copy of the app never downloads it too: it follows the
//! first one's progress instead. A connection that goes silent is dropped (`download::Cut::Stalled`)
//! and the download goes on from the partial file: at once the first time, and at once for a page
//! that began to wait meanwhile, with the backoff after that.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;
use rune::time::Instant;

use rune::Waker;

use crate::background;
use crate::cef_runtime;
use crate::download::{Body, Cut, Pace};
use crate::installer::{self, ENGINE_BUNDLE_NAME, EngineStatus, Failure, Fault, Version, err_write};
use crate::machine::{EngineEffect, EngineEvent, SharedEngine};
use crate::source::{self, Artifact, Payload, Release};
use crate::trust::Verifier;
use crate::unpack;

/// An update's bandwidth: 2 MB/s, about a minute for the whole engine.
const BACKGROUND_RATE: u64 = 2_000_000;
/// How often a running quiet download asks the OS whether to pause.
const PAUSE_CHECK: Duration = Duration::from_secs(5);
/// How often a paused download asks again.
const PAUSED_RECHECK: Duration = Duration::from_secs(60);
/// A quiet job's tries at a source that answers with errors before it waits for the next run.
const MAX_ATTEMPTS: u32 = 6;
/// What a launch's fetch leaves free on the disk beyond what the engine needs: 1 GiB. A page
/// that waits installs with less.
const LAUNCH_HEADROOM: u64 = 1 << 30;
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

static STAGING_SEQ: AtomicU64 = AtomicU64::new(1);

/// What a job is for, which sets its pace and what it reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// A page waits for the engine: full speed, normal priority, no pausing, one try, and every
    /// step shows in the pane.
    Urgent,
    /// The app is up and no engine this build accepts is installed: full speed on a
    /// background-priority thread, quiet (no status, no wake), retried for as long as the
    /// network is the reason.
    Launch,
    /// An engine runs; a newer release installs beside it for its next start, throttled, without
    /// touching the engine's status.
    Update,
}

/// The job's state (one per process).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Running(Mode),
}

#[derive(Clone, Copy, Debug)]
enum Event {
    Start(Mode),
    /// The source lists no engine for this build: the job stays, quietly, to read it again.
    Unlisted,
    Finished,
    /// The app quits: the job stops at its next step.
    Quit,
}

#[derive(Debug, PartialEq)]
enum Effect {
    Spawn(Mode),
    /// Wake the running job's waits.
    Nudge,
}

fn step(state: State, event: Event) -> (State, Option<Effect>) {
    match (state, event) {
        (State::Idle, Event::Start(mode)) => (State::Running(mode), Some(Effect::Spawn(mode))),
        (State::Idle, _) => (State::Idle, None),
        (State::Running(_), Event::Start(Mode::Urgent)) => (State::Running(Mode::Urgent), Some(Effect::Nudge)),
        (State::Running(_), Event::Unlisted) => (State::Running(Mode::Launch), None),
        (_, Event::Finished) => (State::Idle, None),
        (State::Running(_), Event::Quit) => (State::Idle, Some(Effect::Nudge)),
        (other, _) => (other, None),
    }
}

/// The files a try writes (the partial download, and what it unpacks from it as it arrives).
///
/// A process that ends while they are open leaves their close to its own teardown, and Windows
/// Defender scans a half-written DLL inside that close, at 50 to 70 ms per MiB (the process's
/// last thread, in `PspRundownSingleProcess`, `ObKillProcess`, `ExSweepHandleTable`,
/// `IopCloseFile`, `MpPreCleanup`, `MpScanFile`):
/// with `libcef.dll` half unpacked the old app, already ended, was not released for 2.9 to 6.9 s
/// at "Install and restart" (four of five real updates with the download running), and the new
/// window came that much later. Closed by the job itself the same file costs the process
/// nothing, so the quit waits for `Closed` (`Prefetch::wait_closed`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Files {
    Closed,
    Open,
}

/// How long the quit waits for the job to close its files: past it the process ends as it did
/// before, and its teardown closes them.
const QUIT_WAIT: Duration = Duration::from_millis(500);

/// A host whose page waits for the job: it hears every status.
struct Watcher {
    shared: Arc<Mutex<SharedEngine>>,
    waker: Option<Waker>,
}

struct Ctl {
    run: State,
    watchers: Vec<Watcher>,
    /// Every host that asked this run (a window that closed drops out): they hear whether the
    /// source publishes an engine, and that a quiet job installed one.
    hosts: Vec<(Weak<Mutex<SharedEngine>>, Option<Waker>)>,
    /// Where the job is: what a page that joins now shows.
    shown: EngineStatus,
    /// Counts the network's changes: a wait for the network ends at the next one.
    kicks: u64,
    /// A launch asked: a source that publishes nothing is read again every hour.
    launched: bool,
    /// Whether a try has the files it writes open.
    files: Files,
}

impl Ctl {
    /// Steps every live host with `event`; the wakers of those it changed.
    fn each_host(&mut self, event: impl Fn() -> EngineEvent) -> Vec<Waker> {
        self.hosts.retain(|(host, _)| host.strong_count() > 0);
        self.hosts
            .iter()
            .filter_map(|(host, waker)| {
                let host = host.upgrade()?;
                tell(&host, waker.as_ref(), event())
            })
            .collect()
    }

    /// Gives every waiting page `status` and lets them go; the wakers of those it changed.
    fn release_watchers(&mut self, status: &EngineStatus) -> Vec<Waker> {
        std::mem::take(&mut self.watchers)
            .iter()
            .filter_map(|w| tell(&w.shared, w.waker.as_ref(), EngineEvent::InstallStatus(status.clone())))
            .collect()
    }
}

pub(crate) struct Prefetch {
    ctl: Mutex<Ctl>,
    /// Wakes the job's waits early (a page waits now, the network changed).
    nudge: Condvar,
    /// Wakes the quit's wait when a try has closed its files.
    closed: Condvar,
}

impl Default for Prefetch {
    fn default() -> Self {
        let ctl = Ctl { run: State::Idle, watchers: Vec::new(), hosts: Vec::new(), shown: EngineStatus::NotInstalled, kicks: 0, launched: false, files: Files::Closed };
        Self { ctl: Mutex::new(ctl), nudge: Condvar::new(), closed: Condvar::new() }
    }
}

impl Prefetch {
    /// The process's job: every window's host starts and joins the same one.
    pub(crate) fn global() -> Arc<Self> {
        static JOB: OnceLock<Arc<Prefetch>> = OnceLock::new();
        JOB.get_or_init(Arc::default).clone()
    }

    fn lock(&self) -> MutexGuard<'_, Ctl> {
        self.ctl.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts a job for `mode`, or when one runs and a page waits, joins it: the job goes on at
    /// full speed and the page shows where it is. Without a source, a page waiting hears the
    /// browser isn't available, and nothing else starts.
    pub(crate) fn start(self: &Arc<Self>, mode: Mode, shared: &Arc<Mutex<SharedEngine>>, waker: Option<Waker>) {
        if !source::configured() {
            if mode == Mode::Urgent {
                set(shared, waker.as_ref(), EngineStatus::Failed(Fault::NotPublished.into()));
            }
            return;
        }
        let Some(root) = installer::try_engines_root() else {
            if mode == Mode::Urgent {
                set(shared, waker.as_ref(), EngineStatus::Failed(Fault::Dirs(installer::NO_DIRS).into()));
            }
            return;
        };
        let mut ctl = self.lock();
        ctl.hosts.retain(|(host, _)| host.strong_count() > 0);
        if !ctl.hosts.iter().any(|(host, _)| std::ptr::eq(host.as_ptr(), Arc::as_ptr(shared))) {
            ctl.hosts.push((Arc::downgrade(shared), waker.clone()));
        }
        ctl.launched |= mode == Mode::Launch;
        let (next, effect) = step(ctl.run, Event::Start(mode));
        ctl.run = next;
        let mut wake = None;
        if mode == Mode::Urgent {
            if !ctl.watchers.iter().any(|w| Arc::ptr_eq(&w.shared, shared)) {
                ctl.watchers.push(Watcher { shared: shared.clone(), waker: waker.clone() });
            }
            // The download it joins shows at once, where it is.
            if effect == Some(Effect::Nudge) && matches!(ctl.shown, EngineStatus::Downloading { .. } | EngineStatus::Verifying) {
                wake = tell(shared, waker.as_ref(), EngineEvent::InstallStatus(ctl.shown.clone()));
            }
        } else if mode == Mode::Launch
            && effect.is_none()
            && let EngineStatus::Failed(ref failure) = ctl.shown
            && matches!(failure.fault, Fault::NotPublished | Fault::Incompatible { .. })
        {
            wake = tell(shared, waker.as_ref(), EngineEvent::ProbeUnavailable(failure.fault.clone()));
        }
        drop(ctl);
        match effect {
            Some(Effect::Spawn(_)) => {
                let job = Job { ctl: self.clone() };
                if std::thread::Builder::new().name("opencode-browser-install".into()).spawn(move || job.run(&root)).is_err() {
                    self.end(EngineStatus::Failed(Fault::Launch("no thread to download it on".to_owned()).into()));
                }
            }
            Some(Effect::Nudge) => self.nudge.notify_all(),
            None => {}
        }
        if let Some(wake) = wake {
            wake();
        }
    }

    /// The app quits: the job stops at its next step (its partial file stays, and the next run
    /// goes on from it) and its threads get normal priority back. `wait_closed` then waits for
    /// its files.
    pub(crate) fn quit(&self) {
        let mut ctl = self.lock();
        let (next, effect) = step(ctl.run, Event::Quit);
        ctl.run = next;
        drop(ctl);
        if effect == Some(Effect::Nudge) {
            self.nudge.notify_all();
            background::lift_for_quit();
        }
    }

    /// A try opens the files it writes, or has closed them all.
    fn files(&self, files: Files) {
        self.lock().files = files;
        self.closed.notify_all();
    }

    /// The quit's last step, after `quit`: waits until the job has closed the files it writes,
    /// `QUIT_WAIT` at most. False when they are still open.
    pub(crate) fn wait_closed(&self) -> bool {
        let ctl = self.lock();
        let (ctl, _) = self.closed.wait_timeout_while(ctl, QUIT_WAIT, |c| c.files == Files::Open).unwrap_or_else(PoisonError::into_inner);
        ctl.files == Files::Closed
    }

    /// The network changed: a job that waits for it tries again now.
    pub(crate) fn network_changed(&self) {
        let mut ctl = self.lock();
        if ctl.run == State::Idle {
            return;
        }
        ctl.kicks = ctl.kicks.wrapping_add(1);
        drop(ctl);
        self.nudge.notify_all();
    }

    fn mode(&self) -> Option<Mode> {
        match self.lock().run {
            State::Running(mode) => Some(mode),
            State::Idle => None,
        }
    }

    /// Whether a window's engine starts or runs.
    fn engine_starts(&self) -> bool {
        self.lock().hosts.iter().filter_map(|(host, _)| host.upgrade()).any(|host| {
            let host = host.lock().unwrap_or_else(PoisonError::into_inner);
            host.is_connected() || host.status() == EngineStatus::Connecting
        })
    }

    /// Whether a source that publishes nothing is watched (a launch asked this run).
    fn watches_source(&self) -> bool {
        self.lock().launched
    }

    /// Where the job is now: the pages that wait hear it, and a quiet job keeps it for a page
    /// that joins.
    fn report(&self, next: EngineStatus) {
        let mut ctl = self.lock();
        if ctl.run != State::Running(Mode::Urgent) {
            ctl.shown = next;
            return;
        }
        let wakes: Vec<Waker> = ctl.watchers.iter().filter_map(|w| tell(&w.shared, w.waker.as_ref(), EngineEvent::InstallStatus(next.clone()))).collect();
        ctl.shown = next;
        drop(ctl);
        wake_all(wakes);
    }

    /// Where a quiet job is (paused, waiting for its next try): never shown as it is, since a
    /// page that joins makes the job go on at once.
    fn note(&self, next: EngineStatus) {
        self.lock().shown = next;
    }

    /// Waits `for_`, or until a page waits or the job stops; with `network`, also until the
    /// network changes.
    fn wait(&self, for_: Duration, network: bool) {
        let ctl = self.lock();
        let kicks = ctl.kicks;
        self.nudge
            .wait_timeout_while(ctl, for_, |c| matches!(c.run, State::Running(Mode::Launch | Mode::Update)) && !(network && c.kicks != kicks))
            .ok();
    }

    /// The source lists no engine this build accepts: the pages that wait hear it and stop
    /// waiting, every idle host hears it, and the job stays to read the source again.
    fn unlisted(&self, fault: Fault) {
        let mut ctl = self.lock();
        let failed = EngineStatus::Failed(fault.clone().into());
        let mut wakes = ctl.release_watchers(&failed);
        wakes.extend(ctl.each_host(|| EngineEvent::ProbeUnavailable(fault.clone())));
        ctl.shown = failed;
        ctl.run = step(ctl.run, Event::Unlisted).0;
        drop(ctl);
        wake_all(wakes);
    }

    /// The source lists an engine again.
    fn listed(&self) {
        let wakes = self.lock().each_host(|| EngineEvent::ProbePublished);
        wake_all(wakes);
    }

    /// The job ends with `last` (installed, or why a page's download failed): every page that
    /// waits hears it, one that joined since the job last reported too.
    fn end(&self, last: EngineStatus) {
        let mut ctl = self.lock();
        let mut wakes = ctl.release_watchers(&last);
        if last == EngineStatus::Installed {
            wakes.extend(ctl.each_host(|| EngineEvent::Fetched));
        }
        ctl.shown = last;
        ctl.run = step(ctl.run, Event::Finished).0;
        drop(ctl);
        wake_all(wakes);
    }

    /// A quiet job stops for this run. False when a page joined meanwhile: the job goes on for it.
    fn give_up(&self) -> bool {
        let mut ctl = self.lock();
        if !ctl.watchers.is_empty() {
            return false;
        }
        ctl.run = step(ctl.run, Event::Finished).0;
        true
    }
}

struct Job {
    ctl: Arc<Prefetch>,
}

impl Job {
    fn run(self, root: &Path) {
        let mut attempts = 0;
        // A launch's fetch runs at background priority throughout. An update's index check and
        // pause answer come at normal priority (they're small, and a busy machine would starve
        // them for minutes); its download sets its pace.
        let low = Arc::new(AtomicBool::new(false));
        let mut unlisted = false;
        // What the partial file held at the last failed try, and the silent connections since it
        // last grew: a download that still gets somewhere starts its tries and its backoff anew.
        // Tracked per active partial path so switching from the CEF phase to the wrapper phase
        // starts its progress and retry counters fresh.
        let mut reached_partial: Option<PathBuf> = None;
        let mut reached = 0;
        let mut stalls = 0;
        loop {
            let Some(mode) = self.ctl.mode() else { break };
            self.pace_thread(mode, false, &low);
            let installed = installer::installed();
            // A launch that finds its engine asks the source nothing: a newer release of the same
            // revision is the update's to find, once a page runs.
            if mode == Mode::Launch && installed.is_some() {
                rune::marks::mark("browser.engine.probe.installed");
                self.ctl.end(EngineStatus::Installed);
                break;
            }
            if mode != Mode::Urgent
                && let Some(reason) = background::pause_reason(mode == Mode::Update)
            {
                log(&format!("browser engine: background download waits ({})", reason.describe()));
                self.ctl.note(EngineStatus::Paused(reason));
                self.ctl.wait(PAUSED_RECHECK, true);
                continue;
            }
            rune::marks::mark("browser.engine.probe.index");
            let release = match source::latest() {
                // A page waits and the source is out of reach, but an engine is here: use it.
                Err(_) if installed.is_some() && mode != Mode::Update => {
                    self.ctl.end(EngineStatus::Installed);
                    break;
                }
                // Nothing published for this build (a stale copy, or a revision it rejects): the
                // index is read again every hour, so a running app finds an engine published
                // meanwhile.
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
            // Up to date, or another app sharing the engine folder installed it meanwhile.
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
                    // During Mode::Update the older engine may still be actively running; defer
                    // old-version/CEF removal until sidecar.rs spawns the new version.
                    if mode != Mode::Update {
                        installer::remove_old(root, release.version);
                    }
                    installer::sweep_partials(root);
                    // A page that waits starts the engine itself, now. Else its files load once
                    // here, so the first page doesn't pay their first load.
                    let quiet = self.ctl.mode().filter(|&now| now != Mode::Urgent);
                    self.ctl.end(EngineStatus::Installed);
                    if let Some(quiet) = quiet
                        && let Some(engine) = installer::installed()
                    {
                        self.warm(&engine.bin, quiet);
                    }
                    break;
                }
                Err(Cut::Stopped) => continue,
                Err(cut) => {
                    if let Some((ref partial, _)) = active
                        && reached_partial.as_ref() != Some(partial)
                    {
                        reached_partial = Some(partial.clone());
                        reached = 0;
                        attempts = 0;
                        stalls = 0;
                    }
                    let (have, total) = active.as_ref().map_or((0, 0), |(partial, size)| {
                        (std::fs::metadata(partial).map_or(0, |m| m.len()).min(*size), *size)
                    });
                    if have > std::mem::replace(&mut reached, have) {
                        attempts = 0;
                        stalls = 0;
                    }
                    // A page began to wait during a quiet try that the network then failed: the
                    // page gets its own try, now, from what the partial file holds.
                    let joined = mode != Mode::Urgent && self.ctl.mode() == Some(Mode::Urgent);
                    match cut {
                        Cut::Stalled => {
                            log(&format!("browser engine: the download went silent at {} of {} MB; connecting again", have / 1_000_000, total.div_ceil(1_000_000)));
                            stalls += 1;
                            // Once at once; a source that goes silent again without a new byte
                            // is a failed try, with its backoff.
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
                        // Handled above.
                        Cut::Stopped => continue,
                    }
                }
            };
            // Another app finished the same install while this try ran (and took the partial
            // file with it): the engine is there, whatever this try tripped on.
            if installer::installed().is_some_and(|i| i.version.is_some_and(|v| v >= release.version)) {
                self.ctl.end(EngineStatus::Installed);
                break;
            }
            if self.failed(err, &mut attempts) {
                break;
            }
        }
    }

    /// Loads a newly installed engine's program and libraries once, in the background, and lets
    /// it exit (`--print-cef-dir` returns at the top of the engine's `main`: no Chromium, no
    /// profile, no Keychain, no socket). The OS's first load of newly written images (Windows
    /// Defender scans each one; macOS checks the bundle's signature) took the first page after
    /// an install 4.1 s against 0.4 s for every later start; this pays it before the page comes.
    ///
    /// Considerate about it: the process runs at idle priority, only once the keyboard and
    /// mouse have been still for `WARM_QUIET` (it waits up to `WARM_PATIENCE` for that, then
    /// leaves the first load to the first page), not at all when a page starts the engine
    /// meanwhile, and it is ended if it hasn't exited after `WARM_LIMIT`.
    fn warm(&self, bin: &Path, mode: Mode) {
        let asked = Instant::now();
        loop {
            // After a launch's fetch no engine runs: one that starts now loads the files itself.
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
        let started = Instant::now();
        let mut command = std::process::Command::new(bin);
        command.arg("--print-cef-dir").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        background::idle_priority(&mut command);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(err) => return log(&format!("browser engine: not warmed ({err})")),
        };
        let ran = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.to_string(),
                Ok(None) if started.elapsed() < WARM_LIMIT => std::thread::sleep(Duration::from_millis(50)),
                Ok(None) => {
                    child.kill().ok();
                    child.wait().ok();
                    break "ended: it didn't exit".to_owned();
                }
                Err(err) => break err.to_string(),
            }
        };
        let peak = background::peak_memory(&child).map_or_else(String::new, |bytes| format!(", peak {} MB", bytes.div_ceil(1_000_000)));
        log(&format!("browser engine: warmed in {} µs ({ran}{peak})", started.elapsed().as_micros()));
    }

    /// A try failed: true when the job ended (a page waits and hears why, or a quiet job has
    /// nothing more to try this run), else it waited out its backoff.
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

    /// Another app holds `partial`: follow its progress until the lock releases (returns `true`)
    /// or `FOLLOW_STALLED` elapses without growth (returns `false`).
    fn follow(&self, partial: &Path, size: u64, progress_base: u64, progress_total: u64) -> bool {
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

    /// Installs `release` into `root`: for a split release, reuses an already-verified CEF
    /// runtime under `<root>/cef/<cef_build>/` and downloads only the lightweight wrapper (~1.8–3.4 MB).
    fn install_release(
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
                    let mut progress_base = 0u64;
                    let mut progress_total = wrapper.size;
                    if !cef_runtime::is_installed(root, release.version.cef) {
                        progress_total = cef.size.saturating_add(wrapper.size);
                        self.install_cef(root, release.version.cef, cef, (0, progress_total), active, low)?;
                        progress_base = cef.size;
                    } else {
                        log(&format!(
                            "browser engine: reusing installed CEF {} (downloading {} KB wrapper)",
                            cef_runtime::format_cef(release.version.cef),
                            wrapper.size.div_ceil(1_000),
                        ));
                    }
                    self.install_engine(root, release.version, wrapper, true, (progress_base, progress_total), active, low)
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
        let partial = cef_root.join(format!(".{name}-{}.part", &artifact.sha256[..16]));
        *active = Some((partial.clone(), artifact.size));
        let staging = cef_root.join(format!(".{name}.staging-{}-{}", std::process::id(), STAGING_SEQ.fetch_add(1, Ordering::Relaxed)));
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
    /// its `CodeResources` seals `Chromium Embedded Framework.framework` before fetching the
    /// ~127 MB CEF runtime. After APFS-cloning CEF into `Contents/Frameworks/`, verifies the
    /// *joined* `OpenCode Browser Engine.app` with `codesign --verify --deep --strict`. If the
    /// wrapper does not seal the framework or the joined bundle fails verification, falls back to
    /// the signed combined archive from the same manifest when available.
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
            log(&format!(
                "browser engine: reusing installed CEF {} (downloading {} KB wrapper)",
                cef_runtime::format_cef(version.cef),
                wrapper.size.div_ceil(1_000),
            ));
            wrapper.size
        } else {
            wrapper.size.saturating_add(cef.size)
        };
        let partial = root.join(format!(".{version}-{}.part", &wrapper.sha256[..16]));
        *active = Some((partial.clone(), wrapper.size));
        let staging = root.join(format!(".{version}.staging-{}-{}", std::process::id(), STAGING_SEQ.fetch_add(1, Ordering::Relaxed)));
        let have = std::fs::metadata(&partial).map_or(0, |m| m.len()).min(wrapper.size);
        let need = (wrapper.size - have).saturating_add(wrapper.size.saturating_mul(3));
        let headroom = if self.ctl.mode() == Some(Mode::Launch) { LAUNCH_HEADROOM } else { 0 };
        if let Some(free) = background::free_space(root).filter(|&free| free < need.saturating_add(headroom)) {
            return Err(Cut::Failed(Fault::NoSpace { need, free }));
        }
        std::fs::remove_dir_all(&staging).ok();
        std::fs::create_dir_all(&staging).map_err(|e| Cut::Failed(err_write(&e)))?;
        self.ctl.files(Files::Open);
        let fetched = self.fetch_macos_wrapper(wrapper, &partial, &staging, (0, progress_total), low);
        self.ctl.files(Files::Closed);
        if matches!(fetched, Err(Cut::Failed(Fault::Busy))) && self.follow(&partial, wrapper.size, 0, progress_total) {
            std::fs::remove_dir_all(&staging).ok();
            return Err(Cut::Stopped);
        }
        if matches!(fetched, Err(Cut::Rejected(_))) {
            std::fs::remove_file(&partial).ok();
        }
        if let Err(cut) = fetched {
            if !(matches!(cut, Cut::Stopped) && self.ctl.mode().is_none()) {
                std::fs::remove_dir_all(&staging).ok();
            }
            return Err(cut);
        }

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
        if let Err(e) = std::fs::write(staging.join(installer::TRUST_MARKER), source::marker(&wrapper.trust, &wrapper.sha256)) {
            std::fs::remove_dir_all(&staging).ok();
            return Err(Cut::Failed(err_write(&e)));
        }
        if std::fs::symlink_metadata(&dest).is_ok() && !already_installed() {
            if installer::is_reparse_or_symlink(&dest) {
                std::fs::remove_dir_all(&staging).ok();
                return Err(Cut::Failed(Fault::Write("refusing to replace a link at the engine install path".into())));
            }
            installer::discard(root, version);
        }
        let done = match std::fs::rename(&staging, &dest) {
            Ok(()) => Ok(()),
            Err(_) if already_installed() => Ok(()),
            Err(e) => Err(Cut::Failed(err_write(&e))),
        };
        if done.is_ok() {
            std::fs::remove_file(&partial).ok();
        }
        std::fs::remove_dir_all(&staging).ok();
        done
    }

    #[cfg(target_os = "macos")]
    fn fetch_macos_wrapper(
        &self,
        artifact: &Artifact,
        partial: &Path,
        staging: &Path,
        (progress_base, progress_total): (u64, u64),
        low: &Arc<AtomicBool>,
    ) -> Result<(), Cut> {
        let mut progress = |downloaded_bytes: u64, _total: u64| {
            self.ctl.report(EngineStatus::Downloading {
                downloaded_bytes: progress_base.saturating_add(downloaded_bytes),
                total_bytes: Some(progress_total),
            });
        };
        let mut checked = Instant::now();
        let mut pace = || {
            let Some(mode) = self.ctl.mode() else { return Pace::Stop };
            self.pace_thread(mode, true, low);
            if mode == Mode::Urgent {
                return Pace::Full;
            }
            if checked.elapsed() >= PAUSE_CHECK {
                checked = Instant::now();
                if background::pause_reason(mode == Mode::Update).is_some() {
                    return Pace::Stop;
                }
            }
            if mode == Mode::Update { Pace::Limit(BACKGROUND_RATE) } else { Pace::Quiet }
        };
        let tar_zst = artifact.url.split('?').next().is_some_and(|u| u.ends_with(".tar.zst"));
        let mut body = Body::open(&artifact.url, partial, artifact.size, &mut progress, &mut pace, low).map_err(Cut::Failed)?;
        if body.resumed_at() > 0 {
            log(&format!(
                "browser engine: the download goes on from {} of {} MB",
                body.resumed_at() / 1_000_000,
                artifact.size.div_ceil(1_000_000),
            ));
        }
        if std::io::copy(&mut body, &mut std::io::sink()).is_err() {
            return Err(body.cut().cloned().unwrap_or(Cut::Failed(Fault::Interrupted { have: 0, total: artifact.size })));
        }
        let sha256 = body.finish()?;
        rune::marks::mark("browser.engine.downloaded");
        self.ctl.report(EngineStatus::Verifying);
        if sha256 != artifact.sha256 {
            return Err(Cut::Rejected(Fault::Corrupt));
        }
        self.keep_pace(low);
        if tar_zst {
            let mut archive = std::io::BufReader::new(std::fs::File::open(partial).map_err(|e| Cut::Failed(err_write(&e)))?);
            let mut unpacked = |_file: &Path| {
                self.keep_pace(low);
            };
            unpack::tar_zst(&mut archive, staging, &mut unpacked).map_err(unpack::UnpackError::cut)?;
        } else {
            unzip(partial, staging)?;
        }
        Ok(())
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
        let partial = root.join(format!(".{version}-{}.part", &artifact.sha256[..16]));
        *active = Some((partial.clone(), artifact.size));
        let staging = root.join(format!(".{version}.staging-{}-{}", std::process::id(), STAGING_SEQ.fetch_add(1, Ordering::Relaxed)));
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
                    cef_runtime::link_into_bundle(&cef_dir, &stage.join(ENGINE_BUNDLE_NAME))
                        .map_err(|err| {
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
                        let executable = program.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o100 != 0);
                        if !executable {
                            return Err(Cut::Rejected(Fault::Corrupt));
                        }
                    }
                }
                Ok(())
            },
        )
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
        let have = std::fs::metadata(partial).map_or(0, |m| m.len()).min(artifact.size);
        let need = (artifact.size - have).saturating_add(artifact.size.saturating_mul(3));
        let headroom = if self.ctl.mode() == Some(Mode::Launch) { LAUNCH_HEADROOM } else { 0 };
        if let Some(free) = background::free_space(parent).filter(|&free| free < need.saturating_add(headroom)) {
            return Err(Cut::Failed(Fault::NoSpace { need, free }));
        }
        std::fs::remove_dir_all(staging).ok();
        std::fs::create_dir_all(staging).map_err(|e| Cut::Failed(err_write(&e)))?;
        self.ctl.files(Files::Open);
        let result = self.fetch_artifact(artifact, partial, staging, bundle_name, progress, low, finalize);
        self.ctl.files(Files::Closed);
        if matches!(result, Err(Cut::Failed(Fault::Busy))) && self.follow(partial, artifact.size, progress.0, progress.1) {
            std::fs::remove_dir_all(staging).ok();
            return Err(Cut::Stopped);
        }
        if matches!(result, Err(Cut::Rejected(_))) {
            std::fs::remove_file(partial).ok();
        }
        let done = result.and_then(|()| {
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
        });
        if done.is_ok() {
            std::fs::remove_file(partial).ok();
        }
        if !(matches!(done, Err(Cut::Stopped)) && self.ctl.mode().is_none()) {
            std::fs::remove_dir_all(staging).ok();
        }
        done
    }

    #[allow(clippy::too_many_arguments)]
    fn fetch_artifact(
        &self,
        artifact: &Artifact,
        partial: &Path,
        staging: &Path,
        bundle_name: &str,
        (progress_base, progress_total): (u64, u64),
        low: &Arc<AtomicBool>,
        finalize: impl FnOnce(&Path) -> Result<(), Cut>,
    ) -> Result<(), Cut> {
        let mut progress = |downloaded_bytes: u64, _total: u64| {
            self.ctl.report(EngineStatus::Downloading {
                downloaded_bytes: progress_base.saturating_add(downloaded_bytes),
                total_bytes: Some(progress_total),
            });
        };
        let mut checked = Instant::now();
        let mut pace = || {
            let Some(mode) = self.ctl.mode() else { return Pace::Stop };
            self.pace_thread(mode, true, low);
            if mode == Mode::Urgent {
                return Pace::Full;
            }
            if checked.elapsed() >= PAUSE_CHECK {
                checked = Instant::now();
                if background::pause_reason(mode == Mode::Update).is_some() {
                    return Pace::Stop;
                }
            }
            if mode == Mode::Update { Pace::Limit(BACKGROUND_RATE) } else { Pace::Quiet }
        };
        let verifier = Verifier::new(&artifact.trust);
        let mut unpacked = |file: &Path| {
            self.keep_pace(low);
            verifier.file(file);
        };
        let tar_zst = artifact.url.split('?').next().is_some_and(|u| u.ends_with(".tar.zst"));
        #[cfg(not(target_os = "macos"))]
        if !tar_zst {
            return Err(Cut::Rejected(Fault::Corrupt));
        }
        let mut body = Body::open(&artifact.url, partial, artifact.size, &mut progress, &mut pace, low).map_err(Cut::Failed)?;
        let stream_unpack = tar_zst && body.resumed_at() == 0;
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
        self.keep_pace(low);
        verifier.finish(&staging.join(bundle_name)).map_err(Cut::Rejected)?;
        rune::marks::mark("browser.engine.verified");
        finalize(staging)?;
        std::fs::write(staging.join(installer::TRUST_MARKER), source::marker(&artifact.trust, &artifact.sha256))
            .map_err(|e| Cut::Failed(err_write(&e)))?;
        Ok(())
    }

    /// The thread's priority for `mode`: normal when a page waits, background for a launch's
    /// fetch throughout, and for an update while it downloads and unpacks (`working`).
    /// The thread that reads the network follows `low` (`download::Watched`).
    fn pace_thread(&self, mode: Mode, working: bool, low: &AtomicBool) {
        let want = match mode {
            Mode::Urgent => false,
            Mode::Launch => true,
            Mode::Update => working,
        };
        if low.swap(want, Ordering::Relaxed) != want {
            background::set_background_priority(want);
        }
    }

    /// `pace_thread` for the job's mode now, while it downloads, unpacks or checks.
    fn keep_pace(&self, low: &AtomicBool) {
        if let Some(mode) = self.ctl.mode() {
            self.pace_thread(mode, true, low);
        }
    }
}

/// How long a quiet job waits before its next try after `fault`; `None` when it stops for this
/// run (a page that opens tries again itself, and shows why if it fails too).
fn retry_after(fault: &Fault, attempts: u32, mode: Mode) -> Option<Duration> {
    let backoff = Duration::from_secs(15 << attempts.min(6)).min(Duration::from_secs(15 * 60));
    let more = attempts < MAX_ATTEMPTS;
    match fault {
        // Out of reach, or cut short: another try costs nothing (a cut download resumes), so a
        // launch's fetch waits for the network as long as it takes. A development build's
        // loopback stand-in that isn't running is left alone after a few tries.
        Fault::Unreachable { .. } | Fault::Interrupted { .. } => (more || (mode == Mode::Launch && !source::local())).then_some(backoff),
        Fault::Server { .. } | Fault::Blocked { .. } | Fault::Unexpected { .. } => more.then_some(backoff),
        // Bytes that didn't check out are gone: one more download, then it's a page's to try.
        Fault::Corrupt | Fault::Untrusted(_) => (attempts < 2).then_some(backoff),
        // No room, no memory, a folder that can't be written, nothing published: another try
        // changes nothing.
        _ => None,
    }
}

/// Whether `fault` is the network's, so a change of network is worth a try at once.
fn network_fault(fault: &Fault) -> bool {
    matches!(fault, Fault::Unreachable { .. } | Fault::Interrupted { .. } | Fault::Server { .. } | Fault::Blocked { .. } | Fault::Unexpected { .. })
}

/// Whether no app holds the partial file's lock (or the file is gone).
fn unlocked(partial: &Path) -> bool {
    match std::fs::OpenOptions::new().read(true).write(true).open(partial) {
        Ok(file) => file.try_lock().is_ok(),
        Err(err) => err.kind() == std::io::ErrorKind::NotFound,
    }
}

/// macOS's bundle zip, with its links and attributes (`ditto`), into `staging`.
#[cfg(target_os = "macos")]
fn unzip(archive: &Path, staging: &Path) -> Result<(), Cut> {
    let ok = std::process::Command::new("/usr/bin/ditto").args(["-x", "-k"]).arg(archive).arg(staging).status().is_ok_and(|s| s.success());
    if ok { Ok(()) } else { Err(Cut::Rejected(Fault::Corrupt)) }
}

/// Steps `shared` with `event`; its window's waker when the step asks for a wake.
fn tell(shared: &Mutex<SharedEngine>, waker: Option<&Waker>, event: EngineEvent) -> Option<Waker> {
    matches!(shared.lock().unwrap_or_else(PoisonError::into_inner).step(event), EngineEffect::Wake).then(|| waker.cloned()).flatten()
}

fn wake_all(wakes: Vec<Waker>) {
    for wake in wakes {
        wake();
    }
}

fn set(shared: &Mutex<SharedEngine>, waker: Option<&Waker>, next: EngineStatus) {
    if let Some(wake) = tell(shared, waker, EngineEvent::InstallStatus(next)) {
        wake();
    }
}

fn log(line: &str) {
    eprintln!("{line}");
}
