//! The one engine download job of the process, shared by every window's host: started quietly
//! once a launch is over and finds no engine this build accepts (`Mode::Launch`), by a page that
//! waits for the engine (`Mode::Urgent`), or once a run after the first page opens to fetch a
//! newer release (`Mode::Update`), and never twice. A page that opens while it runs joins it and
//! shows where it is.
//!
//! Archive streaming, split-CEF staging, trust verification, and pacing live in [`install`].

mod install;
mod job;

use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use rune::Waker;

use crate::background;
use crate::installer::{self, EngineStatus, Fault};
use crate::machine::{EngineEffect, EngineEvent, SharedEngine};
use crate::source;

use job::Job;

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
    std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("{line}\n")).ok();
}