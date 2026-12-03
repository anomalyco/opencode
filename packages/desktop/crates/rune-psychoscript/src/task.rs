//! Frame-clock task scheduler and async Promise job settlement for PsychoScript sessions.
//!
//! `task.defer` queues callbacks for the end of the current entry / poll; `task.delay` and
//! `task.wait` park callbacks on Rune's frame clock (`rune::time::Instant`, wasm32-safe);
//! host async functions settle their JS `Promise`s via pinned `(resolve, reject)` handles
//! and `Session::with_ctx` automatically drains microtask jobs after each callback.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::sync::Arc;

use rune::time::Instant;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::bridge::{FnHandle, HostCtx, Session, Val};
use crate::workers::Shared;
use crate::{ErrorKind, ScriptError};

#[derive(Clone, Copy, PartialEq)]
struct Due(f64, u64);

impl Eq for Due {}

impl PartialOrd for Due {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Due {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0).then(self.1.cmp(&other.1))
    }
}

struct Parked {
    func: FnHandle,
    since: f64,
    is_wait: bool,
}

/// Per-VM scheduler stored inside `Session` user data.
pub(crate) struct Sched {
    clock: f64,
    read_at: Instant,
    timers: BinaryHeap<Reverse<Due>>,
    parked: FxHashMap<u64, Parked>,
    defers: VecDeque<(u64, FnHandle)>,
    pending_defers: FxHashSet<u64>,
    jobs: FxHashMap<u64, (FnHandle, FnHandle)>,
    next: u64,
    changed: bool,
    pub(crate) errors: Vec<ScriptError>,
    pub(crate) shared: Arc<Shared>,
}

impl Sched {
    pub(crate) fn new(shared: Arc<Shared>, clock: f64) -> Self {
        Sched {
            clock,
            read_at: rune::time::now(),
            timers: BinaryHeap::new(),
            parked: FxHashMap::default(),
            defers: VecDeque::new(),
            pending_defers: FxHashSet::default(),
            jobs: FxHashMap::default(),
            next: 0,
            changed: false,
            errors: Vec::new(),
            shared,
        }
    }

    pub(crate) fn set_clock(&mut self, clock: f64) {
        self.clock = clock;
        self.read_at = rune::time::now();
    }

    fn now(&self) -> f64 {
        self.clock + self.read_at.elapsed().as_secs_f64()
    }

    fn alloc_id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    pub(crate) fn defer(&mut self, func: FnHandle) -> u64 {
        let id = self.alloc_id();
        self.defers.push_back((id, func));
        self.pending_defers.insert(id);
        self.changed = true;
        id
    }

    pub(crate) fn delay(&mut self, seconds: f64, func: FnHandle, is_wait: bool) -> u64 {
        let id = self.alloc_id();
        let since = self.now();
        let at = since + seconds.max(0.0);
        self.parked.insert(id, Parked { func, since, is_wait });
        self.timers.push(Reverse(Due(at, id)));
        self.maybe_compact_timers();
        self.changed = true;
        id
    }

    pub(crate) fn cancel(&mut self, id: u64) -> Option<FnHandle> {
        if let Some(p) = self.parked.remove(&id) {
            self.maybe_compact_timers();
            return Some(p.func);
        }
        self.pending_defers.remove(&id);
        None
    }

    pub(crate) fn register_job(&mut self, job_id: u64, resolve: FnHandle, reject: FnHandle) {
        self.jobs.insert(job_id, (resolve, reject));
    }

    pub(crate) fn cancel_job(&mut self, job_id: u64) -> Option<(FnHandle, FnHandle)> {
        self.jobs.remove(&job_id)
    }

    fn maybe_compact_timers(&mut self) {
        let live = self.parked.len();
        if self.timers.len() > live.saturating_mul(2).saturating_add(64) {
            let parked = &self.parked;
            self.timers.retain(|Reverse(Due(_, id))| parked.contains_key(id));
            let cap_limit = self.timers.len().saturating_mul(4).saturating_add(128);
            if self.timers.capacity() > cap_limit {
                self.timers
                    .shrink_to(self.timers.len().saturating_mul(2).saturating_add(64));
            }
        }
    }

    pub(crate) fn next_deadline(&mut self) -> Option<f64> {
        while let Some(Reverse(Due(at, id))) = self.timers.peek().copied() {
            if self.parked.contains_key(&id) {
                return Some(at);
            }
            self.timers.pop();
        }
        None
    }

    pub(crate) fn has_defers(&self) -> bool {
        !self.defers.is_empty()
    }

    pub(crate) fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    pub(crate) fn wait_for(&self, deadline: Option<f64>) -> Option<f64> {
        deadline.map(|d| (d - self.now()).max(0.0))
    }
}

/// Builds the host bridge object passed to `prelude.js`.
pub(crate) fn build_host_bridge(
    ctx: &mut HostCtx<'_>,
    log_fn: std::rc::Rc<dyn Fn(crate::LogLevel, String)>,
) -> Val {
    let bridge = ctx.new_object(6);

    let defer_fn = ctx.new_local_fn("defer", |ctx, args| {
        let Some(f) = ctx.pin_fn(args.get(0)) else {
            return Err(ctx.type_error("task.defer needs a function"));
        };
        let id = ctx
            .with_user_data_mut::<Sched, _>(|s| s.defer(f))
            .unwrap_or(0);
        Ok(Val::num(id as f64))
    });
    let delay_fn = ctx.new_local_fn("delay", |ctx, args| {
        let seconds = args.get(0).as_f64().unwrap_or(0.0);
        let Some(f) = ctx.pin_fn(args.get(1)) else {
            return Err(ctx.type_error("task.delay needs a function"));
        };
        let id = ctx
            .with_user_data_mut::<Sched, _>(|s| s.delay(seconds, f, false))
            .unwrap_or(0);
        Ok(Val::num(id as f64))
    });
    let wait_fn = ctx.new_local_fn("wait", |ctx, args| {
        let seconds = args.get(0).as_f64().unwrap_or(0.0);
        let Some(resolve) = ctx.pin_fn(args.get(1)) else {
            return Err(ctx.type_error("task.wait needs a resolver"));
        };
        let id = ctx
            .with_user_data_mut::<Sched, _>(|s| s.delay(seconds, resolve, true))
            .unwrap_or(0);
        Ok(Val::num(id as f64))
    });
    let cancel_fn = ctx.new_local_fn("cancel", |ctx, args| {
        let id = args.get(0).as_f64().unwrap_or(0.0) as u64;
        if let Some(Some(handle)) = ctx.with_user_data_mut::<Sched, _>(|s| s.cancel(id)) {
            ctx.unpin_fn(handle);
        }
        Ok(Val::UNDEFINED)
    });
    let report_err = ctx.new_local_fn("reportError", |ctx, args| {
        let msg = ctx.format_val(args.get(0));
        ctx.with_user_data_mut::<Sched, _>(|s| {
            s.errors.push(ScriptError::new(ErrorKind::Runtime, msg));
        });
        Ok(Val::UNDEFINED)
    });
    let log = ctx.new_local_fn("log", move |ctx, args| {
        let level = match args.get(0).as_i32().unwrap_or(0) {
            1 => crate::LogLevel::Warn,
            2 => crate::LogLevel::Error,
            _ => crate::LogLevel::Info,
        };
        let arr = args.get(1);
        let len = ctx.array_len(arr).unwrap_or(0);
        let mut parts = Vec::with_capacity(len);
        for i in 0..len {
            let v = ctx.array_get(arr, i).unwrap_or(Val::UNDEFINED);
            parts.push(ctx.format_val(v));
        }
        log_fn(level, parts.join(" "));
        Ok(Val::UNDEFINED)
    });

    let k = ctx.key("defer"); ctx.obj_push_new(bridge, k, defer_fn);
    let k = ctx.key("delay"); ctx.obj_push_new(bridge, k, delay_fn);
    let k = ctx.key("wait"); ctx.obj_push_new(bridge, k, wait_fn);
    let k = ctx.key("cancel"); ctx.obj_push_new(bridge, k, cancel_fn);
    let k = ctx.key("reportError"); ctx.obj_push_new(bridge, k, report_err);
    let k = ctx.key("log"); ctx.obj_push_new(bridge, k, log);
    bridge
}

/// Delivers completed host async Promises, due timers, deferred tasks, and JS microtask jobs,
/// running each callback in its own session entry so slice limits reset per callback.
pub(crate) fn poll(session: &mut Session, now: f64, limit_ms: u64) -> usize {
    let Some((done, due)) = session.with_user_data_mut::<Sched, _>(|s| {
        s.clock = now;
        s.read_at = rune::time::now();
        let done: Vec<_> = s
            .shared
            .take_completions()
            .into_iter()
            .filter_map(|(id, outcome)| Some((s.jobs.remove(&id)?, outcome)))
            .collect();
        let mut due = Vec::new();
        while let Some(Reverse(Due(at, id))) = s.timers.peek().copied() {
            if at > now {
                break;
            }
            s.timers.pop();
            if let Some(p) = s.parked.remove(&id) {
                due.push(p);
            }
        }
        s.maybe_compact_timers();
        (done, due)
    }) else {
        return 0;
    };

    let mut resumed = done.len() + due.len();
    for ((resolve, reject), outcome) in done {
        session.arm_slice(limit_ms);
        let entry = session.with_ctx(move |ctx| -> Result<(), ScriptError> {
            let res = match outcome {
                Ok(data) => {
                    let val = data.to_val(ctx);
                    let f = ctx.get_fn(resolve);
                    ctx.call_fn_val(f, Val::UNDEFINED, &[val])
                }
                Err(msg) => {
                    let err_val = ctx.error(&msg);
                    let f = ctx.get_fn(reject);
                    ctx.call_fn_val(f, Val::UNDEFINED, &[err_val])
                }
            };
            ctx.unpin_fn(resolve);
            ctx.unpin_fn(reject);
            res.map(|_| ())
                .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))
        });
        match entry {
            Ok(Ok(())) => {}
            Ok(Err(err)) => record_err(session, err),
            Err(diag) => record_err(session, ScriptError::from(diag)),
        }
        drain_microtasks(session);
    }

    for p in due {
        session.arm_slice(limit_ms);
        let elapsed = (now - p.since).max(0.0);
        let entry = session.with_ctx(move |ctx| -> Result<(), ScriptError> {
            let f = ctx.get_fn(p.func);
            let res = if p.is_wait {
                ctx.call_fn_val(f, Val::UNDEFINED, &[Val::num(elapsed)])
            } else {
                ctx.call_fn_val(f, Val::UNDEFINED, &[])
            };
            ctx.unpin_fn(p.func);
            res.map(|_| ())
                .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))
        });
        match entry {
            Ok(Ok(())) => {}
            Ok(Err(err)) => record_err(session, err),
            Err(diag) => record_err(session, ScriptError::from(diag)),
        }
        drain_microtasks(session);
    }

    resumed += drain_defers(session, limit_ms);
    resumed
}

/// Runs all queued deferred tasks (with a fresh slice per callback) and drains pending Promise microtasks.
pub(crate) fn drain_defers(session: &mut Session, limit_ms: u64) -> usize {
    drain_microtasks(session);
    let mut n = 0;
    loop {
        let next = session.with_user_data_mut::<Sched, _>(|s| {
            s.defers
                .pop_front()
                .map(|(id, func)| (func, s.pending_defers.remove(&id)))
        });
        let Some(Some((func, active))) = next else {
            break;
        };
        if !active {
            session.unpin_fn(func);
            continue;
        }
        session.arm_slice(limit_ms);
        let entry = session.with_ctx(move |ctx| -> Result<(), ScriptError> {
            let f = ctx.get_fn(func);
            let res = ctx.call_fn_val(f, Val::UNDEFINED, &[]);
            ctx.unpin_fn(func);
            res.map(|_| ())
                .map_err(|e| ScriptError::new(ErrorKind::Runtime, ctx.format_val(e)))
        });
        match entry {
            Ok(Ok(())) => {}
            Ok(Err(err)) => record_err(session, err),
            Err(diag) => record_err(session, ScriptError::from(diag)),
        }
        drain_microtasks(session);
        n += 1;
        if n >= 100_000 {
            let err = ScriptError::new(
                ErrorKind::Runtime,
                "task.defer: more than 100,000 deferred tasks in one batch",
            );
            session.with_user_data_mut::<Sched, _>(|s| {
                s.defers.clear();
                s.pending_defers.clear();
                s.errors.push(err);
            });
            break;
        }
    }
    n
}

pub(crate) fn drain_microtasks(session: &mut Session) {
    if session.has_pending_jobs()
        && let Err(diag) = session.drain_jobs()
    {
        record_err(session, ScriptError::from(diag));
    }
    let rejections = session.take_unhandled_rejections();
    if !rejections.is_empty() {
        session.with_user_data_mut::<Sched, _>(|s| {
            for msg in rejections {
                s.errors.push(ScriptError::new(
                    ErrorKind::Runtime,
                    format!("Unhandled promise rejection: {msg}"),
                ));
            }
        });
    }
}

fn record_err(session: &mut Session, err: ScriptError) {
    session.with_user_data_mut::<Sched, _>(|s| s.errors.push(err));
}