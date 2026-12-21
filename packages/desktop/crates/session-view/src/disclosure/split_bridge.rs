//! Safe function-pointer hook table and explicit handshake for the `#[rune::split("disclosures")]`
//! WebAssembly chunk (`disclosure::{ops, scope, timers, retain}` and `recall::Marks::sticky_header`).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds call `ops`, `scope`, `timers`, `retain`, and `sticky` directly with zero
//! hook indirection. Idle Frame-0 launches (`Disclosures.0.is_empty()` and no mounted sticky
//! disclosure headers) stay unloaded. `Disclosures::restore` always applies eagerly into
//! `Disclosures.0` so persisted state is never lost on save or load failure. While the chunk is
//! unloaded (including during download, backoff, exhaustion cooldown, or terminal
//! `SplitError::Stale`), interactive presses apply immediately without animation (`Open` /
//! `Shut` / `Forget` + `tx.instant()` + scroll anchoring) so core timeline interactions never hang
//! or drop, while requesting the chunk for subsequent animated folds and sticky-header tracking.

#![forbid(unsafe_code)]

use std::{any::Any, cell::Cell, collections::HashMap, rc::Rc, sync::OnceLock};

use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Tracked, Tx, machine::Effects};

use super::ops::{self, GroupTailPlan};
use super::scope::{self, SessionScope};
use super::timers::Timers;
use super::{Disclosure, Disclosures, Effect, Event, retain};
use crate::{TimelineHost, recall::Marks};

/// Explicit request handshake between `session-view` callers and the host split loader.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Handshake { #[default] Idle, Requested, Claimed }
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum LoadGate { #[default] Open, CoolingDown, Stale }
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum StickyDemand { #[default] None, Deferred }

/// Packed arguments keeping hook and bridge function arity `<= 7`.
pub(super) struct RowToggle<'a> { pub default_open: bool, pub row: &'a str, pub hold: &'a str, pub hint: f32 }
pub(super) struct FoldPress<'a> { pub key: &'a str, pub row: &'a str, pub header: &'a str, pub hint: f32 }
pub(super) struct AnchorArgs<'a> { pub opening: bool, pub row: &'a str, pub header: &'a str }

type DiscMap = HashMap<String, Disclosure>;
type StepMapFn = fn(&mut DiscMap, &mut SessionScope, &mut Timers, Option<&str>, &str, Event<'_>) -> Effects<Effect>;
type KeepPredFn = fn(&Disclosures, &dyn Fn(&str) -> bool) -> bool;
type KeepMutFn = fn(&mut Disclosures, &dyn Fn(&str) -> bool) -> bool;
type RetainCleanupFn = fn(&mut SessionScope, &mut Timers, &DiscMap, Option<&str>, &[String], bool);
type TailSkipFn = fn(f32, usize, &mut dyn FnMut(usize) -> f32) -> Option<usize>;
type FinishGroupFn = fn(&mut dyn Any, &mut Tx, Option<&str>, &str, f32, Option<(usize, usize)>);
type RowToggleFn = fn(&mut dyn Any, &mut Tx, &str, RowToggle<'_>);
type AnchorFn = fn(&mut dyn Any, &mut Tx, AnchorArgs<'_>);

#[derive(Clone, Copy)]
struct DisclosureHooks {
    step_map: StepMapFn, has_session: fn(&Disclosures, &str) -> bool, forget_session: fn(&mut Disclosures, &str),
    has_prunable: KeepPredFn, retain_sessions: KeepMutFn, any_shutting_parts: fn(&SessionScope, &str, &str, &str) -> bool,
    retain_cleanup: RetainCleanupFn, earliest_due: fn(&Timers, &DiscMap) -> Option<f64>,
    sync_wake: fn(&Timers, Option<f64>, Option<f64>, &mut Tx), clear_timers: fn(&mut Timers),
    has_prunable_maint: KeepPredFn, prune_maint: KeepMutFn, estimated_bytes: fn(&Disclosures) -> usize,
    toggle_expanded: fn(&mut dyn Any, &str) -> bool, set_open: fn(&mut dyn Any, &str, bool),
    settle_open: fn(&mut dyn Any, &mut Tx, &str), settle_shut: fn(&mut dyn Any, &mut Tx, &str) -> bool,
    sweeps_end: fn(&dyn Any, &str, f32) -> bool, tail_skip_by: TailSkipFn,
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
    static LOAD_GATE: Cell<LoadGate> = const { Cell::new(LoadGate::Open) };
    static STICKY: Cell<StickyDemand> = const { Cell::new(StickyDemand::None) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
}

fn has_prunable_h(d: &Disclosures, keep: &dyn Fn(&str) -> bool) -> bool { d.2.has_prunable(keep, &d.0, d.3.has_timed()) }
fn retain_sessions_h(d: &mut Disclosures, keep: &dyn Fn(&str) -> bool) -> bool { d.2.retain_sessions_with(keep, &mut d.0, &d.1, &mut d.3) }
fn retain_cleanup_h(sc: &mut SessionScope, tm: &mut Timers, map: &DiscMap, owner: Option<&str>, removed: &[String], timed: bool) {
    if timed { tm.recompute(map); }
    if !removed.is_empty() { sc.retain_removed(owner, removed); }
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
pub fn register_wake(wake: fn()) { if !is_ready() && LOAD_GATE.get() != LoadGate::Stale { HOST_WAKE.set(Some(wake)); } }
/// Returns `true` when an unclaimed chunk load request is waiting for the host loader.
#[inline] pub fn has_request() -> bool { HANDSHAKE.get() == Handshake::Requested }
/// Claims a pending load request (`Requested -> Claimed`), returning `true` if one was queued.
#[inline] pub fn take_request() -> bool { if HANDSHAKE.get() != Handshake::Requested { return false; } HANDSHAKE.set(Handshake::Claimed); true }
/// Enters exhaustion cooldown, suppressing chunk-load wakes while keeping immediate non-animated toggles live.
pub fn mark_cooling_down() { if LOAD_GATE.get() != LoadGate::Stale { LOAD_GATE.set(LoadGate::CoolingDown); HANDSHAKE.set(Handshake::Claimed); } }
/// Re-opens the handshake after cooldown elapses so fresh demand starts a new retry cycle.
pub fn mark_ready_for_demand() { if LOAD_GATE.get() == LoadGate::CoolingDown { LOAD_GATE.set(LoadGate::Open); HANDSHAKE.set(Handshake::Idle); } }
/// Permanently settles the bridge after `SplitError::Stale` while keeping immediate non-animated toggles live.
pub fn mark_stale() { LOAD_GATE.set(LoadGate::Stale); HANDSHAKE.set(Handshake::Claimed); STICKY.set(StickyDemand::None); HOST_WAKE.set(None); }

/// Installs the live `DisclosureHooks` table for host `S` (idempotent). Returns `true` if any sticky
/// header mounted while unloaded and needs a rebuild to attach its anchor.
#[inline(never)]
pub fn install_hooks<S: TimelineHost>() -> bool {
    let _installed = HOOKS.get_or_init(|| DisclosureHooks {
        step_map: scope::step_map,
        has_session: |d, sid| d.2.has_session(sid, &d.0, d.3.has_timed()),
        forget_session: |d, sid| d.2.forget_session(sid, &mut d.0, &d.1, &mut d.3),
        has_prunable: has_prunable_h, retain_sessions: retain_sessions_h,
        any_shutting_parts: |sc, a, b, c| sc.index.any_shutting_parts(a, b, c),
        retain_cleanup: retain_cleanup_h, earliest_due: Timers::earliest_due, sync_wake: Timers::sync_wake,
        clear_timers: Timers::clear, has_prunable_maint: retain::has_prunable_maintenance,
        prune_maint: retain::prune_maintenance, estimated_bytes: retain::estimated_bytes,
        toggle_expanded: h_ops::toggle_expanded::<S>, set_open: h_ops::set_open::<S>,
        settle_open: h_ops::settle_open::<S>, settle_shut: h_ops::settle_shut::<S>,
        sweeps_end: h_ops::sweeps_end::<S>, tail_skip_by: ops::tail_skip_by,
        set_in_row: h_ops::set_in_row::<S>, collapse_in_row: h_ops::collapse_in_row::<S>,
        anchor: h_ops::anchor::<S>, anchor_grow: h_ops::anchor_grow::<S>, flip_fold: h_ops::flip_fold::<S>,
        press_fold: h_ops::press_fold::<S>, press_group_fold: h_ops::press_group_fold::<S>,
        plan_group_open: h_ops::plan_group_open::<S>, finish_group_press: h_ops::finish_group_press::<S>,
        toggle_group_rows: h_ops::toggle_group_rows::<S>, collapse_group: h_ops::collapse_group::<S>,
        poll: h_ops::poll::<S>, sticky_header: Marks::sticky_header,
    });
    HANDSHAKE.set(Handshake::Claimed); LOAD_GATE.set(LoadGate::Open); HOST_WAKE.set(None);
    MEMO_GEN.with(|c| c.set(c.get().wrapping_add(1))); READY_GEN.with(Tracked::touch);
    STICKY.replace(StickyDemand::None) == StickyDemand::Deferred
}

fn request_load() {
    if is_ready() || LOAD_GATE.get() != LoadGate::Open || HANDSHAKE.get() != Handshake::Idle { return; }
    HANDSHAKE.set(Handshake::Requested);
    if let Some(wake) = HOST_WAKE.get() { wake(); }
}

fn apply_immediate(d: &mut Disclosures, key: &str, open: bool, default_open: bool) {
    if open || default_open {
        let state = if open { Disclosure::Open } else { Disclosure::Shut };
        d.2.index.set_state(key, &state);
        d.0.insert(key.to_owned(), state);
        d.2.note_global();
    } else if d.0.remove(key).is_some() {
        d.2.index.remove(key);
        d.2.note_global();
    }
}

fn anchor_immediate<S: TimelineHost>(s: &mut S, tx: &mut Tx, opening: bool, row: &str, header: &str, grow: bool) {
    let id = s.active_session_id().map(str::to_owned);
    if id.as_deref().is_some_and(|sid| s.ends().at_end(sid)) {
        if grow && opening { tx.keep_on_screen(row.to_owned()); }
        return;
    }
    ops::step_follow_disclosure(s.ends_mut(), tx, id.as_deref(), opening, row, header);
}

fn press_immediate<S: TimelineHost>(s: &mut S, tx: &mut Tx, key: &str, open: bool, default_open: bool, target: (&str, &str)) {
    tx.instant();
    apply_immediate(s.expanded_mut(), key, open, default_open);
    s.expanded().set_fold_mask(key, !open, false);
    anchor_immediate(s, tx, open, target.0, target.1, false);
    request_load();
}

#[inline] pub(super) fn has_session(d: &Disclosures, sid: &str) -> bool { HOOKS.get().is_some_and(|h| (h.has_session)(d, sid)) }
#[inline] pub(super) fn forget_session(d: &mut Disclosures, sid: &str) { if let Some(h) = HOOKS.get() { (h.forget_session)(d, sid); } }
#[inline] pub(super) fn has_prunable(d: &Disclosures, keep: &dyn Fn(&str) -> bool) -> bool { HOOKS.get().is_some_and(|h| (h.has_prunable)(d, keep)) }
#[inline] pub(super) fn retain_sessions(d: &mut Disclosures, keep: &dyn Fn(&str) -> bool) { if let Some(h) = HOOKS.get() { let _changed = (h.retain_sessions)(d, keep); } }
#[inline] pub(super) fn has_prunable_maint(d: &Disclosures, keep: &dyn Fn(&str) -> bool) -> bool { HOOKS.get().is_some_and(|h| (h.has_prunable_maint)(d, keep)) }
#[inline] pub(super) fn prune_maint(d: &mut Disclosures, keep: &dyn Fn(&str) -> bool) -> bool { HOOKS.get().is_some_and(|h| (h.prune_maint)(d, keep)) }
#[inline] pub(super) fn estimated_bytes(d: &Disclosures) -> usize { HOOKS.get().map_or_else(|| d.1.try_lock().map_or(0, |s| s.estimated_bytes()), |h| (h.estimated_bytes)(d)) }
#[inline] pub(super) fn any_shutting_parts(sc: &SessionScope, a: &str, b: &str, c: &str) -> bool { HOOKS.get().is_some_and(|h| (h.any_shutting_parts)(sc, a, b, c)) }
#[inline] pub(super) fn earliest_due(tm: &Timers, map: &DiscMap) -> Option<f64> { HOOKS.get().and_then(|h| (h.earliest_due)(tm, map)) }
#[inline] pub(super) fn sync_wake(tm: &Timers, now: Option<f64>, due: Option<f64>, tx: &mut Tx) { if let Some(h) = HOOKS.get() { (h.sync_wake)(tm, now, due, tx); } }
#[inline] pub(super) fn clear_timers(tm: &mut Timers) { if let Some(h) = HOOKS.get() { (h.clear_timers)(tm); } }

pub(super) fn step_for(d: &mut Disclosures, owner: Option<&str>, key: &str, event: Event<'_>) -> Effects<Effect> {
    if let Some(h) = HOOKS.get() { return (h.step_map)(&mut d.0, &mut d.2, &mut d.3, owner, key, event); }
    match event {
        Event::Open | Event::OpenFold { .. } | Event::OpenTail { .. } => { apply_immediate(d, key, true, false); request_load(); }
        Event::Shut { default_open } | Event::Fold { default_open, .. } => apply_immediate(d, key, false, default_open),
        Event::Forget => apply_immediate(d, key, false, false),
        Event::SettleOpen | Event::Tick { .. } => {}
    }
    Effects::none()
}

pub(super) fn retain_cleanup(d: &mut Disclosures, owner: Option<&str>, removed: &[String], timed: bool) {
    if let Some(h) = HOOKS.get() { (h.retain_cleanup)(&mut d.2, &mut d.3, &d.0, owner, removed, timed); return; }
    for key in removed { d.2.index.remove(key); }
    if !removed.is_empty() { d.2.note_global(); }
}

pub(super) fn toggle_expanded<S: TimelineHost>(s: &mut S, k: &str) -> bool {
    if let Some(h) = HOOKS.get() { return (h.toggle_expanded)(s, k); }
    let open = !s.expanded().contains(k);
    apply_immediate(s.expanded_mut(), k, open, false);
    s.expanded().set_fold_mask(k, !open, false);
    request_load();
    open
}
pub(super) fn set_open<S: TimelineHost>(s: &mut S, k: &str, open: bool) {
    if let Some(h) = HOOKS.get() { (h.set_open)(s, k, open); return; }
    apply_immediate(s.expanded_mut(), k, open, true);
    s.expanded().set_fold_mask(k, !open, false);
    request_load();
}
#[inline] pub(super) fn settle_open<S: TimelineHost>(s: &mut S, tx: &mut Tx, k: &str) { if let Some(h) = HOOKS.get() { (h.settle_open)(s, tx, k); } }
#[inline] pub(super) fn settle_shut<S: TimelineHost>(s: &mut S, tx: &mut Tx, k: &str) -> bool { HOOKS.get().is_some_and(|h| (h.settle_shut)(s, tx, k)) }
#[inline] pub(super) fn sweeps_end<S: TimelineHost>(s: &S, r: &str, hint: f32) -> bool { HOOKS.get().is_some_and(|h| (h.sweeps_end)(s, r, hint)) }
#[inline] pub(super) fn tail_skip_by(vh: f32, rows: usize, row_h: &mut dyn FnMut(usize) -> f32) -> Option<usize> { HOOKS.get().and_then(|h| (h.tail_skip_by)(vh, rows, row_h)) }
pub(super) fn set_in_row<S: TimelineHost>(s: &mut S, tx: &mut Tx, k: &str, a: RowToggle<'_>) {
    if let Some(h) = HOOKS.get() { (h.set_in_row)(s, tx, k, a); return; }
    let open = !ops::is_open_in(s.expanded(), k, a.default_open);
    press_immediate(s, tx, k, open, a.default_open, (a.hold, a.hold));
}
pub(super) fn collapse_in_row<S: TimelineHost>(s: &mut S, tx: &mut Tx, k: &str, a: RowToggle<'_>) {
    if let Some(h) = HOOKS.get() { (h.collapse_in_row)(s, tx, k, a); return; }
    if ops::is_open_in(s.expanded(), k, a.default_open) { press_immediate(s, tx, k, false, a.default_open, (a.hold, a.hold)); }
}
pub(super) fn anchor<S: TimelineHost>(s: &mut S, tx: &mut Tx, a: AnchorArgs<'_>, grow: bool) {
    if let Some(h) = HOOKS.get() { if grow { (h.anchor_grow)(s, tx, a); } else { (h.anchor)(s, tx, a); } return; }
    anchor_immediate(s, tx, a.opening, a.row, a.header, grow);
}
pub(super) fn flip_fold<S: TimelineHost>(s: &mut S, k: &str) -> bool {
    if let Some(h) = HOOKS.get() { return (h.flip_fold)(s, k); }
    toggle_expanded(s, k)
}
pub(super) fn press_fold<S: TimelineHost>(s: &mut S, tx: &mut Tx, a: FoldPress<'_>) -> bool {
    if let Some(h) = HOOKS.get() { return (h.press_fold)(s, tx, a); }
    let open = !s.expanded().contains(a.key);
    press_immediate(s, tx, a.key, open, false, (a.row, a.header));
    open
}
pub(super) fn press_group_fold<S: TimelineHost>(s: &mut S, tx: &mut Tx, k: &str, hint: f32) {
    if let Some(h) = HOOKS.get() { (h.press_group_fold)(s, tx, k, hint); return; }
    let open = !s.expanded().contains(k);
    with_prefixed_key(k, "/trigger", |trig| press_immediate(s, tx, k, open, false, (k, trig)));
}
pub(super) fn plan_group_open<S: TimelineHost>(s: &mut S, tx: &mut Tx, k: &str) -> Option<GroupTailPlan> {
    if let Some(h) = HOOKS.get() { return Some((h.plan_group_open)(s, k)); }
    press_group_fold(s, tx, k, 0.0);
    None
}
#[inline] pub(super) fn finish_group_press<S: TimelineHost>(s: &mut S, tx: &mut Tx, sid: Option<&str>, k: &str, hint: f32, range: Option<(usize, usize)>) { if let Some(h) = HOOKS.get() { (h.finish_group_press)(s, tx, sid, k, hint, range); } }
pub(super) fn toggle_group_rows<S: TimelineHost>(s: &mut S, tx: &mut Tx, k: &str, hint: f32, rows: usize) {
    if let Some(h) = HOOKS.get() { (h.toggle_group_rows)(s, tx, k, hint, rows); return; }
    press_group_fold(s, tx, k, hint);
}
pub(super) fn collapse_group<S: TimelineHost>(s: &mut S, tx: &mut Tx, k: &str) {
    if let Some(h) = HOOKS.get() { (h.collapse_group)(s, tx, k); return; }
    if s.expanded().contains(k) { press_group_fold(s, tx, k, 0.0); }
}
#[inline] pub(super) fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool { HOOKS.get().is_some_and(|h| (h.poll)(s, now, tx)) }

pub(crate) fn sticky_header(marks: &Marks, header_key: &str, inset: f32, header: El) -> (Option<El>, El) {
    if let Some(h) = HOOKS.get() { let (anc, tracked) = (h.sticky_header)(marks, header_key, inset, header); return (Some(anc), tracked); }
    if LOAD_GATE.get() != LoadGate::Stale {
        STICKY.set(StickyDemand::Deferred);
        READY_GEN.with(|c| Tracked::token(c).record());
        MEMO_GEN.with(rune::memo::track_generation);
        request_load();
    }
    (None, header)
}
