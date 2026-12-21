//! Server requests that run off the main thread and land back on it: a job reads or writes
//! through the live server and hands back what to do with the answer, which the next poll
//! applies. A headless run asks inline, so a snapshot sees the answer on its first frame; it
//! never writes (see [`App::can_write`]) and skips delayed jobs (polls of a sign-in). The
//! harness's realtime probes (`--harness-writes`) ask as a window does.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::panic::Location;
use std::sync::{Arc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::Duration;

use opencode_kit::{async_task::BoxFuture, client::Server};
use rune::{Tx, Waker};
use rune::time::Instant;

use crate::{App, Source};

/// Per-frame live job-drain caps shared across window and server queues (always runs at least
/// 1 job when non-empty, waking with `Duration::ZERO` whenever queued items carry over).
const MAX_JOBS_PER_FRAME: usize = 16;
const JOB_SLICE_BUDGET: Duration = Duration::from_millis(2);
/// Tight interactive job-drain caps during scroll/animation/drag so `jobs.poll` stays `< 0.5 ms`
/// on active frames while still draining at least 1 job and waking immediately for carryover.
const INTERACTIVE_MAX_JOBS_PER_FRAME: usize = 2;
const INTERACTIVE_JOB_SLICE_BUDGET: Duration = Duration::from_micros(500);
/// Brief post-input tail window keeping interactive caps active across periodic `80 ms`
/// `PollMode::Full` ticks during continuous wheel/pointer scrolling.
const INTERACTIVE_INPUT_WINDOW: Duration = Duration::from_millis(150);
const PENDING_SHRINK_THRESHOLD: usize = 64;
const PENDING_SHRINK_TO: usize = 16;

fn shrink_pending_if_empty(q: &mut VecDeque<QueuedJob>) {
    if q.is_empty() && q.capacity() > PENDING_SHRINK_THRESHOLD {
        q.shrink_to(PENDING_SHRINK_TO);
    }
}

/// Lock-free atomic-flagged `try_recv`: skips touching the `mpsc` queue on idle frames, and
/// clears `has_mail` only on `TryRecvError::Empty` with a `SeqCst` re-probe so a concurrent
/// send + `store(true, SeqCst)` can never be missed.
#[inline]
fn try_recv_flagged(rx: &Receiver<QueuedJob>, has_mail: &AtomicBool) -> Option<QueuedJob> {
    if !has_mail.load(Ordering::Acquire) {
        return None;
    }
    match rx.try_recv() {
        Ok(item) => Some(item),
        Err(TryRecvError::Empty) => {
            has_mail.store(false, Ordering::SeqCst);
            match rx.try_recv() {
                Ok(item) => {
                    has_mail.store(true, Ordering::Release);
                    Some(item)
                }
                Err(_) => None,
            }
        }
        Err(TryRecvError::Disconnected) => {
            has_mail.store(false, Ordering::Release);
            None
        }
    }
}

/// What a finished job does to the app.
pub type Apply = Box<dyn FnOnce(&mut App, &mut Tx) + Send>;

/// Queued job pairing a UI-thread callback with the `#[track_caller]` site that enqueued it.
struct QueuedJob {
    apply: Apply,
    caller: &'static Location<'static>,
}

/// Shared slice clock across window and server drains so slow-job timing reuses the existing
/// `Instant` read without extra syscalls on idle or unsaturated frames.
struct DrainBudget {
    bounded: bool,
    budget: Duration,
    started: Instant,
    elapsed: Duration,
}

impl DrainBudget {
    #[inline]
    fn new(bounded: bool, budget: Duration) -> Self {
        Self { bounded, budget, started: Instant::now(), elapsed: Duration::ZERO }
    }

    #[inline]
    fn finish_job(
        &mut self,
        queue: &'static str,
        caller: &'static Location<'static>,
        ran: usize,
        max_jobs: usize,
    ) -> bool {
        if !self.bounded {
            return false;
        }
        let after = self.started.elapsed();
        let job_elapsed = after.saturating_sub(self.elapsed);
        self.elapsed = after;
        if job_elapsed > JOB_SLICE_BUDGET {
            log_slow_job(queue, caller, job_elapsed, self.budget);
        }
        ran >= max_jobs || after >= self.budget
    }
}

#[cold]
#[inline(never)]
fn log_slow_job(queue: &str, caller: &'static Location<'static>, elapsed: Duration, budget: Duration) {
    crate::plugin_host::tasks::log(format!(
        "jobs.poll: slow {queue} job at {caller} took {:.2} ms (budget {:.2} ms)",
        elapsed.as_secs_f64() * 1000.0,
        budget.as_secs_f64() * 1000.0,
    ));
}

/// Explicit fairness turn state machine preventing starvation between window and server job queues
/// when the per-frame slice budget expires mid-drain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum QueueTurn {
    #[default]
    WindowFirst,
    ServerFirst,
}

enum QueueTurnEvent {
    BeginPoll,
    DeferServer,
    DeferWindow,
}

impl QueueTurn {
    fn step(&mut self, event: QueueTurnEvent) -> Self {
        let prev = *self;
        *self = match event {
            QueueTurnEvent::BeginPoll | QueueTurnEvent::DeferWindow => Self::WindowFirst,
            QueueTurnEvent::DeferServer => Self::ServerFirst,
        };
        prev
    }
}

/// Server-scoped half of [`Jobs`] (`picker_reads` and off-thread `job` reply channel/overflow),
/// parked directly on each server [`crate::servers::runtime::Half`] without allocating unused
/// window-scoped channels.
pub(crate) struct ServerJobs {
    /// Picker reads belong to this server checkout; a new connection supersedes old replies.
    pub(crate) picker_reads: crate::connect::PickerReads,
    tx: Sender<QueuedJob>,
    rx: Receiver<QueuedJob>,
    /// Set to `true` on every `tx.send` before waking; cleared only on `Empty` with re-probe.
    has_mail: Arc<AtomicBool>,
    /// Owned solely by this half's queue; dropped immediately when `refit` removes or replaces
    /// the half, even while an in-flight worker is still blocked off-thread.
    alive: Arc<()>,
    /// FIFO overflow for server jobs snapshotted before execution so slice budgets preserve order.
    server_pending: RefCell<VecDeque<QueuedJob>>,
    /// Last verified `SyncActiveStamp` mirrored beside `picker_reads` so unchanged frames skip
    /// `is_side_effects_armed` and `&mut dyn ConnectHost` dispatch in O(1).
    last_picker_stamp: Cell<Option<crate::connect::SyncActiveStamp>>,
    /// Certified `(current_mutation_epoch(), checkout.version(), picker_reads.rev())` matching
    /// `last_picker_stamp` so unchanged frames skip building the 10-field `SyncActiveStamp`.
    last_picker_epoch: Cell<Option<((u64, u64), u64, u64)>>,
}

impl ServerJobs {
    /// Non-swapping O(1) tri-state readiness probe for parked servers (peeks 1 finished job into
    /// `server_pending` and surfaces any pending catalog debounce deadline via `DueAt`).
    pub(crate) fn parked_readiness(&self, now: f64, now_inst: Instant) -> crate::tick::ParkedReadiness {
        use crate::tick::ParkedReadiness;
        if !self.server_pending.borrow().is_empty() {
            return ParkedReadiness::ReadyNow;
        }
        if let Some(first) = try_recv_flagged(&self.rx, &self.has_mail) {
            self.server_pending.borrow_mut().push_back(first);
            return ParkedReadiness::ReadyNow;
        }
        self.picker_reads
            .next_debounce_due()
            .map_or(ParkedReadiness::Idle, |due| ParkedReadiness::from_clock_due(due, now, now_inst))
    }
}

impl Default for ServerJobs {
    fn default() -> Self {
        let (tx, rx) = channel();
        ServerJobs {
            picker_reads: Default::default(),
            tx,
            rx,
            has_mail: Arc::new(AtomicBool::new(false)),
            alive: Arc::new(()),
            server_pending: RefCell::new(VecDeque::new()),
            last_picker_stamp: Cell::new(None),
            last_picker_epoch: Cell::new(None),
        }
    }
}

/// Purely imperative off-thread job queues, fairness toggle, and catalog-fetch machine
/// (`picker_reads`, whose resolved outputs are projected into `s.composer_ext.pickers.catalog`).
/// Kept untracked on [`App`] (like `recent_reload`, `transcript_edits` and `session_search`) so per-server checkout swaps, polling, and `job`/`later` enqueue calls never
/// bump or subscribe reactive view regions.
pub struct Jobs {
    pub(crate) server: ServerJobs,
    /// Window-scoped deferred work (`later`, `deliverer`: plugin stores, server probes, dialogs),
    /// kept on the window rather than swapped or dropped with a server `Half`.
    window_tx: Sender<QueuedJob>,
    window_rx: Receiver<QueuedJob>,
    /// Set to `true` on every `window_tx.send` before waking; cleared only on `Empty` with re-probe.
    window_has_mail: Arc<AtomicBool>,
    /// FIFO overflow for window jobs snapshotted before execution so `later()` still lands next poll.
    window_pending: RefCell<VecDeque<QueuedJob>>,
    /// Explicit fairness turn machine: alternates queue priority whenever a frame slice yields
    /// with pending work so neither queue starves.
    turn: Cell<QueueTurn>,
    /// Cached `(checkout_ver, source_id, active_server_hash)` so steady frames never re-hash
    /// `active_srv.as_str()` bytes in [`App::picker_sync_stamp`].
    active_server_hash: Cell<Option<(u64, u64, u64)>>,
}

impl Default for Jobs {
    fn default() -> Self {
        let (window_tx, window_rx) = channel();
        Jobs {
            server: ServerJobs::default(),
            window_tx,
            window_rx,
            window_has_mail: Arc::new(AtomicBool::new(false)),
            window_pending: RefCell::new(VecDeque::new()),
            turn: Cell::new(QueueTurn::WindowFirst),
            active_server_hash: Cell::new(None),
        }
    }
}

impl Jobs {
    /// Lock-free O(1) probe for pending window or active-server job mail.
    #[inline]
    pub(crate) fn has_mail_fast(&self) -> bool {
        self.server.has_mail.load(Ordering::Acquire) || self.window_has_mail.load(Ordering::Acquire)
    }

    /// True when both job queues and carryover buffers are empty, no picker catalog debounce is
    /// armed, and `last_picker_epoch` already matches `(tracked_epoch, checkout_ver, picker_rev)`.
    pub(crate) fn is_idle_for_fast_exit(&self, tracked_epoch: (u64, u64), checkout_ver: u64) -> bool {
        !self.has_mail_fast()
            && self.server.server_pending.borrow().is_empty()
            && self.window_pending.borrow().is_empty()
            && self.server.picker_reads.next_debounce_due().is_none()
            && self.server.last_picker_epoch.get()
                == Some((tracked_epoch, checkout_ver, self.server.picker_reads.rev()))
    }

    /// Trades only the server-scoped half (`picker_reads` and `job` replies), keeping `window_*` on
    /// the window across server checkouts and `401` `refit` drops. Zero `Tracked` bumps.
    pub(crate) fn swap_server(&mut self, other: &mut ServerJobs) {
        std::mem::swap(&mut self.server, other);
    }
}

/// Cloned server-job reply endpoint moved onto a worker or browser task (`Send + 'static`).
struct JobSink { out: Sender<QueuedJob>, has_mail: Arc<AtomicBool>, wake: Option<Waker> }

impl JobSink {
    #[inline(never)]
    fn deliver(self, apply: Apply, caller: &'static Location<'static>) {
        if self.out.send(QueuedJob { apply, caller }).is_ok() {
            self.has_mail.store(true, Ordering::SeqCst);
        }
        if let Some(w) = self.wake {
            w();
        }
    }
}

#[inline(never)]
fn run_server_job_boxed(sink: JobSink, caller: &'static Location<'static>, delay: Option<Duration>, fut: BoxFuture<'static, Apply>) {
    let wrapped: BoxFuture<'static, ()> = Box::pin(async move { sink.deliver(fut.await, caller); });
    if let Some(delay) = delay { opencode_kit::async_task::spawn_boxed_after("opencode-job", delay, wrapped).ok(); return; }
    opencode_kit::async_task::spawn_boxed("opencode-job", wrapped).ok();
}

/// Prepared live-server handle and reply sink shared across outlined server-job entrypoints.
struct PreparedServerJob { server: Server, sink: JobSink }

/// Dispatch outcome keeping `Tracked` derefs, cloning, and headless gating out of generic jobs.
enum ServerJobTarget<'a> { Skip, Inline(&'a Server), Spawn(PreparedServerJob) }

impl App {
    /// Weak token alive while the checked-out server half's [`ServerJobs`] queue exists
    /// (expires immediately when `refit` drops or replaces the half, without swapping checkouts).
    pub(crate) fn server_jobs_token(&self) -> Weak<()> {
        Arc::downgrade(&self.jobs.server.alive)
    }

    fn make_server_job(&self, server: &Server) -> PreparedServerJob {
        let sink = JobSink {
            out: self.jobs.server.tx.clone(),
            has_mail: Arc::clone(&self.jobs.server.has_mail),
            wake: (*self.waker).clone(),
        };
        PreparedServerJob { server: server.clone(), sink }
    }

    #[inline(never)]
    fn plan_server_job(&self, delay: Duration) -> ServerJobTarget<'_> {
        let Source::Live { server, .. } = &*self.source else { return ServerJobTarget::Skip };
        // The harness's realtime probes stand in for a window, so they ask off the main thread as
        // one does: an answer asked inline holds the frame clock while the server moves on.
        if crate::headless() && !crate::harness_writes() {
            return if delay.is_zero() { ServerJobTarget::Inline(server) } else { ServerJobTarget::Skip };
        }
        ServerJobTarget::Spawn(self.make_server_job(server))
    }

    #[cfg(target_arch = "wasm32")]
    #[inline(never)]
    fn prepare_server_job(&self) -> Option<PreparedServerJob> {
        let Source::Live { server, .. } = &*self.source else { return None };
        Some(self.make_server_job(server))
    }

    #[inline(never)]
    fn deliver_headless_job(&self, apply: Apply, caller: &'static Location<'static>) {
        if self.jobs.server.tx.send(QueuedJob { apply, caller }).is_ok() {
            self.jobs.server.has_mail.store(true, Ordering::SeqCst);
        }
    }

    /// Runs synchronous `work` against the live server after `delay`, as a pure-CPU timer.
    #[track_caller]
    pub(crate) fn job_after(&self, delay: Duration, work: impl FnOnce(&Server) -> Apply + Send + 'static) {
        let caller = Location::caller();
        match self.plan_server_job(delay) {
            ServerJobTarget::Skip => {}
            ServerJobTarget::Inline(server) => self.deliver_headless_job(work(server), caller),
            ServerJobTarget::Spawn(PreparedServerJob { server, sink }) => {
                let run = move || { let apply = work(&server); sink.deliver(apply, caller); };
                rune::task::spawn_after("opencode-job", delay, run).ok();
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(never)]
    fn dispatch_server_job_boxed(&self, sink: Option<JobSink>, caller: &'static Location<'static>, fut: BoxFuture<'static, Apply>) {
        if let Some(sink) = sink { run_server_job_boxed(sink, caller, None, fut); return; }
        self.deliver_headless_job(opencode_kit::async_task::block_on_fast(fut), caller);
    }

    /// Runs async `work` against the live server without blocking the browser thread; nothing in a fixture run.
    #[cfg(not(target_arch = "wasm32"))]
    #[track_caller]
    pub(crate) fn job_async<F, Fut>(&self, work: F)
    where
        F: FnOnce(Server) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Apply> + Send + 'static,
    {
        let (sink, server) = match self.plan_server_job(Duration::ZERO) {
            ServerJobTarget::Skip => return,
            ServerJobTarget::Inline(server) => (None, server.clone()),
            ServerJobTarget::Spawn(job) => (Some(job.sink), job.server),
        };
        self.dispatch_server_job_boxed(sink, Location::caller(), Box::pin(work(server)));
    }

    /// Runs async `work` against the live server without blocking the browser thread; nothing in a fixture run.
    #[cfg(target_arch = "wasm32")]
    #[track_caller]
    pub(crate) fn job_async<F, Fut>(&self, work: F)
    where
        F: FnOnce(Server) -> Fut + 'static,
        Fut: std::future::Future<Output = Apply> + 'static,
    {
        let Some(job) = self.prepare_server_job() else { return };
        run_server_job_boxed(job.sink, Location::caller(), None, Box::pin(work(job.server)));
    }

    /// [`App::job_async`] after `delay`, as a sign-in's next status poll.
    #[cfg(not(target_arch = "wasm32"))]
    #[track_caller]
    pub(crate) fn job_after_async<F, Fut>(&self, delay: Duration, work: F)
    where
        F: FnOnce(Server) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Apply> + Send + 'static,
    {
        if delay.is_zero() { self.job_async(work); return; }
        let ServerJobTarget::Spawn(job) = self.plan_server_job(delay) else { return };
        run_server_job_boxed(job.sink, Location::caller(), Some(delay), Box::pin(work(job.server)));
    }

    /// [`App::job_async`] after `delay`, as a sign-in's next status poll.
    #[cfg(target_arch = "wasm32")]
    #[track_caller]
    pub(crate) fn job_after_async<F, Fut>(&self, delay: Duration, work: F)
    where
        F: FnOnce(Server) -> Fut + 'static,
        Fut: std::future::Future<Output = Apply> + 'static,
    {
        if delay.is_zero() { self.job_async(work); return; }
        let Some(job) = self.prepare_server_job() else { return };
        run_server_job_boxed(job.sink, Location::caller(), Some(delay), Box::pin(work(job.server)));
    }

    /// Applies `apply` on the next poll rather than now, so an answer known at once still lands
    /// after the transition that asked for it.
    #[track_caller]
    pub(crate) fn later(&self, apply: Apply) {
        let caller = Location::caller();
        if self.jobs.window_tx.send(QueuedJob { apply, caller }).is_ok() {
            self.jobs.window_has_mail.store(true, Ordering::SeqCst);
        }
        if let Some(w) = &*self.waker {
            w();
        }
    }

    /// Hands what a worker thread finished back to the app's thread: the next poll applies it.
    #[track_caller]
    pub(crate) fn deliverer(&self) -> impl Fn(Apply) + Send + 'static {
        let caller = Location::caller();
        let (out, has_mail, wake) = (
            self.jobs.window_tx.clone(),
            Arc::clone(&self.jobs.window_has_mail),
            (*self.waker).clone(),
        );
        move |apply| {
            if out.send(QueuedJob { apply, caller }).is_ok() {
                has_mail.store(true, Ordering::SeqCst);
            }
            if let Some(w) = &wake {
                w();
            }
        }
    }

    /// Whether this window may change the server: live, with a person at it, not read-only.
    pub(crate) fn can_write(&self) -> bool {
        matches!(*self.source, Source::Live { allow_send: true, .. }) && self.fixture_run.stage.is_none()
    }

    fn step_turn(&self, event: QueueTurnEvent) -> QueueTurn {
        let mut turn = self.jobs.turn.get();
        let prev = turn.step(event);
        self.jobs.turn.set(turn);
        prev
    }

    fn has_pending_server_jobs(&self) -> bool {
        let srv = &self.jobs.server;
        if !srv.server_pending.borrow().is_empty() {
            return true;
        }
        if let Some(first) = try_recv_flagged(&srv.rx, &srv.has_mail) {
            srv.server_pending.borrow_mut().push_back(first);
            true
        } else {
            false
        }
    }

    fn has_pending_window_jobs(&self) -> bool {
        let jobs = &self.jobs;
        if !jobs.window_pending.borrow().is_empty() {
            return true;
        }
        if let Some(first) = try_recv_flagged(&jobs.window_rx, &jobs.window_has_mail) {
            jobs.window_pending.borrow_mut().push_back(first);
            true
        } else {
            false
        }
    }

    fn snapshot_server_pending(&self, limit: Option<usize>) -> bool {
        let srv = &self.jobs.server;
        let mut q = srv.server_pending.borrow_mut();
        match limit {
            Some(cap) => {
                // Pull at most `cap + 1` items so `!q.is_empty()` detects carryover in O(cap)
                // without unboundedly draining a channel burst into `VecDeque` on one frame.
                while q.len() <= cap {
                    let Some(item) = try_recv_flagged(&srv.rx, &srv.has_mail) else { break };
                    q.push_back(item);
                }
            }
            None => {
                while let Some(item) = try_recv_flagged(&srv.rx, &srv.has_mail) {
                    q.push_back(item);
                }
            }
        }
        !q.is_empty()
    }

    fn snapshot_window_pending(&self, limit: Option<usize>) -> bool {
        let jobs = &self.jobs;
        let mut q = jobs.window_pending.borrow_mut();
        match limit {
            Some(cap) => {
                while q.len() <= cap {
                    let Some(item) = try_recv_flagged(&jobs.window_rx, &jobs.window_has_mail) else { break };
                    q.push_back(item);
                }
            }
            None => {
                while let Some(item) = try_recv_flagged(&jobs.window_rx, &jobs.window_has_mail) {
                    q.push_back(item);
                }
            }
        }
        !q.is_empty()
    }

    /// Selects adaptive `(max_jobs, budget)` limits: tighter (`2` jobs / `0.5 ms`) during active
    /// scrolling, scroll inertia, dragging, timeline animations, or recent user input, and full
    /// (`16` jobs / `2 ms`) when idle or during cold boot before first user input.
    #[inline]
    fn job_slice_limits(&self, tx: &Tx) -> (usize, Duration) {
        let interactive = self.live()
            && (crate::tick::is_scroll_or_anim_active()
                || tx.input_waiting()
                || tx.is_app_dragging()
                || crate::tick::is_resize_dragging(self)
                || rune::last_input().is_some_and(|at| at.elapsed() < INTERACTIVE_INPUT_WINDOW));
        if interactive {
            (INTERACTIVE_MAX_JOBS_PER_FRAME, INTERACTIVE_JOB_SLICE_BUDGET)
        } else {
            (MAX_JOBS_PER_FRAME, JOB_SLICE_BUDGET)
        }
    }

    fn drain_server_jobs(&mut self, tx: &mut Tx, max_jobs: usize, slice: &mut DrainBudget) -> (usize, bool) {
        // Snapshot channel before executing so newly enqueued work preserves strict next-poll FIFO.
        if !self.snapshot_server_pending(slice.bounded.then_some(max_jobs)) {
            return (0, false);
        }
        let mut ran = 0usize;
        let mut switched_with_more = false;
        loop {
            let (next, had_more) = {
                let mut q = self.jobs.server.server_pending.borrow_mut();
                (q.pop_front(), !q.is_empty())
            };
            let Some(job) = next else { break };
            let before_server = (!switched_with_more && had_more).then(crate::servers::runtime::current);
            (job.apply)(self, tx);
            ran += 1;
            if let Some(before) = before_server
                && crate::servers::runtime::current() != before
            {
                switched_with_more = true;
            }
            if slice.finish_job("server", job.caller, ran, max_jobs) {
                break;
            }
        }
        let empty = {
            let mut q = self.jobs.server.server_pending.borrow_mut();
            shrink_pending_if_empty(&mut q);
            q.is_empty()
        };
        let more = switched_with_more || !empty;
        if more {
            tx.wake_after(Duration::ZERO);
        }
        (ran, more)
    }

    fn drain_window_jobs(&mut self, tx: &mut Tx, max_jobs: usize, slice: &mut DrainBudget) -> (usize, bool, bool) {
        // Snapshot before executing so callbacks invoking `self.later(...)` always land next poll.
        if !self.snapshot_window_pending(slice.bounded.then_some(max_jobs)) {
            return (0, false, false);
        }
        let mut ran = 0usize;
        let mut changed = false;
        loop {
            let next = self.jobs.window_pending.borrow_mut().pop_front();
            let Some(job) = next else { break };
            // Scope `tx.live_only` per callback so a silent background job (e.g. deferred plugin
            // recording) neither forces a poll commit nor leaks `stays_local` to sibling systems.
            let outer_live = std::mem::take(&mut tx.live_only);
            (job.apply)(self, tx);
            let job_live = std::mem::replace(&mut tx.live_only, outer_live);
            changed |= !job_live;
            ran += 1;
            if slice.finish_job("window", job.caller, ran, max_jobs) {
                break;
            }
        }
        let empty = {
            let mut q = self.jobs.window_pending.borrow_mut();
            shrink_pending_if_empty(&mut q);
            q.is_empty()
        };
        let more = !empty;
        if more {
            tx.wake_after(Duration::ZERO);
        }
        (ran, changed, more)
    }

    fn picker_sync_stamp(&self, active_srv: &opencode_kit::servers::ServerKey) -> crate::connect::SyncActiveStamp {
        let checkout_ver = self.checkout.version();
        let source_id = rune::Tracked::id(&self.source);
        let active_server_hash = match self.jobs.active_server_hash.get() {
            Some((cv, sid, hash)) if cv == checkout_ver && sid == source_id => hash,
            _ => {
                let hash = active_srv
                    .as_str()
                    .bytes()
                    .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
                        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
                    });
                self.jobs.active_server_hash.set(Some((checkout_ver, source_id, hash)));
                hash
            }
        };
        crate::connect::SyncActiveStamp {
            route_ver: rune::Tracked::version(&self.route),
            tabs_ver: rune::Tracked::version(&self.tabs),
            default_dir_ver: rune::Tracked::version(&self.default_dir),
            settings_ver: self.kernel.slots.version(&crate::settings::SETTINGS_SCREEN),
            connect_ver: self.kernel.slots.version(&crate::connect::CONNECT),
            sessions_lineage_ver: crate::session_cost::sessions_lineage_version(self),
            checkout_ver,
            source_ver: (source_id, rune::Tracked::version(&self.source)),
            active_server_hash,
            picker_reads_rev: self.jobs.server.picker_reads.rev(),
        }
    }

    /// Lands finished server jobs on the checked-out server half (`servers::runtime::background`).
    pub(crate) fn poll_server_jobs(&mut self, tx: &mut Tx) -> bool {
        let ran = if self.has_pending_server_jobs() {
            let bounded = !crate::headless() || crate::harness_writes();
            let (max_jobs, budget) = self.job_slice_limits(tx);
            let mut slice = DrainBudget::new(bounded, budget);
            self.drain_server_jobs(tx, max_jobs, &mut slice).0
        } else {
            0
        };
        if self.jobs.server.picker_reads.next_debounce_due().is_some() {
            let now = *self.clock;
            crate::connect::picker_reads::poll(self, now, tx);
        }
        ran > 0
    }

    /// Lands finished window and active-server jobs, bounded by an adaptive per-frame slice in live mode.
    pub(crate) fn poll_jobs(&mut self, tx: &mut Tx) -> bool {
        let bounded = !crate::headless() || crate::harness_writes();
        let has_window = self.has_pending_window_jobs();
        let has_server = self.has_pending_server_jobs();
        let mut any = if has_window || has_server {
            let (max_jobs, budget) = self.job_slice_limits(tx);
            let mut slice = DrainBudget::new(bounded, budget);
            let turn = if bounded { self.step_turn(QueueTurnEvent::BeginPoll) } else { QueueTurn::WindowFirst };
            match turn {
                QueueTurn::ServerFirst => {
                    let (srv_ran, srv_more) = if has_server {
                        self.drain_server_jobs(tx, max_jobs, &mut slice)
                    } else {
                        (0, false)
                    };
                    if srv_more {
                        self.step_turn(QueueTurnEvent::DeferWindow);
                        srv_ran > 0
                    } else {
                        let rem = max_jobs.saturating_sub(srv_ran);
                        if bounded && srv_ran > 0 && (rem == 0 || slice.elapsed >= budget) {
                            if self.has_pending_window_jobs() {
                                self.step_turn(QueueTurnEvent::DeferWindow);
                                tx.wake_after(Duration::ZERO);
                            }
                            true
                        } else if has_window || srv_ran > 0 {
                            let (_, win_changed, win_more) = self.drain_window_jobs(tx, rem.max(1), &mut slice);
                            if win_more {
                                self.step_turn(QueueTurnEvent::DeferServer);
                            }
                            srv_ran > 0 || win_changed
                        } else {
                            false
                        }
                    }
                }
                QueueTurn::WindowFirst => {
                    let (win_ran, win_changed, win_more) = if has_window {
                        self.drain_window_jobs(tx, max_jobs, &mut slice)
                    } else {
                        (0, false, false)
                    };
                    if win_more {
                        self.step_turn(QueueTurnEvent::DeferServer);
                        win_changed
                    } else {
                        let rem = max_jobs.saturating_sub(win_ran);
                        if bounded && win_ran > 0 && (rem == 0 || slice.elapsed >= budget) {
                            if self.has_pending_server_jobs() {
                                self.step_turn(QueueTurnEvent::DeferServer);
                                tx.wake_after(Duration::ZERO);
                            }
                            win_changed
                        } else if has_server || win_ran > 0 {
                            let (srv_ran, _) = self.drain_server_jobs(tx, rem.max(1), &mut slice);
                            win_changed || srv_ran > 0
                        } else {
                            false
                        }
                    }
                }
            }
        } else {
            false
        };
        if self.jobs.server.picker_reads.next_debounce_due().is_some() {
            let now = *self.clock;
            crate::connect::picker_reads::poll(self, now, tx);
        }
        // Defer per-directory picker catalog fan-out while held-key navigation repeats are armed;
        // `tabs.navigation` (`stage::INGEST_HYDRATE`) disarms before `jobs.poll` (`stage::INGEST_PAGES`)
        // on the settle tick so the final resting tab syncs immediately without an extra frame.
        let picker_epoch = (
            rune::tracked::current_mutation_epoch(),
            self.checkout.version(),
            self.jobs.server.picker_reads.rev(),
        );
        if self.jobs.server.last_picker_epoch.get() != Some(picker_epoch) {
            let active_srv = self.checkout.active_untracked();
            let mut stamp = self.picker_sync_stamp(active_srv);
            if self.jobs.server.last_picker_stamp.get() == Some(stamp) {
                self.jobs.server.last_picker_epoch.set(Some(picker_epoch));
            } else {
                let deferring_picker = match rune::Tracked::untracked(&self.route) {
                    crate::Route::Session { id, server } if server == active_srv => {
                        crate::session::meta::open::is_side_effects_armed(self, server, id)
                    }
                    _ => false,
                };
                if !deferring_picker {
                    any |= crate::connect::picker_reads::sync_active_stamped(self, stamp, tx);
                    self.recover_active_session_missing_model();
                    let new_rev = self.jobs.server.picker_reads.rev();
                    stamp.picker_reads_rev = new_rev;
                    self.jobs.server.last_picker_stamp.set(Some(stamp));
                    self.jobs.server.last_picker_epoch.set(Some((
                        rune::tracked::current_mutation_epoch(),
                        self.checkout.version(),
                        new_rev,
                    )));
                }
            }
        }
        // In headless mode (`!harness_writes()`), `job_after(Duration::ZERO, ...)` runs inline
        // and pushes its reply straight into `self.jobs.server.rx`. Drain it once so the active
        // directory's agents land in the same tick.
        if !bounded && self.jobs.server.has_mail.load(Ordering::Acquire) {
            let mut inline = Vec::new();
            while let Some(job) = try_recv_flagged(&self.jobs.server.rx, &self.jobs.server.has_mail) {
                inline.push(job);
            }
            if !inline.is_empty() {
                any = true;
                for job in inline {
                    (job.apply)(self, tx);
                }
            }
        }
        any
    }
}
