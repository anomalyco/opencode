//! Explicit four-phase tick scheduler (named [`Stage`]s + `after` dependency DAG) and window
//! lifecycle hooks (`setup`, `rest`, `visibility`, `close`).

mod resolve;
mod types;

use std::fmt;
use std::ops::Range;
use std::sync::Arc;

pub use types::{CloseFn, Phase, RestFn, Scheduled, SetupFn, Stage, System, SystemFn, VisibilityFn};

#[derive(Clone, Copy)]
struct SystemMeta {
    stage: &'static str,
    name: &'static str,
}

struct RestEntry<S> {
    name: &'static str,
    run: RestFn<S>,
}

impl<S> Clone for RestEntry<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for RestEntry<S> {}

struct Schedule<S> {
    stages: [Vec<&'static str>; 4],
    pending: Vec<System<S>>,
    /// Flat SoA resolved function pointers across all 4 phases (keeps `run_all` L1D-dense).
    runs: Vec<SystemFn<S>>,
    /// Parallel `(stage, name)` metadata matching `runs` 1:1.
    meta: Vec<SystemMeta>,
    phase_ranges: [Range<usize>; 4],
    per_server_runs: Vec<SystemFn<S>>,
    per_server_meta: Vec<SystemMeta>,
    id: u64,
    resolved: bool,
    setup: Vec<SetupFn<S>>,
    rest: Vec<RestEntry<S>>,
    visibility: Vec<VisibilityFn<S>>,
    close: Vec<CloseFn<S>>,
}

impl<S> Default for Schedule<S> {
    fn default() -> Self {
        Self {
            stages: [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
            pending: Vec::new(),
            runs: Vec::new(),
            meta: Vec::new(),
            phase_ranges: [0..0, 0..0, 0..0, 0..0],
            per_server_runs: Vec::new(),
            per_server_meta: Vec::new(),
            id: 0,
            resolved: true,
            setup: Vec::new(),
            rest: Vec::new(),
            visibility: Vec::new(),
            close: Vec::new(),
        }
    }
}

impl<S> Clone for Schedule<S> {
    fn clone(&self) -> Self {
        Self {
            stages: self.stages.clone(),
            pending: self.pending.clone(),
            runs: self.runs.clone(),
            meta: self.meta.clone(),
            phase_ranges: self.phase_ranges.clone(),
            per_server_runs: self.per_server_runs.clone(),
            per_server_meta: self.per_server_meta.clone(),
            id: self.id,
            resolved: self.resolved,
            setup: self.setup.clone(),
            rest: self.rest.clone(),
            visibility: self.visibility.clone(),
            close: self.close.clone(),
        }
    }
}

/// Phase-ordered system scheduler and lifecycle hook registry for host state `S`.
///
/// Cloning is O(1) (shared immutable hook lists once built), allowing a host that embeds
/// [`crate::Kernel<S>`] inside `S` to clone the scheduler handle before passing `&mut S` into
/// registered systems without borrow conflicts.
pub struct LifecycleScheduler<S> {
    inner: Option<Arc<Schedule<S>>>,
}

impl<S> Clone for LifecycleScheduler<S> {
    fn clone(&self) -> Self {
        Self { inner: self.inner.clone() }
    }
}

impl<S> Default for LifecycleScheduler<S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S> LifecycleScheduler<S> {
    /// Creates an empty scheduler with no registered systems or hooks.
    pub const fn new() -> Self {
        Self { inner: None }
    }

    fn schedule_mut(&mut self) -> &mut Schedule<S> {
        Arc::make_mut(self.inner.get_or_insert_with(|| Arc::new(Schedule::default())))
    }

    /// Declares a named execution stage inside `stage.phase`.
    ///
    /// Stages within each phase execute in declaration order. Duplicate stage names panic when
    /// the schedule is finalized via [`Self::resolve`].
    pub fn add_stage(&mut self, stage: Stage) {
        let sched = self.schedule_mut();
        sched.stages[stage.phase.index()].push(stage.name);
        sched.resolved = false;
        sched.id = 0;
    }

    /// Declares multiple execution stages in order.
    pub fn add_stages(&mut self, stages: &[Stage]) {
        for &stage in stages {
            self.add_stage(stage);
        }
    }

    /// Registers a per-tick system in its declared [`Stage`], returning a [`Scheduled`] handle
    /// for chaining explicit `after` edges.
    pub fn schedule(&mut self, stage: Stage, name: &'static str, run: SystemFn<S>) -> Scheduled<'_, S> {
        let sched = self.schedule_mut();
        let idx = sched.pending.len();
        sched.pending.push(System::new(stage, name, run));
        sched.resolved = false;
        sched.id = 0;
        Scheduled { system: &mut sched.pending[idx] }
    }

    /// Registers a pre-built [`System`] in its declared [`Stage`].
    pub fn schedule_system(&mut self, system: System<S>) {
        let sched = self.schedule_mut();
        sched.pending.push(system);
        sched.resolved = false;
        sched.id = 0;
    }

    /// Registers a one-time window setup hook invoked with the window's `Waker`.
    pub fn add_setup(&mut self, _name: &'static str, f: SetupFn<S>) {
        self.schedule_mut().setup.push(f);
    }

    /// Registers an idle/rest memory-eviction hook receiving a predicate of session IDs to keep.
    pub fn add_rest(&mut self, name: &'static str, f: RestFn<S>) {
        self.schedule_mut().rest.push(RestEntry { name, run: f });
    }

    /// Registers a window visibility-change hook (`shown == true` when visible).
    pub fn add_visibility(&mut self, _name: &'static str, f: VisibilityFn<S>) {
        self.schedule_mut().visibility.push(f);
    }

    /// Registers a window close hook.
    pub fn add_close(&mut self, _name: &'static str, f: CloseFn<S>) {
        self.schedule_mut().close.push(f);
    }

    /// Unique monotonic identifier for the current resolved schedule, or `0` when empty or
    /// unresolved. Hosts may key dense per-system dispatch metadata caches on this stamp.
    #[inline]
    pub fn schedule_id(&self) -> u64 {
        self.inner.as_deref().map_or(0, |s| if s.resolved { s.id } else { 0 })
    }

    #[inline]
    #[track_caller]
    fn resolved_inner(&self) -> Option<&Schedule<S>> {
        let inner = self.inner.as_deref()?;
        assert!(
            inner.resolved,
            "LifecycleScheduler: schedule has unresolved registrations; call resolve() or KernelBuilder::build() before running"
        );
        Some(inner)
    }

    /// Runs all four phases in order (`Ingest` -> `Derive` -> `React` -> `Persist`).
    #[track_caller]
    pub fn run_all(&self, state: &mut S, now: f64, tx: &mut rune::Tx) -> bool {
        let Some(inner) = self.resolved_inner() else { return false };
        let mut changed = false;
        for &run in &inner.runs {
            if run(state, now, tx) {
                changed = true;
            }
        }
        changed
    }

    /// Dense-indexed variant of [`Self::run_all`]: invokes `around` with each system's global
    /// resolved index (`0..system_count()`) without loading `(stage, name)` metadata.
    #[track_caller]
    pub fn run_all_indexed<F>(
        &self,
        state: &mut S,
        now: f64,
        tx: &mut rune::Tx,
        around: &mut F,
    ) -> bool
    where
        F: FnMut(usize, &mut S, f64, &mut rune::Tx, SystemFn<S>) -> bool,
    {
        let Some(inner) = self.resolved_inner() else { return false };
        let mut changed = false;
        for (idx, &run) in inner.runs.iter().enumerate() {
            if around(idx, state, now, tx, run) {
                changed = true;
            }
        }
        changed
    }

    /// Runs every system marked with [`Scheduled::per_server`] in the global resolved schedule
    /// order across all phases. Returns `true` if any per-server callback reported a change.
    #[track_caller]
    pub fn run_per_server(&self, state: &mut S, now: f64, tx: &mut rune::Tx) -> bool {
        let Some(inner) = self.resolved_inner() else { return false };
        let mut changed = false;
        for &run in &inner.per_server_runs {
            if run(state, now, tx) {
                changed = true;
            }
        }
        changed
    }

    /// Zero-allocation instrumented variant of [`Self::run_per_server`].
    #[track_caller]
    pub fn run_per_server_timed<F>(
        &self,
        state: &mut S,
        now: f64,
        tx: &mut rune::Tx,
        around: &mut F,
    ) -> bool
    where
        F: FnMut(&'static str, &'static str, &mut S, f64, &mut rune::Tx, SystemFn<S>) -> bool,
    {
        let Some(inner) = self.resolved_inner() else { return false };
        let mut changed = false;
        for (meta, &run) in inner.per_server_meta.iter().zip(&inner.per_server_runs) {
            if around(meta.stage, meta.name, state, now, tx, run) {
                changed = true;
            }
        }
        changed
    }

    /// Runs all registered setup hooks in registration order.
    pub fn run_setup(&self, state: &mut S, waker: rune::Waker) {
        let Some(inner) = self.inner.as_deref() else { return };
        for &run in &inner.setup {
            run(state, waker.clone());
        }
    }

    /// Runs all registered rest/eviction hooks in registration order.
    pub fn run_rest(&self, state: &mut S, keep_session: &dyn Fn(&str) -> bool) {
        let Some(inner) = self.inner.as_deref() else { return };
        for hook in &inner.rest {
            (hook.run)(state, keep_session);
        }
    }

    /// Runs all registered visibility hooks in registration order.
    pub fn run_visibility(&self, state: &mut S, shown: bool, tx: &mut rune::Tx) {
        let Some(inner) = self.inner.as_deref() else { return };
        for &run in &inner.visibility {
            run(state, shown, tx);
        }
    }

    /// Runs all registered close hooks in registration order.
    pub fn run_close(&self, state: &mut S) {
        let Some(inner) = self.inner.as_deref() else { return };
        for &run in &inner.close {
            run(state);
        }
    }

    /// Iterates the resolved names of systems registered in `phase`.
    #[track_caller]
    pub fn system_names(&self, phase: Phase) -> impl Iterator<Item = &'static str> + '_ {
        if let Some(inner) = self.inner.as_deref() {
            assert!(inner.resolved, "LifecycleScheduler: call resolve() before inspecting systems");
        }
        self.inner
            .as_deref()
            .into_iter()
            .flat_map(move |s| s.meta[s.phase_ranges[phase.index()].clone()].iter().map(|m| m.name))
    }

    /// Iterates the resolved `(stage_name, system_name)` pairs in execution order for `phase`.
    #[track_caller]
    pub fn resolved_systems(&self, phase: Phase) -> impl Iterator<Item = (&'static str, &'static str)> + '_ {
        if let Some(inner) = self.inner.as_deref() {
            assert!(inner.resolved, "LifecycleScheduler: call resolve() before inspecting systems");
        }
        self.inner.as_deref().into_iter().flat_map(move |s| {
            s.meta[s.phase_ranges[phase.index()].clone()].iter().map(|m| (m.stage, m.name))
        })
    }

    /// Iterates the names of registered rest hooks.
    pub fn rest_names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.inner.as_deref().into_iter().flat_map(|s| s.rest.iter().map(|entry| entry.name))
    }

    /// Total number of tick systems across all phases.
    #[track_caller]
    pub fn system_count(&self) -> usize {
        if let Some(inner) = self.inner.as_deref() {
            assert!(inner.resolved, "LifecycleScheduler: call resolve() before inspecting systems");
        }
        self.inner.as_deref().map_or(0, |s| s.runs.len())
    }
}

impl<S> LifecycleScheduler<S> {
    /// Approximate heap bytes retained by the resolved tick schedule and lifecycle hook vectors,
    /// deduplicated by `Arc` pointer against `seen`.
    pub fn estimated_bytes(&self, seen: &mut std::collections::HashSet<usize>) -> usize {
        let Some(arc) = &self.inner else { return 0 };
        if !seen.insert(Arc::as_ptr(arc).addr()) {
            return 0;
        }
        let s = arc.as_ref();
        let stages_bytes = s.stages.iter().fold(0usize, |acc, v| {
            acc.saturating_add(v.capacity().saturating_mul(size_of::<&'static str>()))
        });
        let pending_edges = s.pending.iter().fold(0usize, |acc, sys| {
            acc.saturating_add(sys.after.capacity().saturating_mul(size_of::<&'static str>()))
        });
        size_of::<Schedule<S>>()
            .saturating_add(stages_bytes)
            .saturating_add(s.pending.capacity().saturating_mul(size_of::<System<S>>()))
            .saturating_add(pending_edges)
            .saturating_add(s.runs.capacity().saturating_mul(size_of::<SystemFn<S>>()))
            .saturating_add(s.meta.capacity().saturating_mul(size_of::<SystemMeta>()))
            .saturating_add(
                s.per_server_runs
                    .capacity()
                    .saturating_mul(size_of::<SystemFn<S>>()),
            )
            .saturating_add(
                s.per_server_meta
                    .capacity()
                    .saturating_mul(size_of::<SystemMeta>()),
            )
            .saturating_add(s.setup.capacity().saturating_mul(size_of::<SetupFn<S>>()))
            .saturating_add(s.rest.capacity().saturating_mul(size_of::<RestEntry<S>>()))
            .saturating_add(
                s.visibility
                    .capacity()
                    .saturating_mul(size_of::<VisibilityFn<S>>()),
            )
            .saturating_add(s.close.capacity().saturating_mul(size_of::<CloseFn<S>>()))
    }
}

impl<S> fmt::Debug for LifecycleScheduler<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (ingest, derive, react, persist, setup, rest, visibility, close) = match self.inner.as_deref() {
            Some(s) => (
                s.phase_ranges[Phase::Ingest.index()].len(),
                s.phase_ranges[Phase::Derive.index()].len(),
                s.phase_ranges[Phase::React.index()].len(),
                s.phase_ranges[Phase::Persist.index()].len(),
                s.setup.len(),
                s.rest.len(),
                s.visibility.len(),
                s.close.len(),
            ),
            None => (0, 0, 0, 0, 0, 0, 0, 0),
        };
        f.debug_struct("LifecycleScheduler")
            .field("ingest", &ingest)
            .field("derive", &derive)
            .field("react", &react)
            .field("persist", &persist)
            .field("setup", &setup)
            .field("rest", &rest)
            .field("visibility", &visibility)
            .field("close", &close)
            .finish()
    }
}
