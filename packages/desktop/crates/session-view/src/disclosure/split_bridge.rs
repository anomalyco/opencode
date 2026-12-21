//! Safe function-pointer hook table, readiness bridge, and bounded replay queue for the
//! `#[rune::split("disclosure_motion")]` WebAssembly chunk (`disclosure::ops` transitions, spring
//! sweeps, tail anchoring, and timer polling).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Inherits
//! `#![forbid(unsafe_code)]` from the `session-view` crate root. Until `disclosure_motion` loads,
//! unloaded callers hold zero static edges into `disclosure::ops` or `<App as DisclosureOps>`.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use rune::Tx;

use super::ops::{self, GroupTailPlan};
use super::{Disclosure, Disclosures};
use crate::TimelineHost;
use crate::diagram::DetailsSplitBridge;

/// Matches `opencode_desktop::surfaces::split::MAX_PENDING_ACTIONS`.
const MAX_PENDING: usize = 32;

type RowHeight<'a> = dyn FnMut(usize) -> f32 + 'a;
type TailSkipFn = for<'a> fn(f32, usize, &'a mut RowHeight<'a>) -> Option<usize>;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum BridgeState {
    #[default]
    Idle,
    Requested { retry: bool },
    Loading,
    Failed { stale: bool },
    Ready,
}

struct RowToggleArgs<'a> {
    key: &'a str,
    default_open: bool,
    row: &'a str,
    hold: &'a str,
    hint: f32,
}

struct FoldPressArgs<'a> {
    key: &'a str,
    row: &'a str,
    header: &'a str,
    hint: f32,
}

struct GroupPressArgs<'a> {
    session: Option<&'a str>,
    key: &'a str,
    hint: f32,
    range: Option<(usize, usize)>,
}

enum PendingAction {
    ToggleExpanded(String),
    SetOpen { key: String, open: bool },
    SettleOpen(String),
    SettleShut(String),
    SetInRow { key: String, default_open: bool, row: String, hold: String, hint: f32 },
    CollapseInRow { key: String, default_open: bool, row: String, hold: String, hint: f32 },
    Anchor { opening: bool, row: String, header: String },
    AnchorGrow { opening: bool, row: String, header: String },
    FlipFold(String),
    PressFold { key: String, row: String, header: String, hint: f32 },
    PressGroupFold { key: String, hint: f32 },
    ToggleGroupRows { key: String, hint: f32, rows: usize },
    CollapseGroup(String),
}

#[derive(Clone, Copy)]
struct DisclosureHooks {
    toggle_expanded: fn(&mut dyn Any, &str) -> bool,
    set_open: fn(&mut dyn Any, &str, bool),
    settle_open: fn(&mut dyn Any, &mut Tx, &str),
    settle_shut: fn(&mut dyn Any, &mut Tx, &str) -> bool,
    sweeps_end: fn(&dyn Any, &str, f32) -> bool,
    tail_skip_by: TailSkipFn,
    set_in_row: fn(&mut dyn Any, &mut Tx, RowToggleArgs<'_>),
    collapse_in_row: fn(&mut dyn Any, &mut Tx, RowToggleArgs<'_>),
    anchor: fn(&mut dyn Any, &mut Tx, bool, &str, &str),
    anchor_grow: fn(&mut dyn Any, &mut Tx, bool, &str, &str),
    flip_fold: fn(&mut dyn Any, &str) -> bool,
    press_fold: fn(&mut dyn Any, &mut Tx, FoldPressArgs<'_>) -> bool,
    press_group_fold: fn(&mut dyn Any, &mut Tx, &str, f32),
    plan_group_open: fn(&dyn Any, &str) -> GroupTailPlan,
    finish_group_press: fn(&mut dyn Any, &mut Tx, GroupPressArgs<'_>),
    toggle_group_rows: fn(&mut dyn Any, &mut Tx, &str, f32, usize),
    collapse_group: fn(&mut dyn Any, &mut Tx, &str),
    poll: fn(&mut dyn Any, f64, &mut Tx) -> bool,
}

thread_local! {
    static HOOKS: Cell<Option<DisclosureHooks>> = const { Cell::new(None) };
    static STATE: Cell<BridgeState> = const { Cell::new(BridgeState::Idle) };
    static CLOSED: Cell<bool> = const { Cell::new(false) };
    static HAS_PENDING: Cell<bool> = const { Cell::new(false) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static PENDING: RefCell<VecDeque<PendingAction>> = const { RefCell::new(VecDeque::new()) };
}

#[inline]
pub(super) fn is_ready() -> bool {
    HOOKS.get().is_some()
}

#[inline]
pub(super) fn is_open_in(expanded: &Disclosures, key: &str, default: bool) -> bool {
    if expanded.0.is_empty() {
        return default;
    }
    expanded.0.get(key).map_or(default, Disclosure::open)
}

#[inline]
pub(super) fn is_shutting_in(expanded: &Disclosures, key: &str) -> bool {
    if expanded.0.is_empty() || !expanded.3.has_timed() {
        return false;
    }
    matches!(expanded.0.get(key), Some(Disclosure::Shutting { .. }))
}

fn clear_pending() {
    if HAS_PENDING.replace(false) {
        PENDING.with(|cell| *cell.borrow_mut() = VecDeque::new());
    }
}

fn pop_pending() -> Option<PendingAction> {
    PENDING.with(|cell| {
        let mut queue = cell.borrow_mut();
        let item = queue.pop_front();
        HAS_PENDING.set(!queue.is_empty());
        item
    })
}

#[inline(never)]
fn request_load(allow_retry: bool) {
    if CLOSED.get() {
        return;
    }
    let next = match STATE.get() {
        BridgeState::Idle => BridgeState::Requested { retry: false },
        BridgeState::Failed { stale: false } if allow_retry => BridgeState::Requested { retry: true },
        BridgeState::Requested { .. }
        | BridgeState::Loading
        | BridgeState::Failed { .. }
        | BridgeState::Ready => return,
    };
    STATE.set(next);
    if let Some(wake) = HOST_WAKE.get() {
        wake();
    }
}

#[inline(never)]
fn enqueue(action: PendingAction) {
    if CLOSED.get() || matches!(STATE.get(), BridgeState::Failed { stale: true } | BridgeState::Ready) {
        return;
    }
    PENDING.with(|cell| {
        let mut queue = cell.borrow_mut();
        if queue.len() >= MAX_PENDING {
            let _evicted = queue.pop_front();
        }
        queue.push_back(action);
        HAS_PENDING.set(true);
    });
    request_load(true);
}

fn toggle_expanded_hook<S: TimelineHost>(host: &mut dyn Any, key: &str) -> bool {
    host.downcast_mut::<S>().is_some_and(|s| ops::toggle_expanded(s, key))
}

fn set_open_hook<S: TimelineHost>(host: &mut dyn Any, key: &str, open: bool) {
    if let Some(s) = host.downcast_mut::<S>() { ops::set_open(s, key, open); }
}

fn settle_open_hook<S: TimelineHost>(host: &mut dyn Any, tx: &mut Tx, key: &str) {
    if let Some(s) = host.downcast_mut::<S>() { ops::settle_open(s, tx, key); }
}

fn settle_shut_hook<S: TimelineHost>(host: &mut dyn Any, tx: &mut Tx, key: &str) -> bool {
    host.downcast_mut::<S>().is_some_and(|s| ops::settle_shut(s, tx, key))
}

fn sweeps_end_hook<S: TimelineHost>(host: &dyn Any, row: &str, hint: f32) -> bool {
    host.downcast_ref::<S>().is_some_and(|s| ops::sweeps_end(s, row, hint))
}

fn set_in_row_hook<S: TimelineHost>(host: &mut dyn Any, tx: &mut Tx, a: RowToggleArgs<'_>) {
    if let Some(s) = host.downcast_mut::<S>() {
        ops::set_in_row(s, tx, a.key, a.default_open, a.row, a.hold, a.hint);
    }
}

fn collapse_in_row_hook<S: TimelineHost>(host: &mut dyn Any, tx: &mut Tx, a: RowToggleArgs<'_>) {
    if let Some(s) = host.downcast_mut::<S>() {
        ops::collapse_in_row(s, tx, a.key, a.default_open, a.row, a.hold, a.hint);
    }
}

fn anchor_hook<S: TimelineHost>(host: &mut dyn Any, tx: &mut Tx, opening: bool, row: &str, header: &str) {
    if let Some(s) = host.downcast_mut::<S>() { ops::anchor(s, tx, opening, row, header); }
}

fn anchor_grow_hook<S: TimelineHost>(host: &mut dyn Any, tx: &mut Tx, opening: bool, row: &str, header: &str) {
    if let Some(s) = host.downcast_mut::<S>() { ops::anchor_grow(s, tx, opening, row, header); }
}

fn flip_fold_hook<S: TimelineHost>(host: &mut dyn Any, key: &str) -> bool {
    host.downcast_mut::<S>().is_some_and(|s| ops::flip_fold(s, key))
}

fn press_fold_hook<S: TimelineHost>(host: &mut dyn Any, tx: &mut Tx, a: FoldPressArgs<'_>) -> bool {
    host.downcast_mut::<S>().is_some_and(|s| ops::press_fold(s, tx, a.key, a.row, a.header, a.hint))
}

fn press_group_fold_hook<S: TimelineHost>(host: &mut dyn Any, tx: &mut Tx, key: &str, hint: f32) {
    if let Some(s) = host.downcast_mut::<S>() { ops::press_group_fold(s, tx, key, hint); }
}

fn plan_group_open_hook<S: TimelineHost>(host: &dyn Any, key: &str) -> GroupTailPlan {
    host.downcast_ref::<S>().map_or(GroupTailPlan::Fold, |s| ops::plan_group_open(s, key))
}

fn finish_group_press_hook<S: TimelineHost>(host: &mut dyn Any, tx: &mut Tx, a: GroupPressArgs<'_>) {
    if let Some(s) = host.downcast_mut::<S>() {
        ops::finish_group_press(s, tx, a.session, a.key, a.hint, a.range);
    }
}

fn toggle_group_rows_hook<S: TimelineHost>(host: &mut dyn Any, tx: &mut Tx, key: &str, hint: f32, rows: usize) {
    if let Some(s) = host.downcast_mut::<S>() { ops::toggle_group_rows(s, tx, key, hint, rows); }
}

fn collapse_group_hook<S: TimelineHost>(host: &mut dyn Any, tx: &mut Tx, key: &str) {
    if let Some(s) = host.downcast_mut::<S>() { ops::collapse_group(s, tx, key); }
}

fn poll_hook<S: TimelineHost>(host: &mut dyn Any, now: f64, tx: &mut Tx) -> bool {
    host.downcast_mut::<S>().is_some_and(|s| ops::poll(s, now, tx))
}

#[inline(never)]
fn replay_action<S: TimelineHost>(s: &mut S, tx: &mut Tx, action: PendingAction) {
    match action {
        PendingAction::ToggleExpanded(key) => { ops::toggle_expanded(s, &key); }
        PendingAction::SetOpen { key, open } => ops::set_open(s, &key, open),
        PendingAction::SettleOpen(key) => ops::settle_open(s, tx, &key),
        PendingAction::SettleShut(key) => { ops::settle_shut(s, tx, &key); }
        PendingAction::SetInRow { key, default_open, row, hold, hint } => {
            ops::set_in_row(s, tx, &key, default_open, &row, &hold, hint);
        }
        PendingAction::CollapseInRow { key, default_open, row, hold, hint } => {
            ops::collapse_in_row(s, tx, &key, default_open, &row, &hold, hint);
        }
        PendingAction::Anchor { opening, row, header } => ops::anchor(s, tx, opening, &row, &header),
        PendingAction::AnchorGrow { opening, row, header } => {
            ops::anchor_grow(s, tx, opening, &row, &header);
        }
        PendingAction::FlipFold(key) => { ops::flip_fold(s, &key); }
        PendingAction::PressFold { key, row, header, hint } => {
            ops::press_fold(s, tx, &key, &row, &header, hint);
        }
        PendingAction::PressGroupFold { key, hint } => ops::press_group_fold(s, tx, &key, hint),
        PendingAction::ToggleGroupRows { key, hint, rows } => {
            ops::toggle_group_rows(s, tx, &key, hint, rows);
        }
        PendingAction::CollapseGroup(key) => ops::collapse_group(s, tx, &key),
    }
}

// Anchored on `DetailsSplitBridge` so `disclosure::split_bridge` stays private and `lib.rs` stays untouched.
impl DetailsSplitBridge {
    #[doc(hidden)]
    pub fn disclosure_motion_open() { CLOSED.set(false); }

    #[doc(hidden)]
    pub fn disclosure_motion_register_wake(wake: fn()) { HOST_WAKE.set(Some(wake)); }

    #[doc(hidden)]
    pub fn disclosure_motion_has_request() -> bool {
        matches!(STATE.get(), BridgeState::Requested { .. })
    }

    #[doc(hidden)]
    pub fn disclosure_motion_take_requests() -> (bool, bool) {
        match STATE.get() {
            BridgeState::Requested { retry } => { STATE.set(BridgeState::Loading); (true, retry) }
            BridgeState::Idle
            | BridgeState::Loading
            | BridgeState::Failed { .. }
            | BridgeState::Ready => (false, false),
        }
    }

    #[doc(hidden)]
    pub fn disclosure_motion_set_loading() {
        if !matches!(
            STATE.get(),
            BridgeState::Ready | BridgeState::Failed { stale: true } | BridgeState::Requested { .. }
        ) {
            STATE.set(BridgeState::Loading);
        }
    }

    #[doc(hidden)]
    pub fn disclosure_motion_set_failed(stale: bool) {
        if matches!(STATE.get(), BridgeState::Ready | BridgeState::Failed { stale: true }) {
            return;
        }
        if !stale && matches!(STATE.get(), BridgeState::Requested { .. }) {
            return;
        }
        clear_pending();
        STATE.set(BridgeState::Failed { stale });
    }

    #[doc(hidden)]
    pub fn disclosure_motion_reset_on_close() {
        CLOSED.set(true);
        clear_pending();
        if !matches!(STATE.get(), BridgeState::Ready | BridgeState::Failed { stale: true }) {
            STATE.set(BridgeState::Idle);
        }
    }

    /// Installs `disclosure_motion` hooks and replays buffered disclosure presses FIFO.
    /// Returns `true` when at least one buffered action or timed poll step ran.
    #[doc(hidden)]
    #[inline(never)]
    pub fn disclosure_motion_install<S: TimelineHost>(s: &mut S, tx: &mut Tx) -> bool {
        HOOKS.set(Some(DisclosureHooks {
            toggle_expanded: toggle_expanded_hook::<S>,
            set_open: set_open_hook::<S>,
            settle_open: settle_open_hook::<S>,
            settle_shut: settle_shut_hook::<S>,
            sweeps_end: sweeps_end_hook::<S>,
            tail_skip_by: ops::tail_skip_by,
            set_in_row: set_in_row_hook::<S>,
            collapse_in_row: collapse_in_row_hook::<S>,
            anchor: anchor_hook::<S>,
            anchor_grow: anchor_grow_hook::<S>,
            flip_fold: flip_fold_hook::<S>,
            press_fold: press_fold_hook::<S>,
            press_group_fold: press_group_fold_hook::<S>,
            plan_group_open: plan_group_open_hook::<S>,
            finish_group_press: finish_group_press_hook::<S>,
            toggle_group_rows: toggle_group_rows_hook::<S>,
            collapse_group: collapse_group_hook::<S>,
            poll: poll_hook::<S>,
        }));
        STATE.set(BridgeState::Ready);
        let mut replayed = false;
        while let Some(action) = pop_pending() {
            replay_action(s, tx, action);
            replayed = true;
        }
        PENDING.with(|cell| *cell.borrow_mut() = VecDeque::new());
        if s.expanded().has_timed() {
            let now = s.clock();
            replayed |= ops::poll(s, now, tx);
        }
        replayed
    }
}

pub(super) fn toggle_expanded<S: TimelineHost>(s: &mut S, key: &str) -> bool {
    if let Some(h) = HOOKS.get() { return (h.toggle_expanded)(s, key); }
    enqueue(PendingAction::ToggleExpanded(key.to_owned()));
    false
}

pub(super) fn set_open<S: TimelineHost>(s: &mut S, key: &str, open: bool) {
    if let Some(h) = HOOKS.get() { (h.set_open)(s, key, open); return; }
    enqueue(PendingAction::SetOpen { key: key.to_owned(), open });
}

pub(super) fn settle_open<S: TimelineHost>(s: &mut S, tx: &mut Tx, key: &str) {
    if !s.expanded().3.has_timed() { return; }
    if let Some(h) = HOOKS.get() { (h.settle_open)(s, tx, key); return; }
    if matches!(s.expanded().0.get(key), Some(Disclosure::Opening { .. })) {
        enqueue(PendingAction::SettleOpen(key.to_owned()));
    }
}

pub(super) fn settle_shut<S: TimelineHost>(s: &mut S, tx: &mut Tx, key: &str) -> bool {
    if !s.expanded().3.has_timed() { return false; }
    if let Some(h) = HOOKS.get() { return (h.settle_shut)(s, tx, key); }
    if matches!(s.expanded().0.get(key), Some(Disclosure::Shutting { .. })) {
        enqueue(PendingAction::SettleShut(key.to_owned()));
    }
    false
}

pub(super) fn sweeps_end<S: TimelineHost>(s: &S, row: &str, hint: f32) -> bool {
    HOOKS.get().is_some_and(|h| (h.sweeps_end)(s, row, hint))
}

pub(super) fn tail_skip_by(vh: f32, rows: usize, row_h: &mut dyn FnMut(usize) -> f32) -> Option<usize> {
    HOOKS.get().and_then(|h| (h.tail_skip_by)(vh, rows, row_h))
}

pub(super) fn set_in_row<S: TimelineHost>(
    s: &mut S,
    tx: &mut Tx,
    key: &str,
    default_open: bool,
    row: &str,
    hold: &str,
    hint: f32,
) {
    if let Some(h) = HOOKS.get() {
        (h.set_in_row)(s, tx, RowToggleArgs { key, default_open, row, hold, hint });
        return;
    }
    enqueue(PendingAction::SetInRow {
        key: key.to_owned(),
        default_open,
        row: row.to_owned(),
        hold: hold.to_owned(),
        hint,
    });
}

pub(super) fn collapse_in_row<S: TimelineHost>(
    s: &mut S,
    tx: &mut Tx,
    key: &str,
    default_open: bool,
    row: &str,
    hold: &str,
    hint: f32,
) {
    if let Some(h) = HOOKS.get() {
        (h.collapse_in_row)(s, tx, RowToggleArgs { key, default_open, row, hold, hint });
        return;
    }
    let expanded = s.expanded();
    if !HAS_PENDING.get() && (!is_open_in(expanded, key, default_open) || is_shutting_in(expanded, key)) {
        return;
    }
    enqueue(PendingAction::CollapseInRow {
        key: key.to_owned(),
        default_open,
        row: row.to_owned(),
        hold: hold.to_owned(),
        hint,
    });
}

pub(super) fn anchor<S: TimelineHost>(s: &mut S, tx: &mut Tx, opening: bool, row: &str, header: &str) {
    if let Some(h) = HOOKS.get() { (h.anchor)(s, tx, opening, row, header); return; }
    enqueue(PendingAction::Anchor { opening, row: row.to_owned(), header: header.to_owned() });
}

pub(super) fn anchor_grow<S: TimelineHost>(s: &mut S, tx: &mut Tx, opening: bool, row: &str, header: &str) {
    if let Some(h) = HOOKS.get() { (h.anchor_grow)(s, tx, opening, row, header); return; }
    enqueue(PendingAction::AnchorGrow { opening, row: row.to_owned(), header: header.to_owned() });
}

pub(super) fn flip_fold<S: TimelineHost>(s: &mut S, key: &str) -> bool {
    if let Some(h) = HOOKS.get() { return (h.flip_fold)(s, key); }
    enqueue(PendingAction::FlipFold(key.to_owned()));
    false
}

pub(super) fn press_fold<S: TimelineHost>(
    s: &mut S,
    tx: &mut Tx,
    key: &str,
    row: &str,
    header: &str,
    hint: f32,
) -> bool {
    if let Some(h) = HOOKS.get() {
        return (h.press_fold)(s, tx, FoldPressArgs { key, row, header, hint });
    }
    enqueue(PendingAction::PressFold {
        key: key.to_owned(),
        row: row.to_owned(),
        header: header.to_owned(),
        hint,
    });
    false
}

pub(super) fn press_group_fold<S: TimelineHost>(s: &mut S, tx: &mut Tx, key: &str, hint: f32) {
    if let Some(h) = HOOKS.get() { (h.press_group_fold)(s, tx, key, hint); return; }
    enqueue(PendingAction::PressGroupFold { key: key.to_owned(), hint });
}

pub(super) fn press_group_lazy<S: TimelineHost>(
    s: &mut S,
    tx: &mut Tx,
    session: Option<&str>,
    key: &str,
    hint: f32,
    tail_range: impl FnOnce(&S, f32) -> Option<(usize, usize)>,
) {
    let Some(h) = HOOKS.get() else {
        enqueue(PendingAction::PressGroupFold { key: key.to_owned(), hint });
        return;
    };
    let range = match (h.plan_group_open)(s, key) {
        GroupTailPlan::Fold => None,
        GroupTailPlan::Ready(range) => Some(range),
        GroupTailPlan::Measure(vh) => tail_range(s, vh),
    };
    (h.finish_group_press)(s, tx, GroupPressArgs { session, key, hint, range });
}

pub(super) fn toggle_group_rows<S: TimelineHost>(s: &mut S, tx: &mut Tx, key: &str, hint: f32, rows: usize) {
    if let Some(h) = HOOKS.get() { (h.toggle_group_rows)(s, tx, key, hint, rows); return; }
    enqueue(PendingAction::ToggleGroupRows { key: key.to_owned(), hint, rows });
}

pub(super) fn collapse_group<S: TimelineHost>(s: &mut S, tx: &mut Tx, key: &str) {
    if let Some(h) = HOOKS.get() { (h.collapse_group)(s, tx, key); return; }
    let expanded = s.expanded();
    if !HAS_PENDING.get() && (!expanded.contains(key) || is_shutting_in(expanded, key)) {
        return;
    }
    enqueue(PendingAction::CollapseGroup(key.to_owned()));
}

pub(super) fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    if let Some(h) = HOOKS.get() { return (h.poll)(s, now, tx); }
    request_load(false);
    false
}
