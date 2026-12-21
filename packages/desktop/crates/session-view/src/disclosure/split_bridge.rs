//! Safe function-pointer hook table, explicit handshake, and bounded toggle queue for the
//! `#[rune::split("disclosures")]` WebAssembly chunk (`disclosure::{ops, scope, timers, retain}`
//! and `recall::Marks::sticky_header`).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds call `ops`, `scope`, `timers`, `retain`, and `sticky` directly with zero
//! hook indirection. Idle Frame-0 launches (`Disclosures.0.is_empty()` and no mounted sticky
//! disclosure headers) stay completely unloaded.

#![forbid(unsafe_code)]

use std::{any::Any, cell::{Cell, RefCell}, collections::{HashMap, VecDeque, hash_map::Entry}, rc::Rc, sync::OnceLock};
use rune::{El, Tracked, Tx, machine::Effects};
use super::{Disclosure, Disclosures, Effect, Event, ops::{self, GroupTailPlan}, retain, scope::{self, SessionScope}, timers::Timers};
use crate::{TimelineHost, recall::Marks};

/// Maximum disclosure toggle actions buffered while the `disclosures` chunk downloads.
const MAX_PENDING_TOGGLES: usize = 16;

/// Explicit request handshake between `session-view` callers and the host split loader.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Handshake { #[default] Idle, Requested, Claimed }
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum QueueState { #[default] Open, CoolingDown, Stale }
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum StickyDemand { #[default] None, Deferred }

enum PendingToggle {
    ToggleExpanded, SetOpen { open: bool }, FlipFold, PressGroupFold { hint: f32 },
    PressGroupLazy { hint: f32 }, ToggleGroupRows { hint: f32, rows: usize }, CollapseGroup,
    PressFold { row: String, header: String, hint: f32 },
    SetInRow { default_open: bool, row: String, hold: String, hint: f32 },
    CollapseInRow { default_open: bool, row: String, hold: String, hint: f32 },
    Anchor { opening: bool, row: String, grow: bool }, Insert, Remove,
}

#[derive(Default)]
struct PendingQueue { restore: Vec<(String, bool)>, toggles: VecDeque<(Option<String>, String, PendingToggle)>, sticky: StickyDemand }

pub(super) struct RowToggle<'a> { pub default_open: bool, pub row: &'a str, pub hold: &'a str, pub hint: f32 }
pub(super) struct FoldPress<'a> { pub key: &'a str, pub row: &'a str, pub header: &'a str, pub hint: f32 }
pub(super) struct AnchorArgs<'a> { pub opening: bool, pub row: &'a str, pub header: &'a str }

type DiscMap = HashMap<String, Disclosure>;
type StepMapFn = fn(&mut DiscMap, &mut SessionScope, &mut Timers, Option<&str>, &str, Event<'_>) -> Effects<Effect>;
type KeepPredFn = fn(&Disclosures, &dyn Fn(&str) -> bool) -> bool;
type KeepMutFn = fn(&mut Disclosures, &dyn Fn(&str) -> bool) -> bool;
type RetainCleanupFn = fn(&mut SessionScope, &mut Timers, &DiscMap, Option<&str>, &[String], bool);
type AnyOpenShellFn = fn(&SessionScope, &str, &mut dyn FnMut(&str) -> bool) -> bool;
type TailSkipFn = fn(f32, usize, &mut dyn FnMut(usize) -> f32) -> Option<usize>;
type FinishGroupFn = fn(&mut dyn Any, &mut Tx, Option<&str>, &str, f32, Option<(usize, usize)>);
type PartsBoolFn = fn(&SessionScope, &str, &str, &str) -> bool;
type RowToggleFn = fn(&mut dyn Any, &mut Tx, &str, RowToggle<'_>);
type AnchorFn = fn(&mut dyn Any, &mut Tx, AnchorArgs<'_>);

#[derive(Clone, Copy)]
struct DisclosureHooks {
    step_map: StepMapFn, session_stamp: fn(&SessionScope, &str) -> (u64, u64), mutation_rev: fn(&SessionScope) -> u64,
    has_session: fn(&Disclosures, &str) -> bool, forget_session: fn(&mut Disclosures, &str),
    has_prunable: KeepPredFn, retain_sessions: KeepMutFn,
    stamp_parts: fn(&SessionScope, &str, &str, &str) -> u64, any_shutting_parts: PartsBoolFn,
    has_open_prefix_parts: PartsBoolFn, any_open_shell_key: AnyOpenShellFn,
    restore: fn(&mut Disclosures, Vec<(String, bool)>) -> bool, retain_cleanup: RetainCleanupFn,
    clear: fn(&mut SessionScope, &mut Timers), earliest_due: fn(&Timers, &DiscMap) -> Option<f64>,
    sync_wake: fn(&Timers, Option<f64>, Option<f64>, &mut Tx),
    has_prunable_maint: KeepPredFn, prune_maint: KeepMutFn, estimated_bytes: fn(&Disclosures) -> usize,
    toggle_expanded: fn(&mut dyn Any, &str) -> bool, set_open: fn(&mut dyn Any, &str, bool),
    settle_open: fn(&mut dyn Any, &mut Tx, &str), settle_shut: fn(&mut dyn Any, &mut Tx, &str) -> bool,
    sweeps_end: fn(&dyn Any, &str, f32) -> bool, tail_skip_by: TailSkipFn,
    row_key: fn(&str) -> Option<String>, measured_row: fn(&str, &str) -> String,
    set_in_row: RowToggleFn, collapse_in_row: RowToggleFn, anchor: AnchorFn, anchor_grow: AnchorFn,
    flip_fold: fn(&mut dyn Any, &str) -> bool, press_fold: fn(&mut dyn Any, &mut Tx, FoldPress<'_>) -> bool,
    press_group_fold: fn(&mut dyn Any, &mut Tx, &str, f32), plan_group_open: fn(&dyn Any, &str) -> GroupTailPlan,
    finish_group_press: FinishGroupFn, toggle_group_rows: fn(&mut dyn Any, &mut Tx, &str, f32, usize),
    collapse_group: fn(&mut dyn Any, &mut Tx, &str), poll: fn(&mut dyn Any, f64, &mut Tx) -> bool,
    sticky_header: fn(&Marks, &str, f32, El) -> (El, El),
}

static HOOKS: OnceLock<DisclosureHooks> = OnceLock::new();
thread_local! {
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static HANDSHAKE: Cell<Handshake> = const { Cell::new(Handshake::Idle) };
    static QUEUE_STATE: Cell<QueueState> = const { Cell::new(QueueState::Open) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static PENDING: RefCell<PendingQueue> = RefCell::new(PendingQueue::default());
}

fn has_prunable_h(d: &Disclosures, keep: &dyn Fn(&str) -> bool) -> bool { d.2.has_prunable(keep, &d.0, d.3.has_timed()) }
fn retain_sessions_h(d: &mut Disclosures, keep: &dyn Fn(&str) -> bool) -> bool { d.2.retain_sessions_with(keep, &mut d.0, &d.1, &mut d.3) }
fn any_open_shell_h(sc: &SessionScope, sid: &str, pred: &mut dyn FnMut(&str) -> bool) -> bool { sc.index.any_open_shell_key(sid, pred) }
fn retain_cleanup_h(sc: &mut SessionScope, tm: &mut Timers, map: &DiscMap, owner: Option<&str>, removed: &[String], timed: bool) {
    if timed { tm.recompute(map); }
    if !removed.is_empty() { sc.retain_removed(owner, removed); }
}
fn restore_h(d: &mut Disclosures, items: Vec<(String, bool)>) -> bool {
    let mut any = false;
    for (k, open) in items {
        if let Entry::Vacant(v) = d.0.entry(k) {
            let (key, state) = (v.key().clone(), if open { Disclosure::Open } else { Disclosure::Shut });
            d.2.index.set_state(&key, &state); v.insert(state); d.set_fold_mask(&key, !open, false); any = true;
        }
    }
    if any { d.2.note_global(); }
    any
}
macro_rules! ops_mut {
    ($name:ident($($a:ident : $t:ty),*)) => { pub(super) fn $name<S: TimelineHost>(h: &mut dyn Any, $($a: $t),*) { if let Some(s) = h.downcast_mut::<S>() { ops::$name(s, $($a),*); } } };
    ($name:ident($($a:ident : $t:ty),*) -> bool) => { pub(super) fn $name<S: TimelineHost>(h: &mut dyn Any, $($a: $t),*) -> bool { h.downcast_mut::<S>().is_some_and(|s| ops::$name(s, $($a),*)) } };
}
mod h_ops {
    use super::{AnchorArgs, Any, FoldPress, GroupTailPlan, RowToggle, TimelineHost, Tx, ops};
    ops_mut!(toggle_expanded(k: &str) -> bool); ops_mut!(set_open(k: &str, o: bool));
    ops_mut!(settle_open(tx: &mut Tx, k: &str)); ops_mut!(settle_shut(tx: &mut Tx, k: &str) -> bool);
    ops_mut!(flip_fold(k: &str) -> bool); ops_mut!(press_group_fold(tx: &mut Tx, k: &str, hint: f32));
    ops_mut!(finish_group_press(tx: &mut Tx, sid: Option<&str>, k: &str, hint: f32, range: Option<(usize, usize)>));
    ops_mut!(toggle_group_rows(tx: &mut Tx, k: &str, hint: f32, rows: usize));
    ops_mut!(collapse_group(tx: &mut Tx, k: &str)); ops_mut!(poll(now: f64, tx: &mut Tx) -> bool);
    pub(super) fn sweeps_end<S: TimelineHost>(h: &dyn Any, r: &str, hint: f32) -> bool { h.downcast_ref::<S>().is_some_and(|s| ops::sweeps_end(s, r, hint)) }
    pub(super) fn plan_group_open<S: TimelineHost>(h: &dyn Any, k: &str) -> GroupTailPlan { h.downcast_ref::<S>().map_or(GroupTailPlan::Fold, |s| ops::plan_group_open(s, k)) }
    pub(super) fn set_in_row<S: TimelineHost>(h: &mut dyn Any, tx: &mut Tx, k: &str, a: RowToggle<'_>) { if let Some(s) = h.downcast_mut::<S>() { ops::set_in_row(s, tx, k, a.default_open, a.row, a.hold, a.hint); } }
    pub(super) fn collapse_in_row<S: TimelineHost>(h: &mut dyn Any, tx: &mut Tx, k: &str, a: RowToggle<'_>) { if let Some(s) = h.downcast_mut::<S>() { ops::collapse_in_row(s, tx, k, a.default_open, a.row, a.hold, a.hint); } }
    pub(super) fn anchor<S: TimelineHost>(h: &mut dyn Any, tx: &mut Tx, a: AnchorArgs<'_>) { if let Some(s) = h.downcast_mut::<S>() { ops::anchor(s, tx, a.opening, a.row, a.header); } }
    pub(super) fn anchor_grow<S: TimelineHost>(h: &mut dyn Any, tx: &mut Tx, a: AnchorArgs<'_>) { if let Some(s) = h.downcast_mut::<S>() { ops::anchor_grow(s, tx, a.opening, a.row, a.header); } }
    pub(super) fn press_fold<S: TimelineHost>(h: &mut dyn Any, tx: &mut Tx, a: FoldPress<'_>) -> bool { h.downcast_mut::<S>().is_some_and(|s| ops::press_fold(s, tx, a.key, a.row, a.header, a.hint)) }
}

/// Returns `true` once the `disclosures` hook table is installed.
#[inline] pub fn is_ready() -> bool { HOOKS.get().is_some() }
/// Registers the host callback notified when an unloaded caller requests `disclosures`.
pub fn register_wake(wake: fn()) { if !is_ready() && QUEUE_STATE.get() != QueueState::Stale { HOST_WAKE.set(Some(wake)); } }
/// Returns `true` when an unclaimed chunk load request is waiting for the host loader.
#[inline] pub fn has_request() -> bool { HANDSHAKE.get() == Handshake::Requested }
/// Claims a pending load request (`Requested -> Claimed`), returning `true` if one was queued.
#[inline] pub fn take_request() -> bool { if HANDSHAKE.get() != Handshake::Requested { return false; } HANDSHAKE.set(Handshake::Claimed); true }
/// Enters exhaustion cooldown: suppresses wakes and drops queued toggles so stale presses never fire later.
pub fn mark_cooling_down() { if QUEUE_STATE.get() != QueueState::Stale { QUEUE_STATE.set(QueueState::CoolingDown); HANDSHAKE.set(Handshake::Claimed); clear_pending(); } }
/// Re-opens the handshake after cooldown elapses so fresh demand starts a new retry cycle.
pub fn mark_ready_for_demand() { if QUEUE_STATE.get() == QueueState::CoolingDown { QUEUE_STATE.set(QueueState::Open); HANDSHAKE.set(Handshake::Idle); } }
/// Permanently settles the bridge after `SplitError::Stale`, dropping buffered actions and wakers.
pub fn mark_stale() { QUEUE_STATE.set(QueueState::Stale); HANDSHAKE.set(Handshake::Claimed); HOST_WAKE.set(None); PENDING.with(|c| *c.borrow_mut() = PendingQueue::default()); }

/// Installs the live `DisclosureHooks` table for host `S` (idempotent). Called solely inside `#[rune::split("disclosures")]`.
#[inline(never)]
pub fn install_hooks<S: TimelineHost>() {
    let _installed = HOOKS.get_or_init(|| DisclosureHooks {
        step_map: scope::step_map, session_stamp: SessionScope::stamp, mutation_rev: SessionScope::mutation_rev,
        has_session: |d, sid| d.2.has_session(sid, &d.0, d.3.has_timed()),
        forget_session: |d, sid| d.2.forget_session(sid, &mut d.0, &d.1, &mut d.3),
        has_prunable: has_prunable_h, retain_sessions: retain_sessions_h,
        stamp_parts: |sc, a, b, c| sc.index.stamp_parts(a, b, c),
        any_shutting_parts: |sc, a, b, c| sc.index.any_shutting_parts(a, b, c),
        has_open_prefix_parts: |sc, a, b, c| sc.index.has_open_prefix_parts(a, b, c),
        any_open_shell_key: any_open_shell_h, restore: restore_h, retain_cleanup: retain_cleanup_h,
        clear: |sc, tm| { sc.clear(); tm.clear(); }, earliest_due: Timers::earliest_due, sync_wake: Timers::sync_wake,
        has_prunable_maint: retain::has_prunable_maintenance, prune_maint: retain::prune_maintenance,
        estimated_bytes: retain::estimated_bytes, toggle_expanded: h_ops::toggle_expanded::<S>,
        set_open: h_ops::set_open::<S>, settle_open: h_ops::settle_open::<S>, settle_shut: h_ops::settle_shut::<S>,
        sweeps_end: h_ops::sweeps_end::<S>, tail_skip_by: ops::tail_skip_by, row_key: ops::row_key,
        measured_row: ops::measured_row, set_in_row: h_ops::set_in_row::<S>, collapse_in_row: h_ops::collapse_in_row::<S>,
        anchor: h_ops::anchor::<S>, anchor_grow: h_ops::anchor_grow::<S>, flip_fold: h_ops::flip_fold::<S>,
        press_fold: h_ops::press_fold::<S>, press_group_fold: h_ops::press_group_fold::<S>,
        plan_group_open: h_ops::plan_group_open::<S>, finish_group_press: h_ops::finish_group_press::<S>,
        toggle_group_rows: h_ops::toggle_group_rows::<S>, collapse_group: h_ops::collapse_group::<S>,
        poll: h_ops::poll::<S>, sticky_header: Marks::sticky_header,
    });
    HANDSHAKE.set(Handshake::Claimed); QUEUE_STATE.set(QueueState::Open); HOST_WAKE.set(None);
    MEMO_GEN.with(|c| c.set(c.get().wrapping_add(1))); READY_GEN.with(Tracked::touch);
}

/// Replays buffered restores and toggles in FIFO order after `install_hooks::<S>()`. Returns `(mutated, deferred_sticky)`.
#[inline(never)]
pub fn replay_pending<S: TimelineHost>(s: &mut S, tx: &mut Tx) -> (bool, bool) {
    let queued = PENDING.with(RefCell::take);
    let mut mutated = !queued.restore.is_empty() && restore_h(s.expanded_mut(), queued.restore);
    for (owner, key, action) in queued.toggles {
        if !matches!(action, PendingToggle::Insert | PendingToggle::Remove) && owner.is_some() && owner.as_deref() != s.active_session_id() { continue; }
        mutated |= match action {
            PendingToggle::Insert => { let _ins = s.expanded_mut().insert_for(owner.as_deref(), key); true }
            PendingToggle::Remove => s.expanded_mut().remove_for(owner.as_deref(), &key),
            PendingToggle::ToggleExpanded => { let _open = ops::toggle_expanded(s, &key); true }
            PendingToggle::SetOpen { open } => { ops::set_open(s, &key, open); true }
            PendingToggle::FlipFold => { let _open = ops::flip_fold(s, &key); true }
            PendingToggle::PressFold { row, header, hint } => { let _open = ops::press_fold(s, tx, &key, &row, &header, hint); true }
            PendingToggle::PressGroupFold { hint } => { ops::press_group_fold(s, tx, &key, hint); true }
            PendingToggle::PressGroupLazy { hint } => { if hint == 0.0 && let Some(sid) = owner.as_deref() { crate::turns::press_group(s, tx, sid, &key); } else { ops::press_group_fold(s, tx, &key, hint); } true }
            PendingToggle::ToggleGroupRows { hint, rows } => { ops::toggle_group_rows(s, tx, &key, hint, rows); true }
            PendingToggle::CollapseGroup => { ops::collapse_group(s, tx, &key); true }
            PendingToggle::SetInRow { default_open, row, hold, hint } => { ops::set_in_row(s, tx, &key, default_open, &row, &hold, hint); true }
            PendingToggle::CollapseInRow { default_open, row, hold, hint } => { ops::collapse_in_row(s, tx, &key, default_open, &row, &hold, hint); true }
            PendingToggle::Anchor { opening, row, grow } => { if grow { ops::anchor_grow(s, tx, opening, &row, &key); } else { ops::anchor(s, tx, opening, &row, &key); } true }
        };
    }
    if mutated { let _polled = ops::poll(s, s.clock(), tx); }
    (mutated, queued.sticky == StickyDemand::Deferred)
}

fn clear_pending() { PENDING.with(|c| { let mut q = c.borrow_mut(); q.restore.clear(); q.toggles.clear(); }); }
fn request_load() { if !is_ready() && QUEUE_STATE.get() == QueueState::Open && HANDSHAKE.get() == Handshake::Idle { HANDSHAKE.set(Handshake::Requested); if let Some(wake) = HOST_WAKE.get() { wake(); } } }
fn projected_open(q: &PendingQueue, key: &str, base: bool) -> bool {
    let seeded = q.restore.iter().find(|(k, _)| k == key).map_or(base, |(_, open)| *open);
    q.toggles.iter().filter(|(_, k, _)| k == key).fold(seeded, |open, (_, _, act)| match act {
        PendingToggle::ToggleExpanded | PendingToggle::FlipFold | PendingToggle::PressFold { .. } | PendingToggle::PressGroupFold { .. }
        | PendingToggle::PressGroupLazy { .. } | PendingToggle::ToggleGroupRows { .. } | PendingToggle::SetInRow { .. } => !open,
        PendingToggle::SetOpen { open: next } => *next, PendingToggle::Insert => true, PendingToggle::Anchor { .. } => open,
        PendingToggle::CollapseGroup | PendingToggle::CollapseInRow { .. } | PendingToggle::Remove => false,
    })
}
fn push_toggle(q: &mut PendingQueue, owner: Option<&str>, key: &str, action: PendingToggle) {
    if q.toggles.len() >= MAX_PENDING_TOGGLES { let _evicted = q.toggles.pop_front(); }
    q.toggles.push_back((owner.map(str::to_owned), key.to_owned(), action));
}
fn enqueue(owner: Option<&str>, key: &str, action: PendingToggle) {
    if QUEUE_STATE.get() == QueueState::Open { PENDING.with(|c| push_toggle(&mut c.borrow_mut(), owner, key, action)); request_load(); }
}
fn enqueue_flip(owner: Option<&str>, key: &str, action: PendingToggle, base: bool) -> bool {
    if QUEUE_STATE.get() != QueueState::Open { return base; }
    let next = PENDING.with(|c| { let mut q = c.borrow_mut(); let n = !projected_open(&q, key, base); push_toggle(&mut q, owner, key, action); n });
    request_load(); next
}
fn enqueue_collapse(owner: Option<&str>, key: &str, action: PendingToggle, base: bool) {
    if QUEUE_STATE.get() == QueueState::Open && PENDING.with(|c| { let mut q = c.borrow_mut(); projected_open(&q, key, base) && { push_toggle(&mut q, owner, key, action); true } }) { request_load(); }
}
fn enqueue_remove(owner: Option<&str>, key: &str, base: bool) -> bool {
    if QUEUE_STATE.get() != QueueState::Open { return false; }
    let res = PENDING.with(|c| {
        let mut q = c.borrow_mut();
        if !base && !q.restore.iter().any(|(k, _)| k == key) && !q.toggles.iter().any(|(_, k, a)| !matches!(a, PendingToggle::Anchor { .. }) && k == key) { return None; }
        let was = projected_open(&q, key, base); push_toggle(&mut q, owner, key, PendingToggle::Remove); Some(was)
    });
    res.is_some_and(|was| { request_load(); was })
}
fn row_key_inline(key: &str) -> Option<String> {
    let fit = |head: &str, next: &str| key.strip_prefix(head).map(|rest| format!("{next}{rest}"));
    fit("r-", "th-").or_else(|| fit("question-", "q-")).or_else(|| fit("tool:", "p-")).or_else(|| fit("ev-", "n-"))
}

#[inline] pub(super) fn session_stamp(sc: &SessionScope, sid: &str) -> (u64, u64) { HOOKS.get().map_or((0, 0), |h| (h.session_stamp)(sc, sid)) }
#[inline] pub(super) fn mutation_rev(sc: &SessionScope) -> u64 { HOOKS.get().map_or(0, |h| (h.mutation_rev)(sc)) }
#[inline] pub(super) fn has_session(d: &Disclosures, sid: &str) -> bool { HOOKS.get().is_some_and(|h| (h.has_session)(d, sid)) }
pub(super) fn forget_session(d: &mut Disclosures, sid: &str) { if let Some(h) = HOOKS.get() { (h.forget_session)(d, sid); } else { PENDING.with(|c| c.borrow_mut().toggles.retain(|(o, _, _)| o.as_deref() != Some(sid))); } }
#[inline] pub(super) fn has_prunable(d: &Disclosures, keep: &dyn Fn(&str) -> bool) -> bool { HOOKS.get().is_some_and(|h| (h.has_prunable)(d, keep)) }
pub(super) fn retain_sessions(d: &mut Disclosures, keep: &dyn Fn(&str) -> bool) { if let Some(h) = HOOKS.get() { let _changed = (h.retain_sessions)(d, keep); } else { PENDING.with(|c| c.borrow_mut().toggles.retain(|(o, _, _)| o.as_deref().is_none_or(keep))); } }
#[inline] pub(super) fn has_prunable_maint(d: &Disclosures, keep: &dyn Fn(&str) -> bool) -> bool { HOOKS.get().is_some_and(|h| (h.has_prunable_maint)(d, keep)) }
#[inline] pub(super) fn prune_maint(d: &mut Disclosures, keep: &dyn Fn(&str) -> bool) -> bool { HOOKS.get().is_some_and(|h| (h.prune_maint)(d, keep)) }
#[inline] pub(super) fn estimated_bytes(d: &Disclosures) -> usize { HOOKS.get().map_or_else(|| d.1.try_lock().map_or(0, |s| s.estimated_bytes()), |h| (h.estimated_bytes)(d)) }
pub(super) fn step_for(d: &mut Disclosures, owner: Option<&str>, key: &str, event: Event<'_>) -> Effects<Effect> {
    if let Some(h) = HOOKS.get() { return (h.step_map)(&mut d.0, &mut d.2, &mut d.3, owner, key, event); }
    match event {
        Event::Open | Event::OpenFold { .. } | Event::OpenTail { .. } => enqueue(owner, key, PendingToggle::Insert),
        Event::Shut { default_open: true } | Event::Fold { default_open: true, .. } => enqueue(owner, key, PendingToggle::SetOpen { open: false }),
        Event::Shut { default_open: false } | Event::Fold { default_open: false, .. } | Event::Forget => { let _was = enqueue_remove(owner, key, d.contains(key)); }
        Event::SettleOpen | Event::Tick { .. } => {}
    }
    Effects::none()
}
#[inline] pub(super) fn stamp_parts(sc: &SessionScope, a: &str, b: &str, c: &str) -> u64 { HOOKS.get().map_or(0, |h| (h.stamp_parts)(sc, a, b, c)) }
#[inline] pub(super) fn any_shutting_parts(sc: &SessionScope, a: &str, b: &str, c: &str) -> bool { HOOKS.get().is_some_and(|h| (h.any_shutting_parts)(sc, a, b, c)) }
#[inline] pub(super) fn has_open_prefix_parts(sc: &SessionScope, a: &str, b: &str, c: &str) -> bool { HOOKS.get().is_some_and(|h| (h.has_open_prefix_parts)(sc, a, b, c)) }
#[inline] pub(super) fn any_open_shell_key(sc: &SessionScope, sid: &str, pred: &mut dyn FnMut(&str) -> bool) -> bool { HOOKS.get().is_some_and(|h| (h.any_open_shell_key)(sc, sid, pred)) }
pub(super) fn insert_for(d: &mut Disclosures, owner: Option<&str>, key: &str) -> bool {
    if let Some(h) = HOOKS.get() { let was = d.contains(key); let _fx = (h.step_map)(&mut d.0, &mut d.2, &mut d.3, owner, key, Event::Open); d.set_fold_mask(key, false, false); return !was; }
    QUEUE_STATE.get() == QueueState::Open && enqueue_flip(owner, key, PendingToggle::Insert, d.contains(key))
}
pub(super) fn remove_for(d: &mut Disclosures, owner: Option<&str>, key: &str) -> bool {
    if let Some(h) = HOOKS.get() { let was = d.contains(key); let _fx = (h.step_map)(&mut d.0, &mut d.2, &mut d.3, owner, key, Event::Forget); d.set_fold_mask(key, true, false); return was; }
    enqueue_remove(owner, key, d.contains(key))
}
pub(super) fn restore(d: &mut Disclosures, items: Vec<(String, bool)>) {
    if let Some(h) = HOOKS.get() { let _any = (h.restore)(d, items); } else if QUEUE_STATE.get() == QueueState::Open { PENDING.with(|c| c.borrow_mut().restore.extend(items)); request_load(); }
}
pub(super) fn retain_pending(keep: &mut dyn FnMut(&String) -> bool) {
    if is_ready() { return; }
    PENDING.with(|c| {
        let mut q = c.borrow_mut();
        if q.restore.is_empty() && q.toggles.is_empty() { return; }
        q.restore.retain(|(k, _)| keep(k));
        q.toggles.retain(|(_, k, act)| matches!(act, PendingToggle::Anchor { .. }) || keep(k));
        if q.restore.is_empty() && q.toggles.iter().all(|(_, _, act)| matches!(act, PendingToggle::Anchor { .. })) { q.toggles.clear(); }
    });
}
pub(super) fn retain_cleanup(d: &mut Disclosures, owner: Option<&str>, removed: &[String], timed: bool) { if let Some(h) = HOOKS.get() { (h.retain_cleanup)(&mut d.2, &mut d.3, &d.0, owner, removed, timed); } }
pub(super) fn clear(sc: &mut SessionScope, tm: &mut Timers) { if let Some(h) = HOOKS.get() { (h.clear)(sc, tm); } else { clear_pending(); } }
#[inline] pub(super) fn earliest_due(tm: &Timers, map: &DiscMap) -> Option<f64> { HOOKS.get().and_then(|h| (h.earliest_due)(tm, map)) }
#[inline] pub(super) fn sync_wake(tm: &Timers, now: Option<f64>, due: Option<f64>, tx: &mut Tx) { if let Some(h) = HOOKS.get() { (h.sync_wake)(tm, now, due, tx); } }
pub(super) fn toggle_expanded<S: TimelineHost>(s: &mut S, k: &str) -> bool { if let Some(h) = HOOKS.get() { return (h.toggle_expanded)(s, k); } enqueue_flip(s.active_session_id(), k, PendingToggle::ToggleExpanded, s.expanded().contains(k)) }
pub(super) fn set_open<S: TimelineHost>(s: &mut S, k: &str, open: bool) { if let Some(h) = HOOKS.get() { (h.set_open)(s, k, open); } else { enqueue(s.active_session_id(), k, PendingToggle::SetOpen { open }); } }
#[inline] pub(super) fn settle_open<S: TimelineHost>(s: &mut S, tx: &mut Tx, k: &str) { if let Some(h) = HOOKS.get() { (h.settle_open)(s, tx, k); } }
#[inline] pub(super) fn settle_shut<S: TimelineHost>(s: &mut S, tx: &mut Tx, k: &str) -> bool { HOOKS.get().is_some_and(|h| (h.settle_shut)(s, tx, k)) }
#[inline] pub(super) fn sweeps_end<S: TimelineHost>(s: &S, r: &str, hint: f32) -> bool { HOOKS.get().is_some_and(|h| (h.sweeps_end)(s, r, hint)) }
#[inline] pub(super) fn tail_skip_by(vh: f32, rows: usize, row_h: &mut dyn FnMut(usize) -> f32) -> Option<usize> { HOOKS.get().and_then(|h| (h.tail_skip_by)(vh, rows, row_h)) }
pub(super) fn row_key(k: &str) -> Option<String> { HOOKS.get().map_or_else(|| row_key_inline(k), |h| (h.row_key)(k)) }
pub(super) fn measured_row(k: &str, hold: &str) -> String { HOOKS.get().map_or_else(|| row_key_inline(k).unwrap_or_else(|| hold.to_owned()), |h| (h.measured_row)(k, hold)) }
pub(super) fn set_in_row<S: TimelineHost>(s: &mut S, tx: &mut Tx, k: &str, a: RowToggle<'_>) { if let Some(h) = HOOKS.get() { (h.set_in_row)(s, tx, k, a); } else { enqueue(s.active_session_id(), k, PendingToggle::SetInRow { default_open: a.default_open, row: a.row.to_owned(), hold: a.hold.to_owned(), hint: a.hint }); } }
pub(super) fn collapse_in_row<S: TimelineHost>(s: &mut S, tx: &mut Tx, k: &str, a: RowToggle<'_>) { if let Some(h) = HOOKS.get() { (h.collapse_in_row)(s, tx, k, a); } else { enqueue_collapse(s.active_session_id(), k, PendingToggle::CollapseInRow { default_open: a.default_open, row: a.row.to_owned(), hold: a.hold.to_owned(), hint: a.hint }, s.expanded().0.get(k).map_or(a.default_open, Disclosure::open)); } }
pub(super) fn anchor<S: TimelineHost>(s: &mut S, tx: &mut Tx, a: AnchorArgs<'_>, grow: bool) { if let Some(h) = HOOKS.get() { if grow { (h.anchor_grow)(s, tx, a); } else { (h.anchor)(s, tx, a); } } else { enqueue(s.active_session_id(), a.header, PendingToggle::Anchor { opening: a.opening, row: a.row.to_owned(), grow }); } }
pub(super) fn flip_fold<S: TimelineHost>(s: &mut S, k: &str) -> bool { if let Some(h) = HOOKS.get() { return (h.flip_fold)(s, k); } enqueue_flip(s.active_session_id(), k, PendingToggle::FlipFold, s.expanded().contains(k)) }
pub(super) fn press_fold<S: TimelineHost>(s: &mut S, tx: &mut Tx, a: FoldPress<'_>) -> bool { if let Some(h) = HOOKS.get() { return (h.press_fold)(s, tx, a); } enqueue_flip(s.active_session_id(), a.key, PendingToggle::PressFold { row: a.row.to_owned(), header: a.header.to_owned(), hint: a.hint }, s.expanded().contains(a.key)) }
pub(super) fn press_group_fold<S: TimelineHost>(s: &mut S, tx: &mut Tx, k: &str, hint: f32) { if let Some(h) = HOOKS.get() { (h.press_group_fold)(s, tx, k, hint); } else { enqueue(s.active_session_id(), k, PendingToggle::PressGroupFold { hint }); } }
pub(super) fn plan_group_open<S: TimelineHost>(s: &S, sid: Option<&str>, k: &str, hint: f32) -> Option<GroupTailPlan> { if let Some(h) = HOOKS.get() { return Some((h.plan_group_open)(s, k)); } enqueue(sid.or_else(|| s.active_session_id()), k, PendingToggle::PressGroupLazy { hint }); None }
#[inline] pub(super) fn finish_group_press<S: TimelineHost>(s: &mut S, tx: &mut Tx, sid: Option<&str>, k: &str, hint: f32, range: Option<(usize, usize)>) { if let Some(h) = HOOKS.get() { (h.finish_group_press)(s, tx, sid, k, hint, range); } }
pub(super) fn toggle_group_rows<S: TimelineHost>(s: &mut S, tx: &mut Tx, k: &str, hint: f32, rows: usize) { if let Some(h) = HOOKS.get() { (h.toggle_group_rows)(s, tx, k, hint, rows); } else { enqueue(s.active_session_id(), k, PendingToggle::ToggleGroupRows { hint, rows }); } }
pub(super) fn collapse_group<S: TimelineHost>(s: &mut S, tx: &mut Tx, k: &str) { if let Some(h) = HOOKS.get() { (h.collapse_group)(s, tx, k); } else { enqueue_collapse(s.active_session_id(), k, PendingToggle::CollapseGroup, s.expanded().contains(k)); } }
#[inline] pub(super) fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool { HOOKS.get().is_some_and(|h| (h.poll)(s, now, tx)) }
pub(crate) fn sticky_header(marks: &Marks, header_key: &str, inset: f32, header: El) -> (Option<El>, El) {
    if let Some(h) = HOOKS.get() { let (anc, tracked) = (h.sticky_header)(marks, header_key, inset, header); return (Some(anc), tracked); }
    if QUEUE_STATE.get() != QueueState::Stale {
        PENDING.with(|c| c.borrow_mut().sticky = StickyDemand::Deferred);
        READY_GEN.with(|c| Tracked::token(c).record()); MEMO_GEN.with(rune::memo::track_generation); request_load();
    }
    (None, header)
}
