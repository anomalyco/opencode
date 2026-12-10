//! The one engine download job of the process, shared by every window's host: started quietly
//! once a launch is over and finds no engine this build accepts (`Mode::Launch`), by a page that
//! waits for the engine (`Mode::Urgent`), or once a run after the first page opens to fetch a
//! newer release (`Mode::Update`), and never twice. A page that opens while it runs joins it and
//! shows where it is.
//!
//! Archive streaming, split-CEF staging, trust verification, and pacing live in [`install`].

mod install;

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use rune::Waker;
use rune::time::Instant;

use crate::background;
use crate::download::Cut;
use crate::installer::{self, EngineStatus, Failure, Fault};
use crate::machine::{EngineEffect, EngineEvent, SharedEngine};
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

/// Whether the partial/unpacking files of a try are currently open (`Prefetch::wait_closed`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Files {
    Closed,
    Open,
}

/// How long the quit waits for the job to close its files.
const QUIT_WAIT: Duration = Duration::from_millis(500);

/// A host whose page waits for the job: it hears every status.
struct Watcher {
    shared: Arc<Mutex<SharedEngine>>,
    waker: Option<Waker>,
}

struct Ctl {
    run: State,
    watchers: Vec<Watcher>,
    hosts: Vec<(Weak<Mutex<SharedEngine>>, Option<Waker>)>,
    shown: EngineStatus,
    kicks: u64,
    launched: bool,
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
    nudge: Condvar,
    closed: Condvar,
}

impl Default for Prefetch {
    fn default() -> Self {
        let ctl = Ctl {
            run: State::Idle,
            watchers: Vec::new(),
            hosts: Vec::new(),
            shown: EngineStatus::NotInstalled,
            kicks: 0,
            launched: false,
            files: Files::Closed,
        };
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

    /// Starts a job for `mode`, or when one runs and a page waits, joins it.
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
            // A page already watching hears every report; telling it again each poll wakes it forever.
            let joining = !ctl.watchers.iter().any(|w| Arc::ptr_eq(&w.shared, shared));
            if joining {
                ctl.watchers.push(Watcher { shared: shared.clone(), waker: waker.clone() });
            }
            if effect == Some(Effect::Nudge)
                && joining
                && matches!(ctl.shown, EngineStatus::Downloading { .. } | EngineStatus::Verifying)
            {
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

    pub(super) fn files(&self, files: Files) {
        self.lock().files = files;
        self.closed.notify_all();
    }

    pub(crate) fn wait_closed(&self) -> bool {
        let ctl = self.lock();
        let (ctl, _) = self
            .closed
            .wait_timeout_while(ctl, QUIT_WAIT, |c| c.files == Files::Open)
            .unwrap_or_else(PoisonError::into_inner);
        ctl.files == Files::Closed
    }

    pub(crate) fn network_changed(&self) {
        let mut ctl = self.lock();
        if ctl.run == State::Idle {
            return;
        }
        ctl.kicks = ctl.kicks.wrapping_add(1);
        drop(ctl);
        self.nudge.notify_all();
    }

    pub(super) fn mode(&self) -> Option<Mode> {
        let run = self.lock().run;
        match run {
            State::Running(mode) => Some(mode),
            State::Idle => None,
        }
    }

    fn engine_starts(&self) -> bool {
        self.lock().hosts.iter().filter_map(|(host, _)| host.upgrade()).any(|host| {
            let host = host.lock().unwrap_or_else(PoisonError::into_inner);
            host.is_connected() || host.status() == EngineStatus::Connecting
        })
    }

    fn watches_source(&self) -> bool {
        self.lock().launched
    }

    pub(super) fn report(&self, next: EngineStatus) {
        let mut ctl = self.lock();
        if ctl.run != State::Running(Mode::Urgent) {
            ctl.shown = next;
            return;
        }
        let wakes: Vec<Waker> = ctl
            .watchers
            .iter()
            .filter_map(|w| tell(&w.shared, w.waker.as_ref(), EngineEvent::InstallStatus(next.clone())))
            .collect();
        ctl.shown = next;
        drop(ctl);
        wake_all(wakes);
    }

    fn note(&self, next: EngineStatus) {
        self.lock().shown = next;
    }

    fn wait(&self, for_: Duration, network: bool) {
        let ctl = self.lock();
        let kicks = ctl.kicks;
        self.nudge
            .wait_timeout_while(ctl, for_, |c| {
                matches!(c.run, State::Running(Mode::Launch | Mode::Update)) && !(network && c.kicks != kicks)
            })
            .ok();
    }

    fn finish_round(&self, status: EngineStatus, ev: Event, host_event: Option<impl Fn() -> EngineEvent>) {
        let mut ctl = self.lock();
        let mut wakes = ctl.release_watchers(&status);
        if let Some(make) = host_event {
            wakes.extend(ctl.each_host(make));
        }
        ctl.shown = status;
        ctl.run = step(ctl.run, ev).0;
        drop(ctl);
        wake_all(wakes);
    }

    fn unlisted(&self, fault: Fault) {
        let status = EngineStatus::Failed(fault.clone().into());
        self.finish_round(status, Event::Unlisted, Some(|| EngineEvent::ProbeUnavailable(fault.clone())));
    }

    fn listed(&self) {
        let wakes = self.lock().each_host(|| EngineEvent::ProbePublished);
        wake_all(wakes);
    }

    fn end(&self, last: EngineStatus) {
        let notify = (last == EngineStatus::Installed).then_some(|| EngineEvent::Fetched);
        self.finish_round(last, Event::Finished, notify);
    }

    fn give_up(&self) -> bool {
        let mut ctl = self.lock();
        if !ctl.watchers.is_empty() {
            return false;
        }
        ctl.run = step(ctl.run, Event::Finished).0;
        true
    }
}

pub(super) struct Job {
    pub(super) ctl: Arc<Prefetch>,
}

impl Job {
    fn run(self, root: &Path) {
        let mut attempts = 0;
        let low = Arc::new(AtomicBool::new(false));
        let mut unlisted = false;
        let mut reached_partial: Option<PathBuf> = None;
        let (mut reached, mut stalls) = (0, 0);
        loop {
            let Some(mode) = self.ctl.mode() else { break };
            self.pace_thread(mode, false, &low);
            let installed = installer::installed();
            if mode == Mode::Launch && installed.is_some() {
                rune::marks::mark("browser.engine.probe.installed");
                self.ctl.end(EngineStatus::Installed);
                break;
            }
            if mode != Mode::Urgent && let Some(reason) = background::pause_reason(mode == Mode::Update) {
                log(&format!("browser engine: background download waits ({})", reason.describe()));
                self.ctl.note(EngineStatus::Paused(reason));
                self.ctl.wait(PAUSED_RECHECK, true);
                continue;
            }
            rune::marks::mark("browser.engine.probe.index");
            let release = match source::latest() {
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
                    if mode != Mode::Update {
                        installer::remove_old(root, release.version);
                    }
                    installer::sweep_partials(root);
                    let quiet = self.ctl.mode().filter(|&now| now != Mode::Urgent);
                    self.ctl.end(EngineStatus::Installed);
                    if let Some(quiet) = quiet && let Some(engine) = installer::installed() {
                        self.warm(&engine.bin, quiet);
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

    fn warm(&self, bin: &Path, mode: Mode) {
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
        let started = Instant::now();
        let mut command = std::process::Command::new(bin);
        command
            .arg("--print-cef-dir")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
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
        let peak = background::peak_memory(&child)
            .map_or_else(String::new, |bytes| format!(", peak {} MB", bytes.div_ceil(1_000_000)));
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

fn unlocked(partial: &Path) -> bool {
    match std::fs::OpenOptions::new().read(true).write(true).open(partial) {
        Ok(file) => file.try_lock().is_ok(),
        Err(err) => err.kind() == std::io::ErrorKind::NotFound,
    }
}

fn tell(shared: &Mutex<SharedEngine>, waker: Option<&Waker>, event: EngineEvent) -> Option<Waker> {
    let effect = shared.lock().unwrap_or_else(PoisonError::into_inner).step(event);
    matches!(effect, EngineEffect::Wake).then(|| waker.cloned()).flatten()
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

pub(super) fn log(line: &str) {
    eprintln!("{line}");
}