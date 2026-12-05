//! Server requests that run off the main thread and land back on it: a job reads or writes
//! through the live server and hands back what to do with the answer, which the next poll
//! applies. A headless run asks inline, so a snapshot sees the answer on its first frame; it
//! never writes (see [`App::can_write`]) and skips delayed jobs (polls of a sign-in). The
//! harness's realtime probes (`--harness-writes`) ask as a window does.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use opencode_kit::client::Server;
use rune::Tx;
use rune::time::Instant;

use crate::{App, Source};

/// Per-frame live job-drain caps (always runs at least 1 job per non-empty queue, waking with
/// `Duration::ZERO` whenever queued items carry over to the next frame).
const MAX_JOBS_PER_FRAME: usize = 32;
const JOB_SLICE_BUDGET: Duration = Duration::from_millis(4);

/// What a finished job does to the app.
pub type Apply = Box<dyn FnOnce(&mut App, &mut Tx) + Send>;

/// Server-scoped half of [`Jobs`] (`picker_reads` and off-thread `job` reply channel/overflow),
/// parked directly on each server [`crate::servers::runtime::Half`] without allocating unused
/// window-scoped channels.
pub(crate) struct ServerJobs {
    /// Picker reads belong to this server checkout; a new connection supersedes old replies.
    pub(crate) picker_reads: crate::connect::PickerReads,
    tx: Sender<Apply>,
    rx: Receiver<Apply>,
    /// FIFO overflow for server jobs snapshotted before execution so slice budgets preserve order.
    server_pending: RefCell<VecDeque<Apply>>,
}

impl Default for ServerJobs {
    fn default() -> Self {
        let (tx, rx) = channel();
        ServerJobs {
            picker_reads: Default::default(),
            tx,
            rx,
            server_pending: RefCell::new(VecDeque::new()),
        }
    }
}

/// Purely imperative off-thread job queues, fairness toggle, and catalog-fetch machine
/// (`picker_reads`, whose resolved outputs are projected into `s.composer_ext.pickers.catalog`).
/// Kept untracked on [`App`] (like `recent_reload`, `transcript_edits`, `session_search`, and
/// `inbox_focus`) so per-server checkout swaps, polling, and `job`/`later` enqueue calls never
/// bump or subscribe reactive view regions.
pub struct Jobs {
    pub(crate) server: ServerJobs,
    /// Window-scoped deferred work (`later`, `deliverer`: plugin stores, server probes, dialogs),
    /// kept on the window rather than swapped or dropped with a server `Half`.
    window_tx: Sender<Apply>,
    window_rx: Receiver<Apply>,
    /// FIFO overflow for window jobs snapshotted before execution so `later()` still lands next poll.
    window_pending: RefCell<VecDeque<Apply>>,
    /// Window-scoped fairness toggle: when a window slice yields with pending items and skips
    /// server jobs on this frame, the next live poll drains server jobs first to prevent starvation.
    server_next: Cell<bool>,
}

impl Default for Jobs {
    fn default() -> Self {
        let (window_tx, window_rx) = channel();
        Jobs {
            server: ServerJobs::default(),
            window_tx,
            window_rx,
            window_pending: RefCell::new(VecDeque::new()),
            server_next: Cell::new(false),
        }
    }
}

impl Jobs {
    /// Trades only the server-scoped half (`picker_reads` and `job` replies), keeping `window_*` on
    /// the window across server checkouts and `401` `refit` drops. Zero `Tracked` bumps.
    pub(crate) fn swap_server(&mut self, other: &mut ServerJobs) {
        std::mem::swap(&mut self.server, other);
    }
}

impl App {
    /// Runs `work` against the live server; nothing in a fixture run.
    pub(crate) fn job(&self, work: impl FnOnce(&Server) -> Apply + Send + 'static) {
        self.job_after(Duration::ZERO, work);
    }

    /// [`App::job`] after `delay`, as a sign-in's next status poll.
    pub(crate) fn job_after(&self, delay: Duration, work: impl FnOnce(&Server) -> Apply + Send + 'static) {
        let Source::Live { server, .. } = &*self.source else { return };
        // The harness's realtime probes stand in for a window, so they ask off the main thread as
        // one does: an answer asked inline holds the frame clock while the server moves on.
        if crate::headless() && !crate::harness_writes() {
            if delay.is_zero() {
                self.jobs.server.tx.send(work(server)).ok();
            }
            return;
        }
        let (server, out, wake) = (server.clone(), self.jobs.server.tx.clone(), (*self.waker).clone());
        rune::task::spawn_after("opencode-job", delay, move || {
            out.send(work(&server)).ok();
            if let Some(w) = wake {
                w();
            }
        })
        .ok();
    }

    /// Applies `apply` on the next poll rather than now, so an answer known at once still lands
    /// after the transition that asked for it.
    pub(crate) fn later(&self, apply: Apply) {
        self.jobs.window_tx.send(apply).ok();
        if let Some(w) = &*self.waker {
            w();
        }
    }

    /// Hands what a worker thread finished back to the app's thread: the next poll applies it.
    pub(crate) fn deliverer(&self) -> impl Fn(Apply) + Send + 'static {
        let (out, wake) = (self.jobs.window_tx.clone(), (*self.waker).clone());
        move |apply| {
            out.send(apply).ok();
            if let Some(w) = &wake {
                w();
            }
        }
    }

    /// Whether this window may change the server: live, with a person at it, not read-only.
    pub(crate) fn can_write(&self) -> bool {
        matches!(*self.source, Source::Live { allow_send: true, .. }) && self.fixture_run.stage.is_none()
    }

    fn drain_server_jobs(&mut self, tx: &mut Tx, bounded: bool, started: Instant) -> (bool, bool) {
        // Snapshot channel before executing so newly enqueued work preserves strict next-poll FIFO.
        {
            let srv = &self.jobs.server;
            if let Ok(first) = srv.rx.try_recv() {
                let mut q = srv.server_pending.borrow_mut();
                q.push_back(first);
                q.extend(srv.rx.try_iter());
            } else if srv.server_pending.borrow().is_empty() {
                return (false, false);
            }
        }
        let mut ran = 0usize;
        let mut switched_with_more = false;
        loop {
            let (next, had_more) = {
                let mut q = self.jobs.server.server_pending.borrow_mut();
                (q.pop_front(), !q.is_empty())
            };
            let Some(apply) = next else { break };
            let before_server = (!switched_with_more && had_more).then(crate::servers::runtime::current);
            apply(self, tx);
            ran += 1;
            if let Some(before) = before_server
                && crate::servers::runtime::current() != before
            {
                switched_with_more = true;
            }
            if bounded && (ran >= MAX_JOBS_PER_FRAME || started.elapsed() >= JOB_SLICE_BUDGET) {
                break;
            }
        }
        let more = switched_with_more || !self.jobs.server.server_pending.borrow().is_empty();
        if more {
            tx.wake_after(Duration::ZERO);
        }
        (ran > 0, more)
    }

    fn drain_window_jobs(&mut self, tx: &mut Tx, bounded: bool, started: Instant) -> (bool, bool) {
        // Snapshot before executing so callbacks invoking `self.later(...)` always land next poll.
        let has_win = {
            let jobs = &self.jobs;
            if let Ok(first) = jobs.window_rx.try_recv() {
                let mut q = jobs.window_pending.borrow_mut();
                q.push_back(first);
                q.extend(jobs.window_rx.try_iter());
                true
            } else {
                !jobs.window_pending.borrow().is_empty()
            }
        };
        if !has_win {
            return (false, false);
        }
        let mut ran = 0usize;
        loop {
            let next = self.jobs.window_pending.borrow_mut().pop_front();
            let Some(apply) = next else { break };
            apply(self, tx);
            ran += 1;
            if bounded && (ran >= MAX_JOBS_PER_FRAME || started.elapsed() >= JOB_SLICE_BUDGET) {
                break;
            }
        }
        let more = !self.jobs.window_pending.borrow().is_empty();
        if more {
            tx.wake_after(Duration::ZERO);
        }
        (ran > 0, more)
    }

    /// Lands finished server jobs on the checked-out server half (`servers::runtime::background`).
    pub(crate) fn poll_server_jobs(&mut self, tx: &mut Tx) -> bool {
        let bounded = !crate::headless() || crate::harness_writes();
        let (any, _) = self.drain_server_jobs(tx, bounded, Instant::now());
        let now = *self.clock;
        crate::connect::picker_reads::poll(self, now, tx);
        any
    }

    /// Lands finished window and active-server jobs, bounded by a per-frame slice in live mode.
    pub(crate) fn poll_jobs(&mut self, tx: &mut Tx) -> bool {
        let bounded = !crate::headless() || crate::harness_writes();
        let started = Instant::now();
        let prioritize_server = bounded && self.jobs.server_next.replace(false);
        let mut any = if prioritize_server {
            let (srv_any, srv_more) = self.drain_server_jobs(tx, bounded, started);
            if srv_more {
                // `server_next` was cleared above, so window jobs run first on the next tick.
                srv_any
            } else {
                let (win_any, win_more) = self.drain_window_jobs(tx, bounded, started);
                if win_more {
                    self.jobs.server_next.set(true);
                }
                srv_any || win_any
            }
        } else {
            let (win_any, win_more) = self.drain_window_jobs(tx, bounded, started);
            if win_more {
                self.jobs.server_next.set(true);
                win_any
            } else {
                let (srv_any, _) = self.drain_server_jobs(tx, bounded, started);
                win_any || srv_any
            }
        };
        let now = *self.clock;
        crate::connect::picker_reads::poll(self, now, tx);
        any |= crate::connect::picker_reads::sync_active(self, tx);
        // In headless mode (`!harness_writes()`), `job_after(Duration::ZERO, ...)` runs inline
        // and pushes its reply straight into `self.jobs.server.rx`. Drain it once so the active
        // directory's agents land in the same tick.
        if !bounded {
            let inline: Vec<Apply> = self.jobs.server.rx.try_iter().collect();
            if !inline.is_empty() {
                any = true;
                for apply in inline {
                    apply(self, tx);
                }
            }
        }
        any
    }
}
