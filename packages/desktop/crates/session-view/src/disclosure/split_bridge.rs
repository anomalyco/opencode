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
/// Hard cap on total owned string bytes retained across buffered pre-load disclosure entries.
const MAX_PENDING_BYTES: usize = 16 * 1024;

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
    OpenFileDiff { key: String, default_open: bool, row: String, hold: String, hint: f32 },
    CollapseInRow { key: String, default_open: bool, row: String, hold: String, hint: f32 },
    Anchor { opening: bool, row: String, header: String },
    AnchorGrow { opening: bool, row: String, header: String },
    FlipFold(String),
    PressFold { key: String, row: String, header: String, hint: f32, anchor_grow: bool },
    PressGroupFold { key: String, hint: f32 },
    PressGroupLazy { session: Option<String>, key: String, hint: f32 },
    ToggleGroupRows { key: String, hint: f32, rows: usize },
    CollapseGroup(String),
}

impl PendingAction {
    fn owned_bytes(&self) -> usize {
        match self {
            Self::ToggleExpanded(key)
            | Self::SettleOpen(key)
            | Self::SettleShut(key)
            | Self::FlipFold(key)
            | Self::CollapseGroup(key)
            | Self::SetOpen { key, .. }
            | Self::PressGroupFold { key, .. }
            | Self::ToggleGroupRows { key, .. } => key.len(),
            Self::SetInRow { key, row, hold, .. }
            | Self::OpenFileDiff { key, row, hold, .. }
            | Self::CollapseInRow { key, row, hold, .. }
            | Self::PressFold { key, row, header: hold, .. } => key.len() + row.len() + hold.len(),
            Self::Anchor { row, header, .. } | Self::AnchorGrow { row, header, .. } => {
                row.len() + header.len()
            }
            Self::PressGroupLazy { session, key, .. } => {
                session.as_deref().map_or(0, str::len) + key.len()
            }
        }
    }
}

struct PendingEntry {
    session: Option<String>,
    action: PendingAction,
}

impl PendingEntry {
    fn owned_bytes(&self) -> usize {
        self.session.as_deref().map_or(0, str::len) + self.action.owned_bytes()
    }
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
    open_file_diff: fn(&mut dyn Any, &mut Tx, RowToggleArgs<'_>),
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
    static PENDING_BYTES: Cell<usize> = const { Cell::new(0) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static PENDING: RefCell<VecDeque<PendingEntry>> = const { RefCell::new(VecDeque::new()) };
}

#[inline]
pub(super) fn is_ready() -> bool { HOOKS.get().is_some() }

#[inline]
pub(super) fn is_open_in(expanded: &Disclosures, key: &str, default: bool) -> bool {
    if expanded.0.is_empty() { return default; }
    expanded.0.get(key).map_or(default, Disclosure::open)
}

#[inline]
pub(super) fn is_shutting_in(expanded: &Disclosures, key: &str) -> bool {
    if expanded.0.is_empty() || !expanded.3.has_timed() { return false; }
    matches!(expanded.0.get(key), Some(Disclosure::Shutting { .. }))
}

fn clear_pending() {
    PENDING_BYTES.set(0);
    if HAS_PENDING.replace(false) {
        PENDING.with(|cell| *cell.borrow_mut() = VecDeque::new());
    }
}

fn pop_pending() -> Option<PendingEntry> {
    PENDING.with(|cell| {
        let mut queue = cell.borrow_mut();
        let item = queue.pop_front();
        if let Some(entry) = &item {
            PENDING_BYTES.set(PENDING_BYTES.get().saturating_sub(entry.owned_bytes()));
        }
        HAS_PENDING.set(!queue.is_empty());
        item
    })
}

/// Projects whether `key` will be open in `session` after replaying currently buffered actions.
#[inline(never)]
fn projected_open(expanded: &Disclosures, session: Option<&str>, key: &str) -> bool {
    let (mut touched, mut open) = match expanded.0.get(key) {
        Some(state) => (true, state.open()),
        None => (false, false),
    };
    if !HAS_PENDING.get() { return open; }
    PENDING.with(|cell| {
        for entry in cell.borrow().iter() {
            if entry.session.as_deref() != session { continue; }
            match &entry.action {
                PendingAction::ToggleExpanded(k)
                | PendingAction::FlipFold(k)
                | PendingAction::PressFold { key: k, .. }
                | PendingAction::PressGroupFold { key: k, .. }
                | PendingAction::PressGroupLazy { key: k, .. }
                | PendingAction::ToggleGroupRows { key: k, .. }
                    if k.as_str() == key =>
                {
                    touched = true;
                    open = !open;
                }
                PendingAction::SetOpen { key: k, open: next } if k.as_str() == key => {
                    touched = true;
                    open = *next;
                }
                PendingAction::SetInRow { key: k, default_open, .. }
                | PendingAction::OpenFileDiff { key: k, default_open, .. } if k.as_str() == key => {
                    let cur = if touched { open } else { *default_open };
                    touched = true;
                    open = !cur;
                }
                PendingAction::CollapseInRow { key: k, .. } | PendingAction::CollapseGroup(k)
                    if k.as_str() == key =>
                {
                    touched = true;
                    open = false;
                }
                _ => {}
            }
        }
    });
    open
}

/// Pairs an immediate `anchor_grow(true, row, header)` onto the matching trailing `PressFold` so
/// eviction, session filtering, failure clearing, and replay stay atomic.
#[inline(never)]
fn attach_anchor_grow(session: Option<&str>, row: &str, header: &str) -> bool {
    if !HAS_PENDING.get() { return false; }
    PENDING.with(|cell| {
        let mut queue = cell.borrow_mut();
        let Some(entry) = queue.back_mut() else { return false; };
        if entry.session.as_deref() != session { return false; }
        let PendingAction::PressFold { row: r, header: h, anchor_grow, .. } = &mut entry.action else {
            return false;
        };
        if *anchor_grow || r.as_str() != row || h.as_str() != header { return false; }
        *anchor_grow = true;
        true
    })
}

#[inline(never)]
fn request_load(allow_retry: bool) {
    if CLOSED.get() { return; }
    let next = match STATE.get() {
        BridgeState::Idle => BridgeState::Requested { retry: false },
        BridgeState::Failed { stale: false } if allow_retry => BridgeState::Requested { retry: true },
        BridgeState::Requested { .. }
        | BridgeState::Loading
        | BridgeState::Failed { .. }
        | BridgeState::Ready => return,
    };
    STATE.set(next);
    if let Some(wake) = HOST_WAKE.get() { wake(); }
}

#[inline(never)]
fn enqueue(session: Option<&str>, action: PendingAction) -> bool {
    if CLOSED.get() || matches!(STATE.get(), BridgeState::Failed { stale: true } | BridgeState::Ready) {
        return false;
    }
    let entry = PendingEntry { session: session.map(str::to_owned), action };
    let bytes = entry.owned_bytes();
    if bytes > MAX_PENDING_BYTES {
        request_load(true);
        return false;
    }
    PENDING.with(|cell| {
        let mut queue = cell.borrow_mut();
        let mut total = PENDING_BYTES.get();
        while queue.len() >= MAX_PENDING || total + bytes > MAX_PENDING_BYTES {
            let Some(evicted) = queue.pop_front() else { break; };
            total = total.saturating_sub(evicted.owned_bytes());
        }
        queue.push_back(entry);
        PENDING_BYTES.set(total + bytes);
        HAS_PENDING.set(true);
    });
    request_load(true);
    true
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
fn open_file_diff_hook<S: TimelineHost>(host: &mut dyn Any, tx: &mut Tx, a: RowToggleArgs<'_>) {
    if let Some(s) = host.downcast_mut::<S>() {
        ops::open_file_diff(s, tx, a.key, a.default_open, a.row, a.hold, a.hint);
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
        PendingAction::OpenFileDiff { key, default_open, row, hold, hint } => {
            ops::open_file_diff(s, tx, &key, default_open, &row, &hold, hint);
        }
        PendingAction::CollapseInRow { key, default_open, row, hold, hint } => {
            ops::collapse_in_row(s, tx, &key, default_open, &row, &hold, hint);
        }
        PendingAction::Anchor { opening, row, header } => ops::anchor(s, tx, opening, &row, &header),
        PendingAction::AnchorGrow { opening, row, header } => {
            ops::anchor_grow(s, tx, opening, &row, &header);
        }
        PendingAction::FlipFold(key) => { ops::flip_fold(s, &key); }
        PendingAction::PressFold { key, row, header, hint, anchor_grow } => {
            if ops::press_fold(s, tx, &key, &row, &header, hint) && anchor_grow {
                ops::anchor_grow(s, tx, true, &row, &header);
            }
        }
        PendingAction::PressGroupFold { key, hint } => ops::press_group_fold(s, tx, &key, hint),
        // `HOOKS` is already installed, so `turns::press_group` runs full lazy tail measurement inline.
        PendingAction::PressGroupLazy { session: Some(session), key, hint } if hint <= 0.0 => {
            crate::turns::press_group(s, tx, &session, &key);
        }
        PendingAction::PressGroupLazy { key, hint, .. } => ops::press_group_fold(s, tx, &key, hint),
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

    /// Installs `disclosure_motion` hooks and replays buffered disclosure presses FIFO for the
    /// active session (dropping entries from other sessions). Returns `true` when at least one
    /// buffered action or timed poll step ran.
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
            open_file_diff: open_file_diff_hook::<S>,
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
        while let Some(entry) = pop_pending() {
            if entry.session.as_deref() == s.active_session_id() {
                replay_action(s, tx, entry.action);
                replayed = true;
            }
        }
        PENDING.with(|cell| *cell.borrow_mut() = VecDeque::new());
        PENDING_BYTES.set(0);
        if s.expanded().has_timed() {
            let now = s.clock();
            replayed |= ops::poll(s, now, tx);
        }
        replayed
    }
}

pub(super) fn toggle_expanded<S: TimelineHost>(s: &mut S, key: &str) -> bool {
    if let Some(h) = HOOKS.get() { return (h.toggle_expanded)(s, key); }
    let session = s.active_session_id();
    let will_open = !projected_open(s.expanded(), session, key);
    enqueue(session, PendingAction::ToggleExpanded(key.to_owned())) && will_open
}

pub(super) fn set_open<S: TimelineHost>(s: &mut S, key: &str, open: bool) {
    if let Some(h) = HOOKS.get() { (h.set_open)(s, key, open); return; }
    enqueue(s.active_session_id(), PendingAction::SetOpen { key: key.to_owned(), open });
}

pub(super) fn settle_open<S: TimelineHost>(s: &mut S, tx: &mut Tx, key: &str) {
    if !s.expanded().3.has_timed() { return; }
    if let Some(h) = HOOKS.get() { (h.settle_open)(s, tx, key); return; }
    if matches!(s.expanded().0.get(key), Some(Disclosure::Opening { .. })) {
        enqueue(s.active_session_id(), PendingAction::SettleOpen(key.to_owned()));
    }
}

pub(super) fn settle_shut<S: TimelineHost>(s: &mut S, tx: &mut Tx, key: &str) -> bool {
    if !s.expanded().3.has_timed() { return false; }
    if let Some(h) = HOOKS.get() { return (h.settle_shut)(s, tx, key); }
    if matches!(s.expanded().0.get(key), Some(Disclosure::Shutting { .. })) {
        enqueue(s.active_session_id(), PendingAction::SettleShut(key.to_owned()));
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
    s: &mut S, tx: &mut Tx, key: &str, default_open: bool, row: &str, hold: &str, hint: f32,
) {
    if let Some(h) = HOOKS.get() {
        (h.set_in_row)(s, tx, RowToggleArgs { key, default_open, row, hold, hint });
        return;
    }
    enqueue(s.active_session_id(), PendingAction::SetInRow {
        key: key.to_owned(), default_open, row: row.to_owned(), hold: hold.to_owned(), hint,
    });
}

pub(super) fn open_file_diff<S: TimelineHost>(
    s: &mut S, tx: &mut Tx, key: &str, default_open: bool, row: &str, hold: &str, hint: f32,
) {
    if let Some(h) = HOOKS.get() {
        (h.open_file_diff)(s, tx, RowToggleArgs { key, default_open, row, hold, hint });
        return;
    }
    enqueue(s.active_session_id(), PendingAction::OpenFileDiff {
        key: key.to_owned(), default_open, row: row.to_owned(), hold: hold.to_owned(), hint,
    });
}

pub(super) fn collapse_in_row<S: TimelineHost>(
    s: &mut S, tx: &mut Tx, key: &str, default_open: bool, row: &str, hold: &str, hint: f32,
) {
    if let Some(h) = HOOKS.get() {
        (h.collapse_in_row)(s, tx, RowToggleArgs { key, default_open, row, hold, hint });
        return;
    }
    let expanded = s.expanded();
    if !HAS_PENDING.get() && (!is_open_in(expanded, key, default_open) || is_shutting_in(expanded, key)) {
        return;
    }
    enqueue(s.active_session_id(), PendingAction::CollapseInRow {
        key: key.to_owned(), default_open, row: row.to_owned(), hold: hold.to_owned(), hint,
    });
}

pub(super) fn anchor<S: TimelineHost>(s: &mut S, tx: &mut Tx, opening: bool, row: &str, header: &str) {
    if let Some(h) = HOOKS.get() { (h.anchor)(s, tx, opening, row, header); return; }
    enqueue(s.active_session_id(), PendingAction::Anchor {
        opening, row: row.to_owned(), header: header.to_owned(),
    });
}

pub(super) fn anchor_grow<S: TimelineHost>(s: &mut S, tx: &mut Tx, opening: bool, row: &str, header: &str) {
    if let Some(h) = HOOKS.get() { (h.anchor_grow)(s, tx, opening, row, header); return; }
    let session = s.active_session_id();
    if opening && attach_anchor_grow(session, row, header) { return; }
    enqueue(session, PendingAction::AnchorGrow {
        opening, row: row.to_owned(), header: header.to_owned(),
    });
}

pub(super) fn flip_fold<S: TimelineHost>(s: &mut S, key: &str) -> bool {
    if let Some(h) = HOOKS.get() { return (h.flip_fold)(s, key); }
    let session = s.active_session_id();
    let will_open = !projected_open(s.expanded(), session, key);
    enqueue(session, PendingAction::FlipFold(key.to_owned())) && will_open
}

pub(super) fn press_fold<S: TimelineHost>(
    s: &mut S, tx: &mut Tx, key: &str, row: &str, header: &str, hint: f32,
) -> bool {
    if let Some(h) = HOOKS.get() {
        return (h.press_fold)(s, tx, FoldPressArgs { key, row, header, hint });
    }
    let session = s.active_session_id();
    let will_open = !projected_open(s.expanded(), session, key);
    enqueue(session, PendingAction::PressFold {
        key: key.to_owned(), row: row.to_owned(), header: header.to_owned(), hint, anchor_grow: false,
    }) && will_open
}

pub(super) fn press_group_fold<S: TimelineHost>(s: &mut S, tx: &mut Tx, key: &str, hint: f32) {
    if let Some(h) = HOOKS.get() { (h.press_group_fold)(s, tx, key, hint); return; }
    enqueue(s.active_session_id(), PendingAction::PressGroupFold { key: key.to_owned(), hint });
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
        enqueue(
            session.or_else(|| s.active_session_id()),
            PendingAction::PressGroupLazy {
                session: session.map(str::to_owned),
                key: key.to_owned(),
                hint,
            },
        );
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
    enqueue(s.active_session_id(), PendingAction::ToggleGroupRows { key: key.to_owned(), hint, rows });
}

pub(super) fn collapse_group<S: TimelineHost>(s: &mut S, tx: &mut Tx, key: &str) {
    if let Some(h) = HOOKS.get() { (h.collapse_group)(s, tx, key); return; }
    let expanded = s.expanded();
    if !HAS_PENDING.get() && (!expanded.contains(key) || is_shutting_in(expanded, key)) { return; }
    enqueue(s.active_session_id(), PendingAction::CollapseGroup(key.to_owned()));
}

pub(super) fn poll<S: TimelineHost>(s: &mut S, now: f64, tx: &mut Tx) -> bool {
    if let Some(h) = HOOKS.get() { return (h.poll)(s, now, tx); }
    request_load(false);
    false
}
