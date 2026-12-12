//! The updater as a host service: plain data in, plain data out, so any UI can drive it (today
//! the app's own Settings section and sidebar pill; later a plugin drawing Desktop's
//! updater UI).
//!
//! - **State** ([`Snapshot`]): the machine's view (`UpdaterState`: disabled, idle, checking,
//!   downloading, up to date, ready, download required, installing, error), staging's [`Progress`]
//!   (its [`StagePhase`] and bytes), and the running version and feed channel.
//!   [`UpdaterService::revision`] grows whenever the view changes or an answer lands;
//!   [`UpdaterService::progress_revision`] grows as staging moves, but only while a caller waits on
//!   a check ([`UpdaterService::is_manual_check_active`]), so a silent scheduled download wakes no
//!   window and redraws nothing until it is ready.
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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::Waker;
use rune::time::Instant;

use super::feed;
use super::machine::{self, Attempt, Effect, Event, Plan, State, View};
use super::platform::{Platform, StagePhase};
use super::schedule::{AutoCheckEffect, AutoCheckEvent, AutoCheckState, BuildChannel, StageBackoff};

/// A caller's check or install, answered by [`UpdaterService::take_answer`].
pub type Ticket = u64;

/// Makes the platform updater on the worker thread; `None` when this build has no updater.
pub type MakePlatform = Box<dyn FnOnce() -> Option<Arc<dyn Platform>> + Send>;

/// Staging under way: its step, and that step's bytes so far of `total` (`0` while the step can't
/// say how far it is).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub phase: StagePhase,
    pub downloaded: u64,
    pub total: u64,
}

impl Progress {
    /// How far the step is, 0 to 1, when it can say.
    pub fn fraction(&self) -> Option<f64> {
        (self.total > 0).then(|| (self.downloaded.min(self.total) as f64 / self.total as f64).clamp(0.0, 1.0))
    }
}

/// Everything a UI draws of the updater.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub state: View,
    /// While a release stages: downloading, a silent refresh's download behind a ready update,
    /// or an installation's last download.
    pub progress: Option<Progress>,
    /// The release staging now, which a ready update's silent refresh stages behind `state`'s.
    pub staging: Option<String>,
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

fn is_ready_view(view: &View) -> bool {
    matches!(view, View::Ready(_) | View::DownloadRequired(_))
}

pub struct UpdaterService {
    state: State,
    snapshot: Snapshot,
    revision: u64,
    /// Grows as staging moves while [`Self::is_manual_check_active`].
    progress_revision: u64,
    apply_error: Option<String>,
    /// Set once, by `Message::Started`: the machine is past `Starting` and this build updates.
    platform: OnceCell<Arc<dyn Platform>>,
    jobs: rune::task::Queue<Job>,
    messages: Receiver<Message>,
    /// Staging's progress as the worker last published it.
    progress: Arc<Mutex<Published>>,
    /// Whether a caller waits on a check, so the worker wakes the app for each step of progress;
    /// otherwise only for a new step.
    observed: Arc<AtomicBool>,
    wakers: Arc<Mutex<Vec<Waker>>>,
    /// Set on [`Self::quitting`] or drop so scheduled periodic ticks and queued jobs stop cleanly.
    stopped: Arc<AtomicBool>,
    next: Ticket,
    /// The service's own requests (the schedule's checks, auto-install): nobody takes their answers.
    own: HashSet<Ticket>,
    answers: HashMap<Ticket, Answer>,
    build_channel: BuildChannel,
    auto_check: AutoCheckState,
    stage_backoff: StageBackoff,
    quit: bool,
}

/// Staging's progress as the worker last published it, read whole so a new step is never paired
/// with the last one's bytes, and when (the worker publishes at most ten times a second).
#[derive(Default)]
struct Published {
    progress: Option<Progress>,
    at: Option<Instant>,
}

impl Drop for UpdaterService {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
    }
}

impl UpdaterService {
    /// The service, starting: its serial queue makes the platform updater with `make` off the UI
    /// thread, and `waker` hears when it's up. `version` is this build's until then.
    pub fn start(make: MakePlatform, version: &str, channel: String, build_channel: &str, waker: Option<Waker>) -> Self {
        let state = machine::init();
        let (msg_tx, messages) = std::sync::mpsc::channel();
        let progress = Arc::new(Mutex::new(Published::default()));
        let observed = Arc::new(AtomicBool::new(false));
        let wakers = Arc::new(Mutex::new(waker.into_iter().collect()));
        let stopped = Arc::new(AtomicBool::new(false));
        let worker = Worker {
            messages: msg_tx,
            wakers: wakers.clone(),
            progress: progress.clone(),
            observed: observed.clone(),
            stopped: stopped.clone(),
        };
        let mut platform: Option<Arc<dyn Platform>> = None;
        let jobs = rune::task::queue("opencode-updater", move |job: Job| {
            worker.handle(job, &mut platform)
        });
        let init_ok = jobs.send(Job::Init(make)).is_ok();
        let snapshot = Snapshot { state: machine::view(&state), progress: None, staging: None, version: version.to_owned(), channel };
        let mut service = UpdaterService { state, snapshot, revision: 0, progress_revision: 0, apply_error: None, platform: OnceCell::new(), jobs, messages, progress, observed, wakers, stopped, next: 0, own: HashSet::new(), answers: HashMap::new(), build_channel: BuildChannel::parse(build_channel), auto_check: AutoCheckState::default(), stage_backoff: StageBackoff::Ready, quit: false };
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

    /// Grows whenever the snapshot's view changes or an answer lands; staging's progress alone
    /// never moves it (see [`Self::progress_revision`]).
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Grows as staging's step or bytes move while [`Self::is_manual_check_active`]: what a
    /// progress toast, pill or Settings row redraws on. A scheduled check's download moves it never.
    pub fn progress_revision(&self) -> u64 {
        self.progress_revision
    }

    /// Whether someone asked for the check under way (a menu item, the palette, Settings) and waits
    /// on its answer, rather than only the schedule.
    pub fn is_manual_check_active(&self) -> bool {
        machine::check_waiters(&self.state).iter().any(|w| !self.own.contains(w))
    }

    /// The release staging now, while one does: a download's, a silent refresh's next release
    /// behind a ready update, or an installation's last download.
    pub fn staging_version_now(&self) -> Option<&str> {
        match &self.state {
            State::Downloading { version, .. } => Some(version.as_str()),
            State::Ready { refresh: Some(machine::Refresh::Staging { next, .. }), .. } => Some(next.as_str()),
            State::Installing { plan: Plan::Staging { next, .. }, .. } => Some(next.as_str()),
            _ => None,
        }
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

    /// Restarts into the ready update immediately (or adopts a refresh already in flight).
    pub fn install(&mut self) -> Ticket {
        rune::marks::mark("update.click");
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

    /// Whether this build's platform supports installing staged updates on quit.
    pub fn supports_install_on_quit(&self) -> bool {
        self.platform.get().is_some_and(|p| p.supports_install_on_quit())
    }

    /// Updates whether any window of the host app currently holds OS focus. When focus returns
    /// after an unfocused check was deferred, starts the scheduled check immediately.
    pub fn set_app_focused(&mut self, focused: bool) {
        if !self.auto_check.needs_focus_update(focused) {
            return;
        }
        if self.auto_check.step(AutoCheckEvent::FocusChanged { focused, now: Instant::now() }) == AutoCheckEffect::CheckNow
            && super::auto_check_enabled()
        {
            self.start_scheduled_check();
        }
    }

    fn start_scheduled_check(&mut self) {
        let t = self.ticket();
        self.own.insert(t);
        self.dispatch(Event::CheckRequested(t));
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
                        let ready_refresh = self.build_channel.ready_refresh_interval();
                        if self.auto_check.step(AutoCheckEvent::Tick { now: Instant::now(), ready_refresh }) == AutoCheckEffect::CheckNow {
                            self.start_scheduled_check();
                        }
                    }
                }
                Ok(Message::Event(event)) => self.dispatch(event),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        let progress = match self.staging_version_now() {
            Some(_) => self.progress.lock().ok().and_then(|published| published.progress),
            None => None,
        };
        if progress != self.snapshot.progress {
            self.snapshot.progress = progress;
            // A silent download keeps its progress current for whoever draws next, unannounced.
            if self.observed.load(Ordering::Relaxed) {
                self.progress_revision += 1;
            }
        }
        if self.platform.get().is_some_and(|p| p.auto_install()) && matches!(self.snapshot.state, View::Ready(_)) {
            let t = self.ticket();
            self.own.insert(t);
            self.dispatch(Event::InstallRequested(t));
        }
        self.revision != before || self.quit
    }

    /// Who waits on the check now decides whether the worker wakes the app for its progress.
    fn observe(&mut self) {
        let observed = self.is_manual_check_active();
        if self.observed.swap(observed, Ordering::Relaxed) != observed {
            self.progress_revision += 1;
        }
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
        let was_ready = is_ready_view(&self.snapshot.state);
        let stage_succeeded = matches!(&event, Event::StageSucceeded(_));
        let check_settled = matches!(&event, Event::CheckSucceeded(_, _) | Event::CheckFailed(_, _));
        match &event {
            Event::ApplyFailed(why) => self.apply_error = Some(why.clone()),
            Event::StageSucceeded(_) => self.stage_backoff.reset(),
            Event::StageFailed(attempt, err) | Event::StageFallback(attempt, _, err) => {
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
        let is_ready = is_ready_view(&view);
        if !matches!(self.state, State::Disposed(_)) {
            if (stage_succeeded && is_ready)
                || (!was_ready && is_ready)
                || (is_ready && check_settled && !matches!(self.auto_check, AutoCheckState::ReadyCooldown { .. }))
            {
                self.auto_check.step(AutoCheckEvent::EnteredReady { now: Instant::now() });
            } else if was_ready && !is_ready {
                self.auto_check.step(AutoCheckEvent::LeftReady);
            }
        }
        if view != self.snapshot.state && !matches!(self.state, State::Disposed(_)) {
            eprintln!("updater: {:?} -> {view:?}", self.snapshot.state);
            self.snapshot.state = view;
            self.revision += 1;
        }
        let staging = self.staging_version_now();
        if staging != self.snapshot.staging.as_deref() {
            self.snapshot.staging = staging.map(str::to_owned);
            self.revision += 1;
        }
        for effect in effects {
            self.run(effect);
        }
        self.observe();
    }

    fn run(&mut self, effect: Effect) {
        match effect {
            Effect::Check(a) => self.send(Job::Check(a)),
            Effect::Stage(a) => {
                // A new staging starts from nothing: no step, no bytes.
                if let Ok(mut published) = self.progress.lock() {
                    *published = Published::default();
                }
                self.send(Job::Stage(a));
            }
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
    progress: Arc<Mutex<Published>>,
    observed: Arc<AtomicBool>,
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
                let event = match platform.stage(&|phase, done, total| self.staged(phase, done, total)) {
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
                        None if !platform.has_staged() => Event::RestartInvalidated(a, e),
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

    /// Publishes staging's step and progress: a new step and a step's end at once (its end once,
    /// however often a reader reports it), anything else at most ten times a second. Only while
    /// someone waits on the check (`observed`) does it wake the app: a scheduled check's staging
    /// wakes nothing until the machine says it is ready.
    fn staged(&self, phase: StagePhase, done: u64, total: u64) {
        let published = {
            let Ok(mut slot) = self.progress.lock() else { return };
            let prev = slot.progress.filter(|p| p.phase == phase);
            let stepped = prev.is_none();
            let finished = total > 0 && done >= total && prev.is_none_or(|p| p.downloaded < p.total || p.total == 0);
            let due = slot.at.is_none_or(|at| at.elapsed() >= Duration::from_millis(100));
            if stepped || finished || due {
                slot.progress = Some(Progress { phase, downloaded: done, total });
                slot.at = Some(Instant::now());
                true
            } else {
                false
            }
        };
        if published && self.observed.load(Ordering::Relaxed) {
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