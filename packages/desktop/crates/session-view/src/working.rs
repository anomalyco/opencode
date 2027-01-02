//! The Working row under a running turn: Desktop's label with a smooth light sweep (⌥⇧⌘K, Working).
//!
//! Renderer-driven loops avoid per-frame relayout. Rhythm keys to the run: [`sync`] records each
//! session's start and mid-run mounts wait via `delay`. On relabel, outgoing and incoming drum faces
//! share the finishing pass's band position so light carries across the roll without a flash or gap.
//! Under Reduce Motion the label keeps shimmering (`LoopSpec::essential(true)`) while drum
//! word rolls stay reduced; settled software renderers fall back to a static medium label.
//!
//! The active session's last lane fades Working/Interrupted on [`Fade`] tracks; words morph in one
//! slot ([`WordMorph`]) once steady ([`Steady`]) so back-to-back calls and thoughts don't flap.

use rustc_hash::FxHashMap;

mod bytes;
mod fade;
pub(crate) const STATUS_EXIT: f32 = fade::FADE_OUT;
mod handoff;
mod landings;
mod heading;
mod ops;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[doc(hidden)]
pub mod split_bridge;
mod steady;
mod sweep;
pub use fade::{Fade, Fades};
use fade::{WakeEvent, WakeState, apply_wake};
pub use handoff::{Handoff, LandingOwner};
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub use handoff::row_owner;
use handoff::TurnInfoCache;
pub(crate) use steady::{Steady, Timing};
pub(crate) use heading::walk_trailing_thoughts;
pub(crate) use fade::Activity;
pub use heading::{
    LiveThoughts, STAGGER as HEADING_STAGGER, heading_row, heading_row_edge, heading_row_with,
    live_thoughts, reasoning_heading,
};
pub(crate) use sweep::reveal;
pub use sweep::{Band, Run, band, colors, shimmer, width};
use sweep::{band_of, finishing, pass_phase, sheen, sheen_slide};

use rune::{El, text};

use crate::TimelineHost;
use crate::run_state::{LiveActivity, SessionRunState};
use crate::knobs::WORKING_INTENSITY;
use crate::palette::Pal;
use crate::style::{UI, UI_MED};

#[derive(Default)]
pub struct Working {
    /// When each session's current run started, on the app clock: a session listed is live.
    since: FxHashMap<String, f64>,
    /// A label in place of "Working" (the storybook's L).
    label: Option<&'static str>,
    /// The sweep across a change of label.
    relabeled: Relabel,
    /// The active session's status words while it runs, as [`sync`] last saw them: when they
    /// change mid-run ("Working" to "Waiting for shell"), the sweep's pass finishes over them.
    shown: Option<(String, &'static str)>,
    /// Working's words and Interrupted fading on the active session's last lane.
    pub fades: Fades,
    /// The active session's status line held steady over a run's quick back-and-forth.
    /// Interior-mutable so suppressed sub-settle blips arm their wake timer without dirtying
    /// `Tracked<Working>`; visible transitions still write through `working_state_mut` in `sync`.
    pub(crate) steady: std::cell::RefCell<Steady>,
    /// Synchronized turn-end handoff state for the active session's last lane.
    handoff: Handoff,
    landings: landings::Landings,
    /// Last live activity seen on the active session while settling, so `Handoff::Settling`
    /// never flashes `"Working"` while the reply lands.
    last_activity: Option<(String, LiveActivity)>,
    /// Non-invalidating snapshot of the latest poll/callback app clock so fade exits and
    /// remounted sweeps always start from the current frame time without reading `s.clock()`
    /// (`Tracked<f64>`) inside view memos.
    poll_clock: std::cell::Cell<f64>,
    /// Explicit armed timer state for this instance's keyed wake on the app clock.
    wake: std::cell::Cell<WakeState>,
    pub(crate) retry_wake: crate::line_reveal::wake::WakeCell,
    /// Last retry `(attempt, at_ms, countdown_secs)` drawn on this window's open session (`turn_errors::poll`).
    pub(crate) retry_shown: Option<(u32, i64, i64)>,
    /// Monotonic counter incremented on global `relabel` transitions.
    transitions: u64,
    /// Per-session transition counters so background streaming never invalidates another tab's tail.
    session_transitions: FxHashMap<String, u64>,
    /// Non-invalidating cache of the active turn's `(run_key, reply_id)`, keyed by
    /// `(transcript_source_id, session, transcript_version, revert)`.
    turn_cache: std::cell::RefCell<Option<TurnInfoCache>>,
    /// Cached `Timing` (`STATUS_SETTLE`, `STATUS_DWELL`) keyed by host-supplied knobs identity
    /// and version so steady frames do zero `Knobs` map lookups.
    timing_cache: std::cell::Cell<Option<CachedTiming>>,
    /// Cached `Steady::due(timing)` app-clock deadline kept in sync by `step_steady` and
    /// `sync_knobs_version`, letting `has_due_timer`, `idle_tick`, and `arm` read in O(1).
    steady_due: std::cell::Cell<Option<f64>>,
}

#[derive(Clone, Copy)]
struct CachedTiming {
    knobs_key: (u64, u64),
    timing: Timing,
}

/// The sweep across a change of the label's words (Kit's design: Desktop's `TextShimmer` starts
/// a new text's sweep afresh, `text-shimmer/machine.ts` has no such phase).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Relabel {
    #[default]
    Steady,
    /// The words changed from `old` at `at` on the app clock: the sweep's pass then under way
    /// carries on from where it was ([`finish_pass`]) until it ends. `band` is the rest of that
    /// pass once the words changed again within it, set from where the band was then; `None`
    /// finishes the pass `old` was in over whatever words show.
    Finishing { old: &'static str, at: f64, band: Option<Band> },
}

/// What a working session waits on the user for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Waiting {
    Approval,
    Answer,
}

/// Whether `session` waits on a permission: a running call may not have started yet.
pub(crate) fn awaiting_approval<S: TimelineHost>(s: &S, session: &str) -> bool {
    s.session_waiting(session) == Some(Waiting::Approval)
}

/// The status line's words under a working turn (`timeline-next/status.ts`'s `timelineStatus`,
/// [`LiveActivity::words`]): the host's while it starts the session, then the storybook's label
/// (its L), then the activity's as [`Steady`] holds it.
#[inline]
pub fn status<S: TimelineHost>(s: &S, run: SessionRunState) -> &'static str {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { ops::status(s, run) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        match run.activity() {
            Some(LiveActivity::Preparing(words)) => words,
            activity => s.working_state().label.unwrap_or_else(|| {
                activity.map_or(opencode_i18n::t!("session.timeline.status.working"), LiveActivity::words)
            }),
        }
    }
}

/// Whether the running turn ends in thoughts (`message-timeline.tsx:495-500` `liveThought`): the
/// thought the model is writing, or the finished thoughts the turn ends on while nothing else
/// shows after them (`turns::fold_with`, anomalyco/opencode#66349). Where thoughts group, the
/// tail's status line reads Thinking; where they stand apart, their row stands in for it. For a
/// session that is busy: read from the turn's last parts, never a fold of the turn, as each poll
/// asks.
#[inline]
pub fn thinking<S: TimelineHost>(s: &S, session: &str) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { ops::thinking(s, session) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::thinking(s, session) }
}

/// The owner of reply text row `row_key` (`message_id`'s `part`) when it is the turn's last
/// top-level `TurnText` row. `None` for every other row.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub fn row_owner<S: TimelineHost>(s: &S, session: &str, row_key: &str, message_id: &str, part: usize) -> Option<LandingOwner> {
    split_bridge::row_owner(s, session, row_key, message_id, part)
}

impl Working {
    /// Current poll/callback app clock, readable during view without subscribing to 60 Hz `clock`.
    pub fn poll_clock(&self) -> f64 {
        self.poll_clock.get()
    }

    /// Refreshes cached `Timing` and `steady_due` when the host's knobs identity/version moves
    /// (O(1) integer compare on steady frames; zero `Knobs` map lookups when unchanged).
    #[inline]
    pub fn sync_knobs_version(&self, knobs_key: (u64, u64), knobs: &rune_knobs::Knobs) {
        if self.timing_cache.get().is_some_and(|c| c.knobs_key == knobs_key) { return; }
        let timing = Timing::of(knobs);
        self.timing_cache.set(Some(CachedTiming { knobs_key, timing }));
        self.steady_due.set(self.steady.borrow().due(timing));
    }

    #[inline]
    fn timing_for(&self, knobs: &rune_knobs::Knobs) -> Timing {
        self.timing_cache.get().map_or_else(|| Timing::of(knobs), |c| c.timing)
    }

    /// Monotonic generation of `Working` state transitions.
    pub fn transition_gen(&self) -> u64 { self.transitions }

    #[inline]
    fn bump_session(&mut self, sid: &str) {
        landings::bump_map(&mut self.session_transitions, sid);
    }

    /// Per-session transition generation isolated from unrelated streaming sessions.
    #[inline]
    pub fn transition_gen_for(&self, session: &str) -> u64 {
        self.transitions.wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ self.session_transitions.get(session).copied().unwrap_or(0)
    }

    /// A past transition still needs cleanup, but can't keep a settled row on Live tracks.
    pub fn has_session_data(&self, session: &str) -> bool {
        self.session_transitions.contains_key(session)
            || self.has_session_state(session)
            || self.fades.has_session(session)
    }

    pub fn has_session_state(&self, session: &str) -> bool {
        self.since.contains_key(session) || self.landings.has_session(session)
    }

    pub fn forget_session(&mut self, session: &str) {
        self.fades.retain_sessions(&|id| id != session);
        self.landings.retain(|id| id != session);
        self.session_transitions.remove(session);
        self.since.remove(session);
        if self.session_transitions.is_empty() {
            self.session_transitions.shrink_to_fit();
        }
    }

    pub fn has_prunable_sessions(&self, keep: &dyn Fn(&str) -> bool) -> bool {
        self.session_transitions.keys().any(|s| !keep(s))
            || self.landings.has_prunable(keep)
            || self.fades.has_prunable_sessions(keep)
    }

    pub fn retain_sessions(&mut self, keep: &dyn Fn(&str) -> bool) {
        let _ = self.fades.retain_sessions(keep);
        self.landings.retain(keep);
        let before = self.session_transitions.len();
        self.session_transitions.retain(|s, _| keep(s));
        if self.session_transitions.is_empty() {
            self.session_transitions.shrink_to_fit();
        } else if self.session_transitions.len() < before
            && self.session_transitions.capacity() > self.session_transitions.len().max(4).saturating_mul(2)
        {
            self.session_transitions.shrink_to(self.session_transitions.len());
        }
    }

    /// Narrow per-session stamp covering every `Working` field visible to `session`'s timeline.
    pub fn session_stamp(&self, session: &str) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        let is_shown = self.shown.as_ref().is_some_and(|(s, _)| s == session);
        let handoff = match &self.handoff {
            Handoff::Active { session: s, run_key } if s == session => (1u8, run_key.as_str(), ""),
            Handoff::Settling { owner, .. } if owner.session == session => (2u8, owner.run_key.as_str(), owner.row_key.as_str()),
            Handoff::Settled { session: s, run_key } if s == session => (3u8, run_key.as_str(), ""),
            _ => (0u8, "", ""),
        };
        (
            self.since.get(session).map(|t| t.to_bits()),
            self.label,
            self.transition_gen_for(session),
            is_shown.then(|| self.shown.as_ref().map(|(_, w)| *w)),
            is_shown.then_some(matches!(self.relabeled, Relabel::Finishing { .. })),
            is_shown.then_some(self.retry_shown),
            self.last_activity.as_ref().filter(|(s, _)| s == session).map(|(_, a)| *a),
            handoff,
            self.steady.borrow().session_stamp(session),
            self.fades.session_stamp(session),
            self.landings.session_stamp(session),
        )
            .hash(&mut h);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        split_bridge::held_turn_stamp(session).hash(&mut h);
        h.finish()
    }

    pub fn label(&self) -> &'static str {
        self.label.unwrap_or(opencode_i18n::t!("session.timeline.status.working"))
    }
    /// When `session`'s run started, while the host counts it live; the sweep keeps its rhythm
    /// from then.
    pub fn since(&self, session: &str) -> Option<f64> {
        self.since.get(session).copied()
    }
    /// Shows `label` from `now` on (app clock).
    pub fn relabel(&mut self, label: &'static str, now: f64) {
        if self.relabeled == Relabel::Steady {
            self.relabeled = Relabel::Finishing { old: self.label(), at: now, band: None };
        }
        self.label = Some(label);
        self.poll_clock.set(now);
        self.transitions = self.transitions.wrapping_add(1);
    }
    /// True while `(session, run_key)` is waiting on `El::on_growth_settled` after stream end.
    pub fn is_settling(&self, session: &str, run_key: &str) -> bool {
        let settling = matches!(&self.handoff, Handoff::Settling { owner, .. } if owner.session == session && owner.run_key == run_key);
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { settling || split_bridge::is_holding_turn(session, run_key) }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { settling }
    }
    /// Last live activity seen for `session`, preserved across `Handoff::Settling`.
    pub fn settling_activity(&self, session: &str) -> Option<LiveActivity> {
        self.last_activity.as_ref().and_then(|(s, a)| (s == session).then_some(*a))
    }
}

/// Called from `El::on_growth_settled_tx` on the exact frame the reply row that owns the
/// handoff finishes landing. An unrelated streaming row's completion releases nothing.
#[inline]
pub fn on_growth_settled_row<S: TimelineHost>(s: &mut S, tx: &mut rune::Tx, owner: LandingOwner) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { ops::on_growth_settled_row(s, tx, &owner); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::on_growth_settled_row(s, tx, owner); }
}

struct SyncUpdate {
    active_sid: Option<String>, active_has_prose: bool, thought_row: bool, steady_changed: bool,
    handoff: Option<Handoff>, shown: Option<Option<(String, &'static str)>>,
    relabel: Option<Relabel>, next_activity: Option<Option<(String, LiveActivity)>>,
    ended_sessions: Vec<String>, started_sessions: Vec<String>,
}

#[inline(never)]
fn steady_due_cached(w: &Working) -> Option<Option<f64>> {
    if w.timing_cache.get().is_some() { return Some(w.steady_due.get()); }
    if matches!(*w.steady.borrow(), Steady::Settling { .. }) { None } else { Some(None) }
}

#[inline(never)]
fn has_due_armed(w: &Working, now: f64) -> bool {
    matches!(w.wake.get(), WakeState::Armed { due, fade_check, .. } if now + 1e-6 >= due || fade_check.is_some_and(|u| now + 1e-6 >= u))
}

#[inline(never)]
fn has_due_state(w: &Working, now: f64) -> bool { w.settle_deadline().is_some_and(|d| now >= d) || w.fades.due(now) }

/// True when any `Working` timer or handoff deadline (armed wake, steady label dwell, turn-end
/// settle, fade exit, finishing sweep pass, resting landing, or row label settle) is due at `now`.
#[inline]
pub fn has_due_timer<S: TimelineHost>(s: &S, now: f64) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { ops::has_due_timer(s, now) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::has_due_timer(s, now) }
}

#[inline(never)]
fn idle_tick_settles(w: &Working) -> (Option<f64>, Option<f64>) { (w.settle_deadline(), crate::turns::next_settle_due()) }

#[inline(never)]
fn idle_tick_arm(w: &Working, clock: f64, dues: [Option<f64>; 5], tx: &mut rune::Tx) -> bool { arm_due(w, clock, min_due(dues), None, tx); true }

/// Fast path when all host state inputs to [`sync`] are unchanged: updates `poll_clock`, arms
/// `tx` for pending timers, and returns `true` when no deadline or post-turn drip drain is due.
#[inline]
pub fn idle_tick<S: TimelineHost>(s: &S, tx: &mut rune::Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { ops::idle_tick(s, tx) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::idle_tick(s, tx) }
}

/// Like [`sync`], when the host already verified that no tracked session's liveness changed.
#[inline]
pub fn sync_active<S: TimelineHost>(s: &mut S, tx: &mut rune::Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { ops::sync_with(s, tx, false) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::sync_with(s, tx, false) }
}

/// After the frame's events: starts the clock of each run that began and drops those that
/// ended, and ends a pass a new label interrupted once it's over. True when what's drawn
/// changed. It asks `tx` to wake when a fade finishes leaving, a finishing pass ends, or the
/// status line's waiting activity may show, so none waits on input that never comes.
#[inline]
pub fn sync<S: TimelineHost>(s: &mut S, tx: &mut rune::Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { ops::sync_with(s, tx, true) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::sync_with(s, tx, true) }
}

struct SyncApplyCtx<'a> { clock: f64, active_now: Option<&'a str>, relabel_period: Option<f64>, flags: [bool; 4] }

#[inline(never)]
fn apply_sync_update(working: &mut Working, update: SyncUpdate, ctx: SyncApplyCtx<'_>) -> (bool, bool) {
    let [sealed, settled_offscreen, labels_settled, landing_acked] = ctx.flags;
    let (clock, active_sid) = (ctx.clock, update.active_sid);
    let handoff_changed = update.handoff.is_some() || sealed;
    let fades_settled = working.fades.settle(clock);
    let mut may_start_fade = update.shown.is_some() || update.steady_changed || handoff_changed || update.next_activity.is_some();
    if let Some(handoff) = update.handoff { working.handoff = handoff; }
    if let Some(shown) = update.shown { working.shown = shown; }
    if let Some(next_activity) = update.next_activity { working.last_activity = next_activity; }
    let mut active_changed = may_start_fade || fades_settled || labels_settled || landing_acked;
    let mut changed = active_changed;
    if settled_offscreen && let Handoff::Settled { ref session, ref run_key } = working.handoff {
        let tk = format!("{session}\u{0}{run_key}");
        working.fades.working.show(&tk, false, clock, true);
        working.fades.footer.show(&tk, update.active_has_prose, clock, true);
    }
    if let Some(next) = update.relabel { active_changed |= working.relabeled != next; working.relabeled = next; }
    let prev_active_since = active_sid.as_deref().and_then(|id| working.since.get(id).copied());
    if !update.ended_sessions.is_empty() || !update.started_sessions.is_empty() {
        for id in &update.ended_sessions { working.since.remove(id); working.bump_session(id); }
        for id in update.started_sessions { working.bump_session(&id); working.since.entry(id).or_insert(clock); }
        (changed, may_start_fade) = (true, true);
    }
    let finished_end = match working.relabeled {
        Relabel::Finishing { at, .. } => Some(match (ctx.active_now.and_then(|id| working.since.get(id).copied()), ctx.relabel_period) {
            (Some(since), Some(period)) => since + (((at - since) / period).floor() + 1.0) * period,
            _ => f64::NEG_INFINITY,
        }),
        Relabel::Steady => None,
    };
    if let Some(end) = finished_end.filter(|&end| clock >= end) {
        if let Some(id) = ctx.active_now.filter(|_| end.is_finite()) { working.since.insert(id.to_owned(), clock); }
        working.relabeled = Relabel::Steady;
        (active_changed, changed, may_start_fade) = (true, true, true);
    }
    active_changed |= active_sid.as_deref().and_then(|id| working.since.get(id).copied()) != prev_active_since;
    working.poll_clock.set(clock);
    if active_changed {
        if let Some(sid) = active_sid.as_deref() { working.bump_session(sid); } else { working.transitions = working.transitions.wrapping_add(1); }
    }
    (changed, may_start_fade)
}

#[inline]
fn min_due(vals: [Option<f64>; 5]) -> Option<f64> {
    vals.into_iter().flatten().filter(|d| !d.is_nan() && *d < f64::INFINITY).reduce(f64::min)
}

fn arm_due(w: &Working, clock: f64, due: Option<f64>, fade_due: Option<f64>, tx: &mut rune::Tx) {
    if fade_due.is_none() {
        let matched = match (w.wake.get(), due) {
            (WakeState::Disarmed, None) => true,
            (WakeState::Armed { due: armed, fade_check: None, .. }, Some(next)) => {
                armed > clock + 1e-6 && (armed - next.max(clock)).abs() <= 1e-6
            }
            (WakeState::Armed { due: armed, fade_check: Some(fc), .. }, due) if clock + 1e-6 < fc => {
                let target = due.map_or(fc, |d| d.min(fc));
                armed > clock + 1e-6 && (armed - target.max(clock)).abs() <= 1e-6
            }
            _ => false,
        };
        if matched {
            return;
        }
    }
    apply_wake(&w.wake, WakeEvent::Sync { now: clock, due, fade_due }, tx);
}

#[inline(never)]
fn row_with_face(p: &Pal, live: bool, roll_quiet: bool, shimmer_quiet: bool, words: &'static str, drum_key: Option<&str>, face: &dyn Fn(&str, bool) -> El) -> El {
    let font = if live && shimmer_quiet { UI_MED } else { UI };
    let Some(key) = drum_key else {
        let w = rune::text::measure(words, &[], font, None).0;
        let child = face(words, true);
        let child = if cfg!(not(target_arch = "wasm32")) { child.a11y_hidden() } else { child };
        let slot = rune::row().w(w).h(LINE).center_y().child(child);
        return if words.trim().is_empty() {
            slot.a11y_hidden()
        } else {
            slot.role("text").label_static(words).a11y_value(words)
        };
    };
    // Each face keeps a stable key (`{key}.f{p}`): outgoing faces retain their synchronized
    // shimmer as they roll through the top mask instead of flashing dark on frame 0.
    opencode_ui::drum::Drum::new(format!("status/{key}"), words, font, p.muted).reduced(roll_quiet).face(face).build()
}

/// The label alone, as wide as its `words`, as Desktop's Working is. Hidden, it is drawn still:
/// its loops would keep waking frames. On the active session's last lane (`morph`) new words
/// take its one slot once the old are out ([`WordMorph`]), so it changes width only out of sight.
#[inline]
pub fn row<S: TimelineHost>(s: &S, p: &Pal, session: &str, live: bool, words: &'static str, drum_key: Option<&str>) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { row_impl(s, p, session, live, words, drum_key) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split_bridge::row(s, p, session, live, words, drum_key) }
}

#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn row_impl<S: TimelineHost>(s: &S, p: &Pal, session: &str, live: bool, words: &'static str, drum_key: Option<&str>) -> El {
    let roll_quiet = s.reduced_motion() || s.software_decorative_reduced();
    let shimmer_quiet = s.software_decorative_reduced();
    row_with_face(p, live, roll_quiet, shimmer_quiet, words, drum_key, &|w, is_live| label_str(s, p, session, live, is_live, w))
}

/// Desktop's Working lane under a turn (`h-9 pt-3`): its row is the bottom 24 of 36.
/// Official's `StatusLane` (`timeline-next.css:523-541`) lays the 16 pt label flush at its top
/// gap without the extra 4 pt centering of a 24 pt box (`LANE_TEXT_TOP`).
pub const LANE_PAD: f32 = 12.0;
pub const LANE_TEXT_TOP: f32 = 11.0;
pub const H: f32 = 24.0;
pub const LANE: f32 = LANE_PAD + H;
/// The status line's height (`--line-height-compact`).
pub const LINE: f32 = 16.0;
/// Room remaining below the 16 pt status line inside `LANE` (36 - 11 - 16 = 9 pt).
pub const LANE_TEXT_BOTTOM: f32 = LANE - LANE_TEXT_TOP - LINE;
/// What the lane keeps under a live thought row standing in for it: that row's trigger leaves only
/// `TRIGGER_INSET` below its words, so the rows above would move 3 pt on each Working/Thinking swap.
pub(crate) const LANE_UNDER_THOUGHT: f32 = LANE_TEXT_BOTTOM - crate::style::TRIGGER_INSET;
/// The lane's row (`timeline-status-lane`: flex, centred, 8 apart): the status line and what
/// sits beside it, the background hint's 24 pt button centred on the line and reaching 4 past it.
pub const ROW_TOP: f32 = LANE_TEXT_TOP - (H - LINE) / 2.0;

/// Desktop's reply Copy in that lane (`text-part-copy-wrapper`): a 20 pt square holding a 14 pt
/// glyph in its middle, 8 pt under the reply's last line, pulled 2 pt toward the text edge when
/// it leads the footer (`message-part.css:607-609`, `margin-inline-start: -2px`).
pub const COPY: f32 = 20.0;
pub const COPY_GLYPH: f32 = 14.0;
pub const COPY_AT: (f32, f32) = (-2.0, 8.0);

#[inline(never)]
fn label_base(p: &Pal, words: &str, on: bool, is_live: bool, quiet: bool) -> (El, rune::TextStyle) {
    let (weak, strong) = colors(p);
    let (font, ink) = if on && is_live && quiet { (UI_MED, strong) } else if on { (UI, weak) } else { (UI, p.muted) };
    (rune::row().key("label").w_full().h(LINE).child(text(words.to_owned()).key("a").font(font).color(ink)), font)
}

#[inline(never)]
fn finishing_pass_for(words: &str, since: Option<f64>, relabeled: Relabel, old_band: Option<Band>) -> Option<(Band, f64, f32, f64)> {
    let (Relabel::Finishing { at, band, .. }, Some(was)) = (relabeled, old_band) else { return None };
    let origin = since?;
    let pass = ((at - origin) / was.period).floor();
    let end = origin + (pass + 1.0) * was.period;
    Some((finishing(was, band, width(words), origin, at), at, pass_phase(at, origin, was.period), end - at))
}

#[inline(never)]
fn label_sheen_finishing(p: &Pal, base: El, font: rune::TextStyle, words: &str, fp: (Band, f64, f32, f64), opts: (bool, f32, f64)) -> El {
    let ((b, at, p_at, rem), (is_live, intensity, origin)) = (fp, opts);
    let (weak, strong) = colors(p);
    let lit = weak.mix(strong, intensity);
    if !rem.is_finite() || rem <= 1e-3 {
        return if is_live { base.child(sheen(Run { since: origin, now: origin }, words, font, lit, b)) } else { base };
    }
    let key = format!("sheen-fin-{:x}", at.to_bits());
    base.child(sheen_slide(&key, words, font, lit, Band { x0: b.x0 + p_at * (b.x1 - b.x0), period: rem, ..b }, 0.0, Some(1)))
}

#[inline(never)]
fn label_sheen_steady(p: &Pal, base: El, font: rune::TextStyle, words: &str, intensity: f32, origin: f64, word_band: Band) -> El {
    let (weak, strong) = colors(p);
    base.child(sheen(Run { since: origin, now: origin }, words, font, weak.mix(strong, intensity), word_band))
}

fn label_str<S: TimelineHost>(s: &S, p: &Pal, session: &str, on: bool, is_live: bool, words: &str) -> El {
    let quiet = s.software_decorative_reduced();
    let (base, font) = label_base(p, words, on, is_live, quiet);
    if !on || words.is_empty() || quiet { return base; }
    let wstate = s.working_state();
    let since = wstate.since.get(session).copied();
    let relabeled = if s.active_session_id() == Some(session) { wstate.relabeled } else { Relabel::Steady };
    let old_band = match relabeled { Relabel::Finishing { old, .. } => Some(band_of(s, old)), Relabel::Steady => None };
    let fp = finishing_pass_for(words, since, relabeled, old_band);
    if !is_live && fp.is_none() && since.is_some() { return base; }
    let intensity = s.knobs().get(&WORKING_INTENSITY);
    let origin = since.unwrap_or_default();
    if let Some(fp) = fp { return label_sheen_finishing(p, base, font, words, fp, (is_live, intensity, origin)); }
    label_sheen_steady(p, base, font, words, intensity, origin, band_of(s, words))
}
