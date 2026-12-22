//! Safe function-pointer hook table, readiness bridge, and unloaded placeholders for the
//! `#[rune::split("stream_motion")]` WebAssembly chunk (`working::{ops, handoff, steady,
//! landings, sweep, heading}` active sync, shimmer sweep, and drum-roll rendering).
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds call the `*_impl` entrypoints directly with zero hook indirection. Idle
//! Frame-0 launches (`Home`, `Draft`, or settled sessions with no live/draining turn, pending
//! fade, or active handoff/landing) return immediately without requesting a chunk load.

#![forbid(unsafe_code)]

use std::{any::Any, cell::{Cell, RefCell}, rc::Rc, sync::OnceLock};

use opencode_kit::model::{Message, Transcript};
use rune::{El, TextStyle, Tracked, Tx, text};

use super::{
    Fades, Handoff, LandingOwner, Relabel, Steady, Timing, Working, handoff, heading, ops, sweep,
};
use crate::{TimelineHost, detail::{Category, Placement}, palette::Pal, style::{UI, UI_MED}};

const STATE_IDLE: u8 = 0; const STATE_LOADING: u8 = 1; const STATE_READY: u8 = 2;
const STATE_BACKOFF: u8 = 3; const STATE_STALE: u8 = 4;

/// Packed arguments for [`heading_row_edge`] keeping hook signatures within `<= 7` parameters.
pub(super) struct HeadingArgs<'a> { pub key: &'a str, pub heading: &'a str, pub lead: f32, pub delay: f32, pub edge_x: f32 }

type RowOwnerFn = fn(&dyn Any, &str, &str, &str, usize) -> Option<LandingOwner>;
type RowFn = fn(&dyn Any, &Pal, &str, bool, &'static str, Option<&str>) -> El;

#[derive(Clone, Copy)]
struct StreamMotionHooks {
    thinking: fn(&dyn Any, &str) -> bool,
    row_owner: RowOwnerFn,
    on_growth_settled_row: fn(&mut dyn Any, &mut Tx, &LandingOwner),
    has_due_timer: fn(&dyn Any, f64) -> bool,
    idle_tick: fn(&dyn Any, &mut Tx) -> bool,
    sync_with: fn(&mut dyn Any, &mut Tx, bool) -> bool,
    row: RowFn,
    shimmer: fn(&dyn Any, &Pal, &str, TextStyle) -> El,
    reveal: fn(&dyn Any, Option<&Fades>, &str, El) -> El,
    heading_row_edge: fn(&dyn Any, &Pal, HeadingArgs<'_>) -> El,
}

static HOOKS: OnceLock<StreamMotionHooks> = OnceLock::new();

thread_local! {
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<u8> = const { Cell::new(STATE_IDLE) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_SYNC: RefCell<DeferredSync> = const { RefCell::new(DeferredSync::None) };
}

#[derive(Default)] enum DeferredSync { #[default] None, Sync, ActiveTurn { session: String, run_key: String } }
enum TurnRecord { Missing, Unchanged, Updated(String) }

fn thinking_hook<S: TimelineHost>(h: &dyn Any, sid: &str) -> bool { h.downcast_ref::<S>().is_some_and(|s| ops::thinking(s, sid)) }
fn row_owner_hook<S: TimelineHost>(h: &dyn Any, sid: &str, rk: &str, msg: &str, part: usize) -> Option<LandingOwner> { h.downcast_ref::<S>().and_then(|s| handoff::row_owner(s, sid, rk, msg, part)) }
fn growth_hook<S: TimelineHost>(h: &mut dyn Any, tx: &mut Tx, owner: &LandingOwner) { if let Some(s) = h.downcast_mut::<S>() { ops::on_growth_settled_row(s, tx, owner); } }
fn due_hook<S: TimelineHost>(h: &dyn Any, now: f64) -> bool { h.downcast_ref::<S>().is_some_and(|s| ops::has_due_timer(s, now)) }
fn idle_hook<S: TimelineHost>(h: &dyn Any, tx: &mut Tx) -> bool { h.downcast_ref::<S>().is_some_and(|s| ops::idle_tick(s, tx)) }
fn sync_hook<S: TimelineHost>(h: &mut dyn Any, tx: &mut Tx, check_tracked: bool) -> bool { h.downcast_mut::<S>().is_some_and(|s| ops::sync_with(s, tx, check_tracked)) }
fn row_hook<S: TimelineHost>(h: &dyn Any, p: &Pal, sid: &str, live: bool, words: &'static str, key: Option<&str>) -> El { match h.downcast_ref::<S>() { Some(s) => super::row_impl(s, p, sid, live, words, key), None => static_row(p, live, false, words) } }
fn shimmer_hook<S: TimelineHost>(h: &dyn Any, p: &Pal, words: &str, font: TextStyle) -> El { match h.downcast_ref::<S>() { Some(s) => sweep::shimmer_impl(s, p, words, font), None => static_shimmer(p, words, font, false) } }
fn reveal_hook<S: TimelineHost>(h: &dyn Any, fades: Option<&Fades>, words: &str, word: El) -> El { match h.downcast_ref::<S>() { Some(s) => sweep::reveal_impl(s, fades, words, word), None => word } }
fn heading_hook<S: TimelineHost>(h: &dyn Any, p: &Pal, a: HeadingArgs<'_>) -> El { match h.downcast_ref::<S>() { Some(s) => heading::heading_row_edge_impl(s, p, a.key, a.heading, a.lead, a.delay, a.edge_x), None => static_heading(p, a.heading, a.lead) } }

fn build_hooks<S: TimelineHost>() -> StreamMotionHooks {
    StreamMotionHooks {
        thinking: thinking_hook::<S>, row_owner: row_owner_hook::<S>,
        on_growth_settled_row: growth_hook::<S>, has_due_timer: due_hook::<S>,
        idle_tick: idle_hook::<S>, sync_with: sync_hook::<S>, row: row_hook::<S>,
        shimmer: shimmer_hook::<S>, reveal: reveal_hook::<S>, heading_row_edge: heading_hook::<S>,
    }
}

/// Returns `true` once the `stream_motion` hook table is installed.
#[inline] pub fn is_ready() -> bool { HOOKS.get().is_some() }
/// Registers the host callback that wakes the split loader on active stream-motion demand.
pub fn register_wake(wake: fn()) { HOST_WAKE.set(Some(wake)); }
/// Returns `true` when an unloaded caller requested `stream_motion` and it has not been consumed.
#[inline] pub fn has_request() -> bool { LOAD_REQ.get() }
/// Consumes any pending `stream_motion` chunk load request.
#[inline] pub fn take_request() -> bool { LOAD_REQ.replace(false) }
/// Restores any tracked active turn into `Handoff::Active` (when `Idle` on the same active session)
/// and returns `(deferred_rendered, deferred_sync)` for `Outcome::Ready` replay.
pub fn take_deferred<S: TimelineHost>(s: &mut S) -> (bool, bool) {
    let sync = match DEFERRED_SYNC.with(RefCell::take) {
        DeferredSync::None => false,
        DeferredSync::Sync => true,
        DeferredSync::ActiveTurn { session, run_key } => {
            if matches!(s.working_state().handoff, Handoff::Idle) && s.active_session_id() == Some(session.as_str()) {
                s.working_state_mut().handoff = Handoff::Active { session, run_key };
            }
            true
        }
    };
    (DEFERRED_RENDERED.replace(false), sync)
}
fn set_state(next: u8, clear_req: bool) {
    let prev = LOAD_STATE.replace(next);
    let had_req = clear_req && LOAD_REQ.replace(false);
    if prev != next || had_req {
        MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
        READY_GEN.with(Tracked::touch);
    }
}
fn downgrade_active_turn() {
    DEFERRED_SYNC.with(|c| if matches!(*c.borrow(), DeferredSync::ActiveTurn { .. }) { *c.borrow_mut() = DeferredSync::Sync; });
}
fn is_load_in_flight() -> bool {
    HOOKS.get().is_none() && HOST_WAKE.get().is_some()
        && (LOAD_STATE.get() == STATE_LOADING || (LOAD_STATE.get() == STATE_IDLE && LOAD_REQ.get()))
}
/// Returns `true` while an in-flight load is holding a deferred turn's footer against Copy flash.
#[inline] pub fn is_holding_any_turn() -> bool {
    is_load_in_flight() && DEFERRED_SYNC.with(|c| matches!(*c.borrow(), DeferredSync::ActiveTurn { .. }))
}
/// Records that the host split loader has started fetching `stream_motion`.
#[inline] pub fn mark_loading() { set_state(STATE_LOADING, false); }
/// Records a transient load failure while the host loader holds an armed retry backoff timer.
#[inline] pub fn mark_retry_backoff() { downgrade_active_turn(); set_state(STATE_BACKOFF, true); }
/// Returns the bridge to idle after retry exhaustion so future demand can trigger another retry.
#[inline] pub fn mark_retryable() { downgrade_active_turn(); set_state(STATE_IDLE, true); }
/// Records a permanent stale-build failure (`SplitError::Stale`); no further fetches will start.
#[inline] pub fn mark_failed_stale() { DEFERRED_RENDERED.set(false); DEFERRED_SYNC.with(|c| *c.borrow_mut() = DeferredSync::None); set_state(STATE_STALE, true); }

/// Installs the live `StreamMotionHooks` table for host `S` (idempotent). Invoked exclusively
/// inside `#[rune::split("stream_motion")]` on split `wasm32` builds.
pub fn install_hooks<S: TimelineHost>() {
    let _installed = HOOKS.get_or_init(build_hooks::<S>);
    LOAD_REQ.set(false);
    set_state(STATE_READY, false);
}

fn subscribe_deferred() {
    DEFERRED_RENDERED.set(true);
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}
pub(super) fn is_holding_turn(session: &str, run_key: &str) -> bool {
    let held = is_load_in_flight() && DEFERRED_SYNC.with(|c| matches!(&*c.borrow(), DeferredSync::ActiveTurn { session: s, run_key: rk } if s == session && rk == run_key));
    if held { subscribe_deferred(); }
    held
}
pub(super) fn held_turn_stamp(session: &str) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    if !is_load_in_flight() { return 0; }
    DEFERRED_SYNC.with(|c| match &*c.borrow() {
        DeferredSync::ActiveTurn { session: s, run_key } if s == session => { let mut h = DefaultHasher::new(); run_key.hash(&mut h); h.finish() | 1 }
        _ => 0,
    })
}

fn request_load() {
    if HOOKS.get().is_some() || LOAD_STATE.get() != STATE_IDLE { return; }
    if !LOAD_REQ.replace(true) && let Some(wake) = HOST_WAKE.get() { wake(); }
}
fn defer_render() { if LOAD_STATE.get() != STATE_STALE { subscribe_deferred(); request_load(); } }

fn mark_sync_needed() {
    DEFERRED_SYNC.with(|c| if matches!(*c.borrow(), DeferredSync::None) { *c.borrow_mut() = DeferredSync::Sync; });
}
fn request_sync_load() { if LOAD_STATE.get() != STATE_STALE { mark_sync_needed(); request_load(); } }

fn resolve_run_key<'a>(t: &'a Transcript, revert: Option<&str>) -> Option<&'a str> {
    let vis = &t.messages[..t.visible_len(revert)];
    let anchor = t.prev_turn_boundary_before(vis.len())?;
    let start = match &vis[anchor] {
        Message::User { .. } => t.first_user_in(t.prev_idle_before(anchor).map_or(0, |i| i + 1)..anchor + 1).unwrap_or(anchor),
        _ => anchor,
    };
    Some(vis[start].id())
}

fn prune_deferred_turn(active_sid: Option<&str>) {
    DEFERRED_SYNC.with(|c| {
        let mut slot = c.borrow_mut();
        if matches!(&*slot, DeferredSync::ActiveTurn { session, .. } if active_sid != Some(session.as_str())) { *slot = DeferredSync::Sync; }
    });
}

fn record_active_turn<S: TimelineHost>(s: &S, sid: &str) {
    let revert = s.session_revert(sid);
    let outcome = s.with_transcript(sid, |t| match resolve_run_key(t, revert) {
        None => TurnRecord::Missing,
        Some(rk) if DEFERRED_SYNC.with(|c| matches!(&*c.borrow(), DeferredSync::ActiveTurn { session, run_key } if session == sid && run_key == rk)) => TurnRecord::Unchanged,
        Some(rk) => TurnRecord::Updated(rk.to_owned()),
    }).unwrap_or(TurnRecord::Missing);
    match outcome {
        TurnRecord::Updated(run_key) => DEFERRED_SYNC.with(|c| *c.borrow_mut() = DeferredSync::ActiveTurn { session: sid.to_owned(), run_key }),
        TurnRecord::Unchanged => {}
        TurnRecord::Missing => mark_sync_needed(),
    }
}

fn has_unloaded_state(w: &Working, active_sid: Option<&str>) -> bool {
    !w.since.is_empty() || w.shown.is_some() || w.last_activity.is_some()
        || w.relabeled != Relabel::Steady || !matches!(w.handoff, Handoff::Idle)
        || !matches!(*w.steady.borrow(), Steady::Idle) || w.fades.leaving_until().is_some()
        || w.settle_deadline().is_some() || active_sid.is_some_and(|id| w.tracks_turn(id))
}

fn static_row(p: &Pal, live: bool, quiet: bool, words: &'static str) -> El {
    if words.is_empty() { return rune::row().h(super::LINE).center_y(); }
    let (font, ink) = if live && quiet { (UI_MED, p.text) } else { (UI, p.muted) };
    let w = rune::text::measure(words, &[], font, None).0;
    rune::row().w(w).h(super::LINE).center_y().child(text(words).key("label").font(font).color(ink))
}

fn static_shimmer(p: &Pal, words: &str, font: TextStyle, quiet: bool) -> El {
    let (active_font, ink) = if quiet { (if font == UI { UI_MED } else { font }, p.text) } else { (font, p.muted) };
    rune::row().child(text(words.to_owned()).key("label").font(active_font).color(ink))
}

fn static_heading(p: &Pal, heading_text: &str, lead: f32) -> El {
    if heading_text.is_empty() { return rune::el(); }
    let mut r = rune::row().h(super::LINE).center_y().shrink().min_w(0.0);
    if lead > 0.0 { r = r.pl(lead); }
    r.child(text(heading_text.to_owned()).font(UI).color(p.muted))
}

pub(super) fn thinking<S: TimelineHost>(s: &S, session: &str) -> bool {
    if let Some(h) = HOOKS.get() { return (h.thinking)(s, session); }
    let detail = s.timeline_detail();
    if detail.placement(Category::Thinking) == Placement::Hidden || s.session_revert(session).is_some() { return false; }
    let executing = s.is_session_executing(session);
    s.with_transcript(session, |t| crate::turns::ends_in_thought(&t.messages, &detail, executing)) == Some(true)
}

pub(super) fn row_owner<S: TimelineHost>(s: &S, session: &str, row_key: &str, message_id: &str, part: usize) -> Option<LandingOwner> {
    if let Some(h) = HOOKS.get() { return (h.row_owner)(s, session, row_key, message_id, part); }
    if s.is_session_live(session) || s.line_hold().has_draining(session) { defer_render(); }
    None
}

pub(super) fn on_growth_settled_row<S: TimelineHost>(s: &mut S, tx: &mut Tx, owner: LandingOwner) {
    if let Some(h) = HOOKS.get() { (h.on_growth_settled_row)(s, tx, &owner); return; }
    if !s.line_hold().is_draining(&owner.session, &owner.reply_id) && s.working_state().settling_owner(&owner) {
        request_sync_load();
    }
}

pub(super) fn has_due_timer<S: TimelineHost>(s: &S, now: f64) -> bool {
    if let Some(h) = HOOKS.get() { return (h.has_due_timer)(s, now); }
    if crate::turns::has_due_settle(now) { return true; }
    if LOAD_STATE.get() != STATE_IDLE || LOAD_REQ.get() { return false; }
    let w = s.working_state();
    let steady = super::steady_due_cached(w).unwrap_or_else(|| w.steady.borrow().due(Timing::of(s.knobs())));
    super::has_due_armed(w, now) || steady.is_some_and(|u| now >= u) || super::has_due_state(w, now)
}

pub(super) fn idle_tick<S: TimelineHost>(s: &S, tx: &mut Tx) -> bool {
    if let Some(h) = HOOKS.get() { return (h.idle_tick)(s, tx); }
    let (clock, w) = (s.clock(), s.working_state());
    w.poll_clock.set(clock);
    let turns_due = crate::turns::next_settle_due();
    if turns_due.is_some_and(|u| clock >= u) { return false; }
    if LOAD_STATE.get() == STATE_IDLE && !LOAD_REQ.get() && (has_unloaded_state(w, s.active_session_id()) || s.line_hold().next_wake_due().is_some()) { return false; }
    if tx.window_visible() { super::arm_due(w, clock, turns_due, None, tx); } else { ops::disarm_wake(w, tx); }
    true
}

pub(super) fn sync_with<S: TimelineHost>(s: &mut S, tx: &mut Tx, check_tracked: bool) -> bool {
    if let Some(h) = HOOKS.get() { return (h.sync_with)(s, tx, check_tracked); }
    let clock = s.clock();
    s.working_state().poll_clock.set(clock);
    let labels_settled = crate::turns::settle_due(clock);
    let active_sid = s.active_session_id();
    let active_live = active_sid.is_some_and(|id| s.is_session_live(id) && !s.is_session_stopped(id));
    let active_draining = active_sid.is_some_and(|id| s.line_hold().has_draining(id));
    let mut any_tracked_live = false;
    if check_tracked && !active_live && !active_draining {
        s.for_each_tracked_session(|id| { if !any_tracked_live && active_sid != Some(id) && s.is_session_live(id) { any_tracked_live = true; } });
    }
    if LOAD_STATE.get() != STATE_STALE {
        prune_deferred_turn(active_sid);
        if let Some(sid) = active_sid.filter(|_| active_live || active_draining) {
            request_load();
            if is_load_in_flight() { record_active_turn(s, sid); } else { mark_sync_needed(); }
        }
        else if any_tracked_live || has_unloaded_state(s.working_state(), active_sid) || s.line_hold().next_wake_due().is_some() { request_sync_load(); }
    }
    if labels_settled {
        let active = active_sid.map(str::to_owned);
        let w = s.working_state_mut();
        if let Some(sid) = active.as_deref() { w.bump_session(sid); } else { w.transitions = w.transitions.wrapping_add(1); }
    }
    let w = s.working_state();
    if tx.window_visible() { super::arm_due(w, clock, crate::turns::next_settle_due(), None, tx); } else { ops::disarm_wake(w, tx); }
    labels_settled
}

pub(super) fn row<S: TimelineHost>(s: &S, p: &Pal, session: &str, live: bool, words: &'static str, drum_key: Option<&str>) -> El {
    if let Some(h) = HOOKS.get() { return (h.row)(s, p, session, live, words, drum_key); }
    if live || !words.is_empty() { defer_render(); }
    static_row(p, live, s.reduced_motion() || s.software_decorative_reduced(), words)
}

pub(super) fn shimmer<S: TimelineHost>(s: &S, p: &Pal, words: &str, font: TextStyle) -> El {
    if let Some(h) = HOOKS.get() { return (h.shimmer)(s, p, words, font); }
    let quiet = s.reduced_motion() || s.software_decorative_reduced();
    if !quiet && !words.is_empty() { defer_render(); }
    static_shimmer(p, words, font, quiet)
}

pub(super) fn reveal<S: TimelineHost>(s: &S, fades: Option<&Fades>, words: &str, word: El) -> El {
    if let Some(h) = HOOKS.get() { return (h.reveal)(s, fades, words, word); }
    if fades.is_some() || !words.is_empty() { defer_render(); }
    rune::row().key("word-reveal").h(super::H).center_y().child(word)
}

pub(super) fn heading_row_edge<S: TimelineHost>(s: &S, p: &Pal, args: HeadingArgs<'_>) -> El {
    if let Some(h) = HOOKS.get() { return (h.heading_row_edge)(s, p, args); }
    if !args.heading.is_empty() { defer_render(); }
    static_heading(p, args.heading, args.lead)
}
