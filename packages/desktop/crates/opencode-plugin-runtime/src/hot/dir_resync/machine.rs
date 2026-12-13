//! Pure explicit state machine for [`super::DirResyncWatcher`].
//!
//! Zero filesystem, thread, channel, clock, or `notify::Watcher` I/O lives in this module:
//! [`step`] consumes the current [`WatcherState`] and one [`WatcherEvent`], updates the state,
//! and returns [`WatcherEffect`] values for the worker thread to execute.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::super::path_may_affect_snapshot;

/// Base backoff delay (ms) for failed watch registrations (`250ms, 500ms, ..., 30s` capped).
const RETRY_BASE_MS: u64 = 250;
/// Bounded maximum delay (ms) between automatic watch registration retries.
const RETRY_MAX_MS: u64 = 30_000;

pub(super) fn retry_delay_ms(attempt: u32) -> u64 {
    let shift = attempt.saturating_sub(1).min(7);
    RETRY_BASE_MS.saturating_mul(1u64 << shift).min(RETRY_MAX_MS)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DirIdentity {
    pub(super) canonical: PathBuf,
    #[cfg(unix)]
    pub(super) dev_ino: (u64, u64),
    #[cfg(not(unix))]
    pub(super) created: Option<std::time::SystemTime>,
}

/// Registration status derived strictly from settled [`WatcherState`] values.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct RegistrationStatus {
    pub(super) all_registered: bool,
    pub(super) registered_dirs: BTreeSet<PathBuf>,
}

/// Result of probing one desired directory on the worker thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DirProbe {
    pub(super) dir: PathBuf,
    pub(super) identity: Option<DirIdentity>,
    pub(super) parent: Option<PathBuf>,
}

/// Result of one `notify::Watcher::watch` attempt on the worker thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WatchResult {
    pub(super) path: PathBuf,
    pub(super) ok: bool,
}

/// Explicit per-directory watch registration state inside [`WatchTable`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DirWatchState {
    /// Direct recursive watch is live on `dir`, plus non-recursive `parent` watch when present.
    Watched { identity: DirIdentity, parent: Option<PathBuf> },
    /// `dir` does not currently exist; `fallback_parent` is watched non-recursively.
    Missing { fallback_parent: Option<PathBuf> },
    /// `dir` exists, but registering its direct recursive watch failed (e.g. OS watch limit);
    /// `fallback_parent` is watched best-effort while bounded backoff retries recover.
    DirectWatchFailed { fallback_parent: Option<PathBuf> },
}

#[derive(Clone, Debug)]
pub(super) struct PendingDirectWatch {
    identity: DirIdentity,
    parent: Option<PathBuf>,
    was_watched: bool,
}

struct EventClassification {
    probe_dirs: Vec<PathBuf>,
    force_recheck: BTreeSet<PathBuf>,
    content_changed: bool,
}

#[derive(Clone, Debug)]
pub(super) struct WatchTable {
    desired: Vec<PathBuf>,
    states: BTreeMap<PathBuf, DirWatchState>,
    active_recursive: BTreeSet<PathBuf>,
    active_parents: BTreeSet<PathBuf>,
}

impl WatchTable {
    fn new(desired: Vec<PathBuf>) -> Self {
        Self {
            desired,
            states: BTreeMap::new(),
            active_recursive: BTreeSet::new(),
            active_parents: BTreeSet::new(),
        }
    }

    fn is_watched(&self, path: &Path) -> bool {
        self.active_recursive.contains(path) || self.active_parents.contains(path)
    }

    fn dir_covered(&self, dir: &Path) -> bool {
        match self.states.get(dir) {
            Some(DirWatchState::Watched { parent, .. }) => {
                self.active_recursive.contains(dir)
                    && parent.as_ref().is_none_or(|p| self.is_watched(p))
            }
            Some(DirWatchState::Missing { fallback_parent }) => {
                fallback_parent.as_ref().is_some_and(|p| self.is_watched(p))
            }
            Some(DirWatchState::DirectWatchFailed { .. }) | None => false,
        }
    }

    fn coverage_complete(&self) -> bool {
        self.desired.iter().all(|dir| self.dir_covered(dir))
    }

    fn incomplete_dirs(&self) -> Vec<PathBuf> {
        self.desired.iter().filter(|d| !self.dir_covered(d)).cloned().collect()
    }

    fn missing_dirs(&self) -> Vec<PathBuf> {
        self.desired
            .iter()
            .filter(|d| matches!(self.states.get(*d), Some(DirWatchState::Missing { .. })))
            .cloned()
            .collect()
    }

    fn registered_dirs(&self) -> BTreeSet<PathBuf> {
        self.desired
            .iter()
            .filter(|d| {
                self.active_recursive.contains(*d)
                    && matches!(self.states.get(*d), Some(DirWatchState::Watched { .. }))
            })
            .cloned()
            .collect()
    }

    fn want_parents(&self) -> BTreeSet<PathBuf> {
        let mut want = BTreeSet::new();
        for st in self.states.values() {
            let parent = match st {
                DirWatchState::Watched { parent, .. } => parent.as_ref(),
                DirWatchState::Missing { fallback_parent }
                | DirWatchState::DirectWatchFailed { fallback_parent } => fallback_parent.as_ref(),
            };
            if let Some(p) = parent
                && !self.active_recursive.contains(p)
            {
                want.insert(p.clone());
            }
        }
        want
    }

    fn any_path_relevant(&self, paths: &[PathBuf]) -> bool {
        paths.iter().any(|p| {
            self.desired.iter().any(|dir| {
                if p.starts_with(dir) || dir.starts_with(p) {
                    return true;
                }
                matches!(
                    self.states.get(dir),
                    Some(DirWatchState::Watched { identity, .. })
                        if identity.canonical != *dir
                            && (p.starts_with(&identity.canonical)
                                || identity.canonical.starts_with(p))
                )
            })
        })
    }

    fn classify_events(&self, batch: &[(notify::EventKind, Vec<PathBuf>)]) -> EventClassification {
        let mut probe_dirs = Vec::new();
        let mut force_recheck = BTreeSet::new();
        let mut content_changed = false;
        for dir in &self.desired {
            let canonical = match self.states.get(dir) {
                Some(DirWatchState::Watched { identity, .. }) if identity.canonical != *dir => {
                    Some(identity.canonical.as_path())
                }
                _ => None,
            };
            let (mut ancestor_or_self, mut force) = (false, false);
            for (kind, paths) in batch {
                let structural = kind.is_create()
                    || kind.is_remove()
                    || matches!(
                        kind,
                        notify::EventKind::Modify(notify::event::ModifyKind::Name(_))
                            | notify::EventKind::Any
                    );
                for p in paths {
                    if dir.starts_with(p) || canonical.is_some_and(|c| c.starts_with(p)) {
                        ancestor_or_self = true;
                        if structural && (p == dir || canonical == Some(p.as_path())) {
                            force = true;
                        }
                    }
                    let in_logical =
                        p != dir && p.starts_with(dir) && path_may_affect_snapshot(dir, p);
                    let in_canonical = canonical.is_some_and(|c| {
                        p.as_path() != c && p.starts_with(c) && path_may_affect_snapshot(c, p)
                    });
                    if in_logical || in_canonical {
                        content_changed = true;
                    }
                }
            }
            if ancestor_or_self {
                probe_dirs.push(dir.clone());
                if force {
                    force_recheck.insert(dir.clone());
                }
            }
        }
        EventClassification { probe_dirs, force_recheck, content_changed }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DegradedTrigger {
    RetryTimer,
    ExplicitRetry,
    FsEvent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReconcileOrigin {
    Initial,
    FromWatching,
    FromDegraded { prev_attempt: u32, trigger: DegradedTrigger },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FallbackVerification {
    VerifyOnce,
    Settling,
}

#[derive(Clone, Debug)]
pub(super) enum ProbePhase {
    Primary { force_recheck: BTreeSet<PathBuf> },
    VerifyMissing,
}

#[derive(Clone, Debug)]
pub(super) struct ReconcileCtx {
    table: WatchTable,
    origin: ReconcileOrigin,
    dirty_pending: bool,
}

#[derive(Clone, Debug)]
pub(super) enum ReconcileStage {
    Probes { phase: ProbePhase },
    DirectWatches {
        pending: BTreeMap<PathBuf, PendingDirectWatch>,
        verification: FallbackVerification,
    },
    ParentWatches { verify_missing_after: Vec<(PathBuf, PathBuf)> },
}

/// Explicit state machine phases for [`super::DirResyncWatcher`].
#[derive(Clone, Debug)]
pub(super) enum WatcherState {
    Starting,
    Reconciling { ctx: ReconcileCtx, stage: ReconcileStage },
    /// Settled with all required watches live; no retry timer is active.
    Watching { table: WatchTable },
    /// Settled with incomplete watch coverage; bounded-backoff retry timer is active.
    Degraded { table: WatchTable, retry_attempt: u32 },
    Stopped,
}

impl WatcherState {
    /// Derives published registration status strictly from settled states.
    pub(super) fn registration_status(&self) -> RegistrationStatus {
        match self {
            Self::Watching { table } => RegistrationStatus {
                all_registered: true,
                registered_dirs: table.registered_dirs(),
            },
            Self::Degraded { table, .. } => RegistrationStatus {
                all_registered: false,
                registered_dirs: table.registered_dirs(),
            },
            Self::Starting | Self::Reconciling { .. } | Self::Stopped => {
                RegistrationStatus::default()
            }
        }
    }

    pub(super) fn any_path_relevant(&self, paths: &[PathBuf]) -> bool {
        match self {
            Self::Watching { table } | Self::Degraded { table, .. } => table.any_path_relevant(paths),
            Self::Reconciling { ctx, .. } => ctx.table.any_path_relevant(paths),
            Self::Starting | Self::Stopped => false,
        }
    }
}

/// Events fed into the pure [`step`] transition function.
#[derive(Debug)]
pub(super) enum WatcherEvent {
    Start { desired: Vec<PathBuf> },
    DirsProbed(Vec<DirProbe>),
    DirectWatchesApplied { unwatched: Vec<PathBuf>, results: Vec<WatchResult> },
    ParentWatchesApplied { unwatched: Vec<PathBuf>, results: Vec<WatchResult> },
    FsEventBatch(Vec<(notify::EventKind, Vec<PathBuf>)>),
    RetryTimerFired,
    RetryRequested,
    Stop,
}

/// Effects emitted by [`step`] and executed exclusively on the worker thread.
#[derive(Debug)]
pub(super) enum WatcherEffect {
    ProbeDirs(Vec<PathBuf>),
    ApplyDirectWatches { unwatch: Vec<PathBuf>, watch: Vec<PathBuf> },
    ApplyParentWatches { unwatch: Vec<PathBuf>, watch: Vec<PathBuf> },
    PublishStatus(RegistrationStatus),
    ScheduleRetry { delay_ms: u64 },
    CancelRetryTimer,
    NotifyDirty,
}

fn notify_on_change(origin: ReconcileOrigin, verification: FallbackVerification) -> bool {
    !matches!(
        (origin, verification),
        (ReconcileOrigin::Initial, FallbackVerification::VerifyOnce)
    )
}

fn start_reconcile(
    state: &mut WatcherState,
    ctx: ReconcileCtx,
    probe_dirs: Vec<PathBuf>,
    force_recheck: BTreeSet<PathBuf>,
) -> Vec<WatcherEffect> {
    *state = WatcherState::Reconciling {
        ctx,
        stage: ReconcileStage::Probes { phase: ProbePhase::Primary { force_recheck } },
    };
    vec![WatcherEffect::ProbeDirs(probe_dirs)]
}

fn settle(state: &mut WatcherState, ctx: ReconcileCtx) -> Vec<WatcherEffect> {
    let ReconcileCtx { table, origin, dirty_pending } = ctx;
    if table.coverage_complete() {
        let recovered = matches!(origin, ReconcileOrigin::FromDegraded { .. });
        *state = WatcherState::Watching { table };
        let mut effects = vec![
            WatcherEffect::PublishStatus(state.registration_status()),
            WatcherEffect::CancelRetryTimer,
        ];
        if dirty_pending || recovered {
            effects.push(WatcherEffect::NotifyDirty);
        }
        return effects;
    }
    let (next_attempt, schedule_timer) = match origin {
        ReconcileOrigin::Initial | ReconcileOrigin::FromWatching => (1, true),
        ReconcileOrigin::FromDegraded { prev_attempt, trigger: DegradedTrigger::RetryTimer } => {
            (prev_attempt.saturating_add(1), true)
        }
        ReconcileOrigin::FromDegraded { prev_attempt, trigger: DegradedTrigger::ExplicitRetry } => {
            (prev_attempt.max(1), true)
        }
        ReconcileOrigin::FromDegraded { prev_attempt, trigger: DegradedTrigger::FsEvent } => {
            (prev_attempt.max(1), false)
        }
    };
    *state = WatcherState::Degraded { table, retry_attempt: next_attempt };
    let mut effects = vec![WatcherEffect::PublishStatus(state.registration_status())];
    if schedule_timer {
        effects.push(WatcherEffect::ScheduleRetry { delay_ms: retry_delay_ms(next_attempt) });
    }
    if dirty_pending {
        effects.push(WatcherEffect::NotifyDirty);
    }
    effects
}

fn advance_to_parent_watches(
    state: &mut WatcherState,
    ctx: ReconcileCtx,
    verification: FallbackVerification,
) -> Vec<WatcherEffect> {
    let want = ctx.table.want_parents();
    let unwatch: Vec<PathBuf> =
        ctx.table.active_parents.iter().filter(|p| !want.contains(*p)).cloned().collect();
    let watch: Vec<PathBuf> =
        want.iter().filter(|p| !ctx.table.active_parents.contains(*p)).cloned().collect();
    if unwatch.is_empty() && watch.is_empty() {
        return settle(state, ctx);
    }
    let watch_set: BTreeSet<&Path> = watch.iter().map(PathBuf::as_path).collect();
    let verify_missing_after = match verification {
        FallbackVerification::VerifyOnce => ctx
            .table
            .desired
            .iter()
            .filter_map(|dir| match ctx.table.states.get(dir) {
                Some(DirWatchState::Missing { fallback_parent: Some(p) })
                    if watch_set.contains(p.as_path()) =>
                {
                    Some((dir.clone(), p.clone()))
                }
                _ => None,
            })
            .collect(),
        FallbackVerification::Settling => Vec::new(),
    };
    *state = WatcherState::Reconciling {
        ctx,
        stage: ReconcileStage::ParentWatches { verify_missing_after },
    };
    vec![WatcherEffect::ApplyParentWatches { unwatch, watch }]
}

fn apply_probes(
    state: &mut WatcherState,
    mut ctx: ReconcileCtx,
    phase: ProbePhase,
    probes: Vec<DirProbe>,
) -> Vec<WatcherEffect> {
    let (force_recheck, verification) = match phase {
        ProbePhase::Primary { force_recheck } => {
            (Some(force_recheck), FallbackVerification::VerifyOnce)
        }
        ProbePhase::VerifyMissing => (None, FallbackVerification::Settling),
    };
    let notify_change = notify_on_change(ctx.origin, verification);
    let (mut unwatch, mut watch, mut pending) = (Vec::new(), Vec::new(), BTreeMap::new());
    for probe in probes {
        let dir = probe.dir;
        let prev_dir = ctx.table.states.get(&dir).cloned();
        let force = force_recheck.as_ref().is_some_and(|set| set.contains(&dir));
        match (prev_dir, probe.identity) {
            (Some(DirWatchState::Watched { identity, .. }), Some(next_id))
                if identity == next_id && !force && ctx.table.active_recursive.contains(&dir) =>
            {
                ctx.table
                    .states
                    .insert(dir, DirWatchState::Watched { identity, parent: probe.parent });
            }
            (prev_dir, Some(next_id)) => {
                if ctx.table.is_watched(&dir) {
                    unwatch.push(dir.clone());
                }
                watch.push(dir.clone());
                pending.insert(
                    dir,
                    PendingDirectWatch {
                        identity: next_id,
                        parent: probe.parent,
                        was_watched: matches!(prev_dir, Some(DirWatchState::Watched { .. })),
                    },
                );
            }
            (prev_dir, None) => {
                if ctx.table.active_recursive.contains(&dir) {
                    unwatch.push(dir.clone());
                }
                if notify_change
                    && matches!(
                        prev_dir,
                        Some(DirWatchState::Watched { .. } | DirWatchState::DirectWatchFailed { .. })
                    )
                {
                    ctx.dirty_pending = true;
                }
                ctx.table
                    .states
                    .insert(dir, DirWatchState::Missing { fallback_parent: probe.parent });
            }
        }
    }
    if !unwatch.is_empty() || !watch.is_empty() {
        *state = WatcherState::Reconciling {
            ctx,
            stage: ReconcileStage::DirectWatches { pending, verification },
        };
        return vec![WatcherEffect::ApplyDirectWatches { unwatch, watch }];
    }
    advance_to_parent_watches(state, ctx, verification)
}

fn apply_direct_watches(
    state: &mut WatcherState,
    mut ctx: ReconcileCtx,
    mut pending: BTreeMap<PathBuf, PendingDirectWatch>,
    verification: FallbackVerification,
    unwatched: Vec<PathBuf>,
    results: Vec<WatchResult>,
) -> Vec<WatcherEffect> {
    let notify_change = notify_on_change(ctx.origin, verification);
    for p in unwatched {
        ctx.table.active_recursive.remove(&p);
        ctx.table.active_parents.remove(&p);
    }
    for res in results {
        let Some(info) = pending.remove(&res.path) else { continue };
        if res.ok {
            ctx.table.active_recursive.insert(res.path.clone());
            ctx.table.states.insert(
                res.path,
                DirWatchState::Watched { identity: info.identity, parent: info.parent },
            );
            if notify_change {
                ctx.dirty_pending = true;
            }
        } else {
            ctx.table.states.insert(
                res.path,
                DirWatchState::DirectWatchFailed { fallback_parent: info.parent },
            );
            if notify_change && info.was_watched {
                ctx.dirty_pending = true;
            }
        }
    }
    advance_to_parent_watches(state, ctx, verification)
}

fn apply_parent_watches(
    state: &mut WatcherState,
    mut ctx: ReconcileCtx,
    verify_missing_after: Vec<(PathBuf, PathBuf)>,
    unwatched: Vec<PathBuf>,
    results: Vec<WatchResult>,
) -> Vec<WatcherEffect> {
    for p in unwatched {
        ctx.table.active_parents.remove(&p);
    }
    let mut newly_watched = BTreeSet::new();
    for res in results {
        if res.ok {
            ctx.table.active_parents.insert(res.path.clone());
            newly_watched.insert(res.path);
        }
    }
    let verify_dirs: Vec<PathBuf> = verify_missing_after
        .into_iter()
        .filter_map(|(dir, parent)| newly_watched.contains(&parent).then_some(dir))
        .collect();
    if !verify_dirs.is_empty() {
        *state = WatcherState::Reconciling {
            ctx,
            stage: ReconcileStage::Probes { phase: ProbePhase::VerifyMissing },
        };
        return vec![WatcherEffect::ProbeDirs(verify_dirs)];
    }
    settle(state, ctx)
}

/// Pure state-machine transition function (`step(&mut WatcherState, WatcherEvent) ->
/// Vec<WatcherEffect>`).
pub(super) fn step(state: &mut WatcherState, event: WatcherEvent) -> Vec<WatcherEffect> {
    if matches!(event, WatcherEvent::Stop) {
        *state = WatcherState::Stopped;
        return vec![WatcherEffect::CancelRetryTimer];
    }
    let prev = std::mem::replace(state, WatcherState::Stopped);
    match (prev, event) {
        (WatcherState::Starting, WatcherEvent::Start { mut desired }) => {
            desired.sort();
            desired.dedup();
            if desired.is_empty() {
                *state = WatcherState::Watching { table: WatchTable::new(Vec::new()) };
                return vec![
                    WatcherEffect::PublishStatus(state.registration_status()),
                    WatcherEffect::CancelRetryTimer,
                ];
            }
            let ctx = ReconcileCtx {
                table: WatchTable::new(desired.clone()),
                origin: ReconcileOrigin::Initial,
                dirty_pending: false,
            };
            start_reconcile(state, ctx, desired, BTreeSet::new())
        }
        (WatcherState::Watching { table }, WatcherEvent::FsEventBatch(batch)) => {
            let class = table.classify_events(&batch);
            if class.probe_dirs.is_empty() {
                *state = WatcherState::Watching { table };
                return class.content_changed.then_some(WatcherEffect::NotifyDirty).into_iter().collect();
            }
            let ctx = ReconcileCtx {
                table,
                origin: ReconcileOrigin::FromWatching,
                dirty_pending: class.content_changed,
            };
            start_reconcile(state, ctx, class.probe_dirs, class.force_recheck)
        }
        (WatcherState::Watching { table }, WatcherEvent::RetryRequested) => {
            let missing = table.missing_dirs();
            if missing.is_empty() {
                *state = WatcherState::Watching { table };
                return Vec::new();
            }
            let ctx = ReconcileCtx {
                table,
                origin: ReconcileOrigin::FromWatching,
                dirty_pending: false,
            };
            start_reconcile(state, ctx, missing, BTreeSet::new())
        }
        (
            WatcherState::Degraded { table, retry_attempt },
            ev @ (WatcherEvent::RetryTimerFired | WatcherEvent::RetryRequested),
        ) => {
            let trigger = match ev {
                WatcherEvent::RetryTimerFired => DegradedTrigger::RetryTimer,
                _ => DegradedTrigger::ExplicitRetry,
            };
            let origin = ReconcileOrigin::FromDegraded { prev_attempt: retry_attempt, trigger };
            let probe_dirs = table.incomplete_dirs();
            let ctx = ReconcileCtx { table, origin, dirty_pending: false };
            if probe_dirs.is_empty() {
                return settle(state, ctx);
            }
            start_reconcile(state, ctx, probe_dirs, BTreeSet::new())
        }
        (WatcherState::Degraded { table, retry_attempt }, WatcherEvent::FsEventBatch(batch)) => {
            let class = table.classify_events(&batch);
            if class.probe_dirs.is_empty() {
                *state = WatcherState::Degraded { table, retry_attempt };
                return class.content_changed.then_some(WatcherEffect::NotifyDirty).into_iter().collect();
            }
            let ctx = ReconcileCtx {
                table,
                origin: ReconcileOrigin::FromDegraded {
                    prev_attempt: retry_attempt,
                    trigger: DegradedTrigger::FsEvent,
                },
                dirty_pending: class.content_changed,
            };
            start_reconcile(state, ctx, class.probe_dirs, class.force_recheck)
        }
        (
            WatcherState::Reconciling { ctx, stage: ReconcileStage::Probes { phase } },
            WatcherEvent::DirsProbed(probes),
        ) => apply_probes(state, ctx, phase, probes),
        (
            WatcherState::Reconciling {
                ctx,
                stage: ReconcileStage::DirectWatches { pending, verification },
            },
            WatcherEvent::DirectWatchesApplied { unwatched, results },
        ) => apply_direct_watches(state, ctx, pending, verification, unwatched, results),
        (
            WatcherState::Reconciling {
                ctx,
                stage: ReconcileStage::ParentWatches { verify_missing_after },
            },
            WatcherEvent::ParentWatchesApplied { unwatched, results },
        ) => apply_parent_watches(state, ctx, verify_missing_after, unwatched, results),
        (other, _) => {
            *state = other;
            Vec::new()
        }
    }
}