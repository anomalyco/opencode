//! The updater as a host service: plain data in, plain data out, so any UI can drive it (today
//! the app's own Settings section and sidebar pill; later a plugin drawing Desktop's
//! updater UI).
//!
//! - **State** ([`Snapshot`]): the machine's view (`UpdaterState`: disabled, idle, checking,
//!   downloading, up to date, ready, download required, installing, error), the download's [`Progress`], and the
//!   running version and feed channel. [`UpdaterService::revision`] grows whenever any of it
//!   changes.
//! - **Actions**: [`UpdaterService::check`] and [`UpdaterService::install`] each return a
//!   [`Ticket`]; [`UpdaterService::take_answer`] gives its [`Answer`] once the machine settles it
//!   (what the check found, or whether the install handed off), which is what Desktop's toasts
//!   report.
//! - **Lifecycle**: [`UpdaterService::poll`] on the app's thread feeds the worker's results to the
//!   machine and costs nothing at rest; [`UpdaterService::take_quit`] says the app must quit into
//!   the update; [`UpdaterService::quitting`] installs a ready update as the app quits.
//!
//! A serial [`rune::task::queue`] runs the platform's blocking work off the UI thread (borrowing a
//! shared task-pool worker only while active, holding zero idle OS threads at rest), and
//! [`rune::task::spawn_after`] drives the periodic check schedule. It first makes the platform
//! updater (reading the install, and on Windows the running exe's signature), then runs feed
//! reads, downloads, verification, the `ready` record and the handoff, with the first check
//! [`feed::initial_delay`] after it's up, then every [`feed::INTERVAL`].

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::Waker;
use rune::time::Instant;

use super::feed;
use super::machine::{self, Attempt, Effect, Event, Plan, State, View};
use super::platform::Platform;

/// A caller's check or install, answered by [`UpdaterService::take_answer`].
pub type Ticket = u64;

/// Makes the platform updater on the worker thread; `None` when this build has no updater.
pub type MakePlatform = Box<dyn FnOnce() -> Option<Arc<dyn Platform>> + Send>;

/// The download under way: bytes so far of `total`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub downloaded: u64,
    pub total: u64,
}

/// Everything a UI draws of the updater.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub state: View,
    /// While downloading.
    pub progress: Option<Progress>,
    /// The running build's version, as the feed names releases.
    pub version: String,
    /// The feed channel (`dev`, the only one).
    pub channel: String,
}

/// How a caller's request settled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// What the check found: up to date, ready, an error, or the work already under way.
    Checked(View),
    /// The install handed off and the app quits (`Ok`), or why it couldn't.
    Installed(Result<(), String>),
}

enum Job {
    Init(MakePlatform),
    Check(Attempt),
    Stage(Attempt),
    Install(Attempt),
    External(Attempt, String),
}

enum Message {
    /// The worker made the platform updater; the event is `Event::Started`.
    Started(Arc<dyn Platform>, Event),
    /// The schedule's check is due.
    Tick,
    Event(Event),
}

/// Backoff for repeated automatic staging failures of the same release version so a broken
/// download, verification failure, or full disk does not re-download and unpack the full bundle
/// on every 10-minute scheduled check. A newer feed version or a manual user check/install resets it.
#[derive(Clone, Debug, Default)]
enum StageBackoff {
    #[default]
    Ready,
    Backoff {
        version: String,
        error: String,
        failures: u32,
        /// Next earliest automatic retry; `None` once retries are exhausted for this version.
        retry_at: Option<Instant>,
    },
}

impl StageBackoff {
    fn reset(&mut self) {
        *self = Self::Ready;
    }

    fn record_failure(&mut self, version: String, error: String, now: Instant) {
        let failures = match self {
            Self::Backoff { version: prev, failures, .. } if *prev == version => failures.saturating_add(1),
            _ => 1,
        };
        let retry_at = match failures {
            1 => Some(now + Duration::from_secs(60 * 60)),
            2 => Some(now + Duration::from_secs(4 * 60 * 60)),
            _ => None,
        };
        *self = Self::Backoff { version, error, failures, retry_at };
    }

    fn blocks(&self, version: &str, now: Instant) -> Option<&str> {
        match self {
            Self::Backoff { version: failed, error, retry_at, .. }
                if failed == version && retry_at.is_none_or(|at| now < at) =>
            {
                Some(error.as_str())
            }
            _ => None,
        }
    }
}

pub struct UpdaterService {
    state: State,
    snapshot: Snapshot,
    revision: u64,
    apply_error: Option<String>,
    /// Set once, by `Message::Started`: the machine is past `Starting` and this build updates.
    platform: OnceCell<Arc<dyn Platform>>,
    jobs: rune::task::Queue<Job>,
    messages: Receiver<Message>,
    /// Bytes downloaded and the total, written by the worker.
    progress: Arc<[AtomicU64; 2]>,
    wakers: Arc<Mutex<Vec<Waker>>>,
    /// Set on [`Self::quitting`] or drop so scheduled periodic ticks and queued jobs stop cleanly.
    stopped: Arc<AtomicBool>,
    next: Ticket,
    /// The service's own requests (the schedule's checks, auto-install): nobody takes their answers.
    own: HashSet<Ticket>,
    answers: HashMap<Ticket, Answer>,
    stage_backoff: StageBackoff,
    quit: bool,
}

impl Drop for UpdaterService {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
    }
}

impl UpdaterService {
    /// The service, starting: its serial queue makes the platform updater with `make` off the UI
    /// thread, and `waker` hears when it's up. `version` is this build's until then.
    pub fn start(make: MakePlatform, version: &str, channel: String, waker: Option<Waker>) -> Self {
        let state = machine::init();
        let (msg_tx, messages) = std::sync::mpsc::channel();
        let progress = Arc::new([AtomicU64::new(0), AtomicU64::new(0)]);
        let wakers = Arc::new(Mutex::new(waker.into_iter().collect()));
        let stopped = Arc::new(AtomicBool::new(false));
        let worker = Worker {
            messages: msg_tx,
            wakers: wakers.clone(),
            progress: progress.clone(),
            last_wake: Mutex::new(Instant::now()),
            stopped: stopped.clone(),
        };
        let mut platform: Option<Arc<dyn Platform>> = None;
        let jobs = rune::task::queue("opencode-updater", move |job: Job| {
            worker.handle(job, &mut platform)
        });
        let init_ok = jobs.send(Job::Init(make)).is_ok();
        let snapshot = Snapshot { state: machine::view(&state), progress: None, version: version.to_owned(), channel };
        let mut service = UpdaterService { state, snapshot, revision: 0, apply_error: None, platform: OnceCell::new(), jobs, messages, progress, wakers, stopped, next: 0, own: HashSet::new(), answers: HashMap::new(), stage_backoff: StageBackoff::Ready, quit: false };
        if !init_ok {
            eprintln!("updater: failed to enqueue initialization on task queue");
            service.dispatch(Event::Unavailable);
        }
        service
    }

    /// Wakes waker's event loop whenever the worker has news (each window's).
    pub fn add_waker(&self, waker: Waker) {
        let Ok(mut wakers) = self.wakers.lock() else { return };
        wakers.push(waker);
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// Grows whenever the snapshot changes or an answer lands.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// An out-of-process helper failure recorded since the last run, taken once for a toast.
    pub fn take_apply_error(&mut self) -> Option<String> {
        self.apply_error.take()
    }

    /// Checks the feed now; a ready update stays ready while the check runs.
    pub fn check(&mut self) -> Ticket {
        self.stage_backoff.reset();
        let t = self.ticket();
        self.dispatch(Event::CheckRequested(t));
        t
    }

    /// Restarts into the ready update (a last check first, which may download a newer one).
    pub fn install(&mut self) -> Ticket {
        self.stage_backoff.reset();
        let t = self.ticket();
        self.dispatch(Event::InstallRequested(t));
        t
    }

    /// Ticket `t`'s answer, once.
    pub fn take_answer(&mut self, t: Ticket) -> Option<Answer> {
        self.answers.remove(&t)
    }

    /// Stops waiting on ticket `t`; the shared work carries on.
    pub fn forget(&mut self, t: Ticket) {
        self.answers.remove(&t);
        self.dispatch(Event::WaiterCancelled(t));
    }

    /// Whether an install handed off, without taking it.
    pub fn quit_pending(&self) -> bool {
        self.quit
    }

    /// True once: an install handed off, so the app must quit now.
    pub fn take_quit(&mut self) -> bool {
        std::mem::take(&mut self.quit)
    }

    /// Whether that quit starts the app again ([`Platform::relaunches`]).
    pub fn relaunches(&self) -> bool {
        self.platform.get().is_some_and(|p| p.relaunches())
    }

    /// Feeds the worker's results to the machine; true when the snapshot changed. At rest: one
    /// empty channel read and two atomic loads, no allocation.
    pub fn poll(&mut self) -> bool {
        let before = self.revision;
        loop {
            match self.messages.try_recv() {
                Ok(Message::Started(platform, event)) => {
                    self.snapshot.version = platform.version().to_owned();
                    self.platform.set(platform).ok();
                    self.revision += 1;
                    self.dispatch(event);
                }
                Ok(Message::Tick) => {
                    if super::auto_check_enabled() {
                        let t = self.ticket();
                        self.own.insert(t);
                        self.dispatch(Event::CheckRequested(t));
                    }
                }
                Ok(Message::Event(event)) => self.dispatch(event),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        let progress = matches!(self.snapshot.state, View::Downloading(_)).then(|| Progress { downloaded: self.progress[0].load(Ordering::Relaxed), total: self.progress[1].load(Ordering::Relaxed) });
        if progress != self.snapshot.progress {
            self.snapshot.progress = progress;
            self.revision += 1;
        }
        if self.platform.get().is_some_and(|p| p.auto_install()) && matches!(self.snapshot.state, View::Ready(_)) {
            let t = self.ticket();
            self.own.insert(t);
            self.dispatch(Event::InstallRequested(t));
        }
        self.revision != before || self.quit
    }

    /// The app quits: when opt-in install-on-quit is enabled (`opencode#66501`, `platform.ts`), a
    /// ready update not already installing goes in on the way out on a thread of its own
    /// (`super::finish_quit` waits for it before the process exits).
    pub fn quitting(&mut self) {
        self.stopped.store(true, Ordering::Release);
        if matches!(self.state, State::Ready { ref refresh, .. } if !matches!(refresh, Some(machine::Refresh::Staging { .. })))
            && let Some(platform) = self.platform.get().filter(|p| p.installs_on_quit()).cloned()
        {
            super::install_on_quit(platform);
        }
        self.dispatch(Event::Disposed);
    }

    fn ticket(&mut self) -> Ticket {
        self.next += 1;
        self.next
    }

    fn staging_version(&self, attempt: Attempt) -> Option<&str> {
        match &self.state {
            State::Downloading { attempt: a, version, .. } if *a == attempt => Some(version.as_str()),
            State::Ready { refresh: Some(machine::Refresh::Staging { attempt: a, next, .. }), .. } if *a == attempt => Some(next.as_str()),
            State::Installing { plan: Plan::Staging { attempt: a, next, .. }, .. } if *a == attempt => Some(next.as_str()),
            _ => None,
        }
    }

    fn scheduled_check_only(&self, attempt: Attempt) -> bool {
        let waiters = match &self.state {
            State::Checking { attempt: a, waiters, .. } if *a == attempt => waiters,
            State::Ready { refresh: Some(machine::Refresh::Checking { attempt: a, waiters }), .. } if *a == attempt => waiters,
            _ => return false,
        };
        !waiters.is_empty() && waiters.iter().all(|w| self.own.contains(w))
    }

    fn dispatch(&mut self, mut event: Event) {
        match &event {
            Event::ApplyFailed(why) => self.apply_error = Some(why.clone()),
            Event::StageSucceeded(_) => self.stage_backoff.reset(),
            Event::StageFailed(attempt, err) => {
                if let Some(version) = self.staging_version(*attempt).map(str::to_owned) {
                    self.stage_backoff.record_failure(version, err.clone(), Instant::now());
                }
            }
            Event::CheckSucceeded(attempt, Some(machine::Target::Restart(version)))
                if self.scheduled_check_only(*attempt) =>
            {
                if let Some(reason) = self.stage_backoff.blocks(version, Instant::now()).map(str::to_owned) {
                    event = Event::CheckFailed(*attempt, reason);
                }
            }
            _ => {}
        }
        let (next, effects) = machine::transition(&self.state, event);
        self.state = next;
        let view = machine::view(&self.state);
        if view != self.snapshot.state && !matches!(self.state, State::Disposed(_)) {
            eprintln!("updater: {:?} -> {view:?}", self.snapshot.state);
            if matches!(view, View::Downloading(_)) {
                self.progress[0].store(0, Ordering::Relaxed);
                self.progress[1].store(0, Ordering::Relaxed);
            }
            self.snapshot.state = view;
            self.revision += 1;
        }
        for effect in effects {
            self.run(effect);
        }
    }

    fn run(&mut self, effect: Effect) {
        match effect {
            Effect::Check(a) => self.send(Job::Check(a)),
            Effect::Stage(a) => self.send(Job::Stage(a)),
            Effect::Restart(a) => self.send(Job::Install(a)),
            Effect::External(a, url) => self.send(Job::External(a, url)),
            // A blocking platform call can't be stopped; its stale result is fenced by its attempt.
            Effect::Cancel(_) => {}
            // The staged version (`ready`), in the app's state: memory now, the storage behind.
            Effect::PersistSet(version) => opencode_platform::storage::write_json(super::engine::NAMESPACE, "ready", &serde_json::json!(version)),
            Effect::PersistClear => opencode_platform::storage::delete(super::engine::NAMESPACE, "ready"),
            Effect::ResolveChecks(tickets, view) => self.answer(tickets, |_| Answer::Checked(view.clone())),
            Effect::ResolveInstalls(tickets) => {
                self.answer(tickets, |_| Answer::Installed(Ok(())));
                if matches!(self.state, State::Installing { plan: Plan::Quitting, .. }) {
                    eprintln!("updater: handed off to the update; quitting");
                    self.quit = true;
                }
            }
            Effect::RejectInstalls(tickets, why) => {
                eprintln!("updater: install failed: {why}");
                self.answer(tickets, |_| Answer::Installed(Err(why.clone())));
            }
            Effect::Log(_, message) => eprintln!("updater: {message}"),
        }
    }

    fn answer(&mut self, tickets: Vec<Ticket>, answer: impl Fn(Ticket) -> Answer) {
        for t in tickets {
            if !self.own.remove(&t) {
                self.answers.insert(t, answer(t));
                self.revision += 1;
            }
        }
    }

    fn send(&mut self, job: Job) {
        if let Err(err) = self.jobs.send(job) {
            let reason = "Updater background queue is unavailable".to_owned();
            eprintln!("updater: failed to enqueue background job: {reason}");
            let event = match err.0 {
                Job::Init(_) => Event::Unavailable,
                Job::Check(a) => Event::CheckFailed(a, reason),
                Job::Stage(a) => Event::StageFailed(a, reason),
                Job::Install(a) => Event::RestartFailed(a, reason),
                Job::External(a, _) => Event::ExternalFailed(a, reason),
            };
            self.dispatch(event);
        }
    }
}

/// Owned target moved into `rune::task::spawn_after` to fire periodic update checks without
/// holding a sleeping OS thread between 10-minute intervals.
struct TickTarget {
    messages: Sender<Message>,
    wakers: Arc<Mutex<Vec<Waker>>>,
    stopped: Arc<AtomicBool>,
}

impl TickTarget {
    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    fn send_tick(&self) -> bool {
        if self.messages.send(Message::Tick).is_err() {
            return false;
        }
        wake_all(&self.wakers);
        true
    }
}

fn schedule_tick(target: TickTarget, delay: Duration) {
    if target.is_stopped() {
        return;
    }
    if let Err(err) = rune::task::spawn_after("opencode-updater-tick", delay, move || {
        if target.is_stopped() || !target.send_tick() {
            return;
        }
        schedule_tick(target, feed::INTERVAL);
    }) {
        eprintln!("updater: failed to schedule periodic check: {err}");
    }
}

/// Serial queue handler: makes the platform updater on [`Job::Init`], schedules periodic ticks
/// via [`rune::task::spawn_after`], and runs blocking feed/stage/install calls off the UI thread.
struct Worker {
    messages: Sender<Message>,
    wakers: Arc<Mutex<Vec<Waker>>>,
    progress: Arc<[AtomicU64; 2]>,
    last_wake: Mutex<Instant>,
    stopped: Arc<AtomicBool>,
}

impl Worker {
    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    fn handle(&self, job: Job, platform_slot: &mut Option<Arc<dyn Platform>>) -> ControlFlow<()> {
        if self.is_stopped() {
            return ControlFlow::Break(());
        }
        match job {
            Job::Init(make) => {
                let started = Instant::now();
                let Some(platform) = make() else {
                    eprintln!("updater: none in this build (found in {} µs, off the UI thread)", started.elapsed().as_micros());
                    self.send(Message::Event(Event::Unavailable));
                    return ControlFlow::Break(());
                };
                let persisted = opencode_platform::storage::read_json(super::engine::NAMESPACE, "ready")
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .filter(|v| !v.is_empty());
                let last_error = platform.take_last_error();
                eprintln!("updater: up in {} µs, off the UI thread", started.elapsed().as_micros());
                if !self.send(Message::Started(
                    platform.clone(),
                    Event::Started { current: platform.version().to_owned(), persisted, external: platform.external() },
                )) {
                    return ControlFlow::Break(());
                }
                if let Some(err) = last_error && !self.send(Message::Event(Event::ApplyFailed(err))) {
                    return ControlFlow::Break(());
                }
                *platform_slot = Some(platform);
                schedule_tick(
                    TickTarget {
                        messages: self.messages.clone(),
                        wakers: self.wakers.clone(),
                        stopped: self.stopped.clone(),
                    },
                    feed::initial_delay(),
                );
                ControlFlow::Continue(())
            }
            Job::Check(a) => {
                let Some(platform) = platform_slot.as_ref() else { return ControlFlow::Break(()) };
                let event = match platform.check() {
                    Ok(target) => Event::CheckSucceeded(a, target),
                    Err(e) => Event::CheckFailed(a, e),
                };
                let ok = self.send(Message::Event(event));
                rune::task::idle();
                if ok { ControlFlow::Continue(()) } else { ControlFlow::Break(()) }
            }
            Job::Stage(a) => {
                let Some(platform) = platform_slot.as_ref() else { return ControlFlow::Break(()) };
                let event = match platform.stage(&|done, total| self.downloaded(done, total)) {
                    Ok(()) => Event::StageSucceeded(a),
                    Err(e) => match platform.fallback_download_url() {
                        Some(url) => Event::StageFallback(a, url, e),
                        None => Event::StageFailed(a, e),
                    },
                };
                let ok = self.send(Message::Event(event));
                rune::task::idle();
                if ok { ControlFlow::Continue(()) } else { ControlFlow::Break(()) }
            }
            Job::Install(a) => {
                let Some(platform) = platform_slot.as_ref() else { return ControlFlow::Break(()) };
                let event = match platform.install() {
                    Ok(()) => Event::RestartSucceeded(a),
                    Err(e) => match platform.fallback_download_url() {
                        Some(url) => Event::RestartFallback(a, url, e),
                        None => Event::RestartFailed(a, e),
                    },
                };
                if self.send(Message::Event(event)) { ControlFlow::Continue(()) } else { ControlFlow::Break(()) }
            }
            Job::External(a, url) => {
                let Some(platform) = platform_slot.as_ref() else { return ControlFlow::Break(()) };
                let event = match platform.external_install(&url) {
                    Ok(()) => Event::ExternalSucceeded(a),
                    Err(e) => Event::ExternalFailed(a, e),
                };
                if self.send(Message::Event(event)) { ControlFlow::Continue(()) } else { ControlFlow::Break(()) }
            }
        }
    }

    /// Records the download's progress, waking the app at most ten times a second.
    fn downloaded(&self, done: u64, total: u64) {
        self.progress[0].store(done, Ordering::Relaxed);
        self.progress[1].store(total, Ordering::Relaxed);
        let should_wake = {
            let Ok(mut last) = self.last_wake.lock() else { return };
            if last.elapsed() >= Duration::from_millis(100) || done == total {
                *last = Instant::now();
                true
            } else {
                false
            }
        };
        if should_wake {
            self.wake();
        }
    }

    fn send(&self, message: Message) -> bool {
        if self.messages.send(message).is_err() {
            return false;
        }
        self.wake();
        true
    }

    fn wake(&self) {
        wake_all(&self.wakers);
    }
}

/// Runs every window's waker outside `wakers`' mutex: the list is copied under a tight guard,
/// so a waker that blocks or re-enters the updater never holds up `add_waker` or another tick.
fn wake_all(wakers: &Mutex<Vec<Waker>>) {
    let snapshot: Vec<Waker> = {
        let Ok(wakers) = wakers.lock() else { return };
        wakers.to_vec()
    };
    for w in snapshot {
        w();
    }
}
