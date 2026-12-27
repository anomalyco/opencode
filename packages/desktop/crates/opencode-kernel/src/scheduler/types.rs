//! Scheduler vocabulary: execution [`Phase`]s, named [`Stage`]s, and declarative [`System`]
//! registrations with their [`Scheduled`] builder handle.

/// Ordered execution phases within a single frame poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Phase {
    /// Pull external inputs, worker results, network events, and timers into state.
    Ingest = 0,
    /// Recompute derived views, indices, and projections from ingested state.
    Derive = 1,
    /// Trigger follow-up actions, animations, focus shifts, and UI reactions.
    React = 2,
    /// Flush dirty persistence state, window geometry, and background caches.
    Persist = 3,
}

impl Phase {
    /// All four phases in execution order.
    pub const ALL: [Phase; 4] = [Phase::Ingest, Phase::Derive, Phase::React, Phase::Persist];

    pub(super) const fn index(self) -> usize {
        self as usize
    }
}

/// A named execution stage within a [`Phase`].
///
/// Hosts declare stages in execution order via [`super::LifecycleScheduler::add_stage`] /
/// [`crate::KernelBuilder::add_stages`]. Systems target a `Stage` and may declare explicit
/// `after` edges instead of numeric slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Stage {
    pub phase: Phase,
    pub name: &'static str,
}

impl Stage {
    /// Creates a stage descriptor for `phase`.
    pub const fn new(phase: Phase, name: &'static str) -> Self {
        Self { phase, name }
    }
}

pub type SystemFn<S> = fn(&mut S, f64, &mut rune::Tx) -> bool;
pub type SetupFn<S> = fn(&mut S, rune::Waker);
pub type RestFn<S> = fn(&mut S, &dyn Fn(&str) -> bool);
pub type VisibilityFn<S> = fn(&mut S, bool, &mut rune::Tx);
pub type CloseFn<S> = fn(&mut S);

/// Declarative per-tick system registration: target [`Stage`], unique name, optional `after`
/// dependencies, and system callback.
pub struct System<S> {
    pub(super) stage: Stage,
    pub(super) name: &'static str,
    pub(super) after: Vec<&'static str>,
    pub(super) run: SystemFn<S>,
    pub(super) per_server: Option<SystemFn<S>>,
}

impl<S> Clone for System<S> {
    fn clone(&self) -> Self {
        Self {
            stage: self.stage,
            name: self.name,
            after: self.after.clone(),
            run: self.run,
            per_server: self.per_server,
        }
    }
}

impl<S> System<S> {
    /// Creates a system targeting `stage` with unique identifier `name`.
    pub fn new(stage: Stage, name: &'static str, run: SystemFn<S>) -> Self {
        Self { stage, name, after: Vec::new(), run, per_server: None }
    }

    /// Declares that this system must execute after system `dep`.
    ///
    /// `dep` must exist in the same or an earlier `(Phase, Stage)`; missing targets, later-stage
    /// targets, and cycles panic when the schedule is finalized via [`super::LifecycleScheduler::resolve`].
    pub fn after(mut self, dep: &'static str) -> Self {
        self.after.push(dep);
        self
    }

    /// Declares that this system must execute after every system in `deps`.
    pub fn after_all(mut self, deps: &[&'static str]) -> Self {
        self.after.extend_from_slice(deps);
        self
    }

    /// Marks this system as also running during background per-server ticks
    /// ([`super::LifecycleScheduler::run_per_server`]) in the resolved global schedule order.
    pub fn per_server(mut self, run: SystemFn<S>) -> Self {
        self.per_server = Some(run);
        self
    }
}

/// Builder handle for attaching ordering constraints to a just-registered system.
pub struct Scheduled<'a, S> {
    pub(super) system: &'a mut System<S>,
}

impl<S> Scheduled<'_, S> {
    /// Declares that this system must execute after system `dep`.
    ///
    /// `dep` must exist in the same or an earlier `(Phase, Stage)`; missing targets, later-stage
    /// targets, and cycles panic when the schedule is finalized via [`super::LifecycleScheduler::resolve`].
    pub fn after(self, dep: &'static str) -> Self {
        self.system.after.push(dep);
        self
    }

    /// Declares that this system must execute after every system in `deps`.
    pub fn after_all(self, deps: &[&'static str]) -> Self {
        self.system.after.extend_from_slice(deps);
        self
    }

    /// Marks this system as also running during background per-server ticks
    /// ([`super::LifecycleScheduler::run_per_server`]) in the resolved global schedule order.
    pub fn per_server(self, run: SystemFn<S>) -> Self {
        self.system.per_server = Some(run);
        self
    }
}
