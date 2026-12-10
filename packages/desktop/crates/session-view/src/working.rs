//! The Working row under a running turn: Desktop's label, with a smooth sweep
//! of light across the words, tuned by the Working knobs (⌥⇧⌘K, Working).
//!
//! The sweep is loops the renderer runs by itself, so nothing lays out again per frame. Its
//! rhythm is keyed to the run rather than to when a node mounted: [`sync`] notes when each
//! session's run started, and a loop that mounts mid-run waits for its place (a slide's
//! `delay`). A new label keeps the same nodes (the drum's live face keeps one key), so their
//! loops carry on at the same phase (`LoopTrack::retime`) and the light never goes dark.
//!
//! Under Reduce Motion the label stands still: Rune holds an endless slide at its midpoint
//! (`LoopTrack::offset`), which would leave the light parked mid-word.
//!
//! The active session's last lane fades Working and Interrupted on [`Fade`] tracks: what the
//! server brings lands in a commit no input caused, which mounts and unmounts at once. Its
//! words change in one slot ([`WordMorph`]), and only once the run has read steady a moment
//! ([`Steady`]), so calls and thoughts back to back don't flap the line.

use std::collections::HashMap;

mod fade;
mod heading;
mod steady;
pub use fade::{Fade, Fades};
pub(crate) use steady::{Steady, Timing};
pub use heading::{STAGGER as HEADING_STAGGER, heading_row, heading_row_edge, heading_row_with, reasoning_heading};

use rune::{Color, Easing, El, LoopSpec, TextStyle, el, text};

use crate::TimelineHost;
use crate::run_state::{LiveActivity, SessionRunState};
use crate::knobs::{
    WORKING_BAND, WORKING_DIRECTION, WORKING_INTENSITY, WORKING_PACE, WORKING_PAUSE, WORKING_PERIOD, WORKING_SOFTNESS, WORKING_SPEED, WORKING_UNIT,
    secs,
};
use crate::palette::Pal;
use crate::style::{UI, UI_MED};

/// Explicit turn-end handoff state machine synchronizing `Working -> Copy` with the streaming
/// reply row's `GrowTrack` visual landing (`El::on_growth_settled`), capped at 280 ms.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Handoff {
    #[default]
    Idle,
    /// Turn is actively running or Adaptive Drip is still draining buffered bytes.
    Active { session: String, run_key: String, saw_reply: bool },
    /// Server & Drip finished; waiting for `El::on_growth_settled` (max 280 ms safety cap) so
    /// `Working -> Copy` runs on a completely still frame.
    Settling { session: String, run_key: String, deadline: f64 },
    /// Visual ink landed (or unpinned / Esc / Reduced Motion / tool-only bypassed settling).
    Settled { session: String, run_key: String },
}

/// Hard upper bound (seconds) waiting for `El::on_growth_settled` before releasing `Copy`.
const SETTLE_CAP: f64 = 0.28;

#[derive(Default)]
pub struct Working {
    /// When each session's current run started, on the app clock: a session listed is live.
    since: HashMap<String, f64>,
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
    /// Last live activity seen on the active session while settling, so `Handoff::Settling`
    /// never flashes `"Working"` during the 280 ms settle window.
    last_activity: Option<(String, LiveActivity)>,
    /// Non-invalidating snapshot of the latest poll/callback app clock so fade exits and
    /// remounted sweeps always start from the current frame time without reading `s.clock()`
    /// (`Tracked<f64>`) inside view memos.
    poll_clock: std::cell::Cell<f64>,
    /// Last armed `tx.wake_after` deadline on the app clock (deduplicates repeated polls).
    wake_due: std::cell::Cell<Option<f64>>,
    /// Last retry `(attempt, at_ms, countdown_secs)` drawn on this window's open session (`turn_errors::poll`).
    pub(crate) retry_shown: Option<(u32, i64, i64)>,
    /// Monotonic counter incremented whenever the active session's `Working` state transitions
    /// (`sync`, `relabel`, `on_growth_settled`).
    transitions: u64,
    /// Non-invalidating cache of the active turn's `(run_key, reply_id)`, keyed by
    /// `(transcript_source_id, session, transcript_version, revert)`.
    turn_cache: std::cell::RefCell<Option<TurnInfoCache>>,
}

type TurnInfo = (String, Option<String>);
struct TurnInfoCache {
    source_id: u64,
    session: String,
    version: u64,
    revert: Option<String>,
    info: Option<TurnInfo>,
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

/// The status line's words under a working turn (`timeline-next/status.ts`'s `timelineStatus`,
/// [`LiveActivity::words`]): the host's while it starts the session, then the storybook's label
/// (its L), then the activity's as [`Steady`] holds it. The subagent wait is this app's own:
/// official's status line goes with its session's own run, and here a session whose subagents
/// still run stays live under it (`TimelineHost::is_session_live`), where Working read as the
/// model thinking while nothing in the session itself ran.
pub fn status<S: TimelineHost>(s: &S, run: SessionRunState) -> &'static str {
    match run.activity() {
        Some(LiveActivity::Preparing(words)) => words,
        activity => s.working_state().label.unwrap_or_else(|| activity.map_or(opencode_i18n::t!("session.timeline.status.working"), LiveActivity::words)),
    }
}

/// Whether the running turn ends in thoughts (`message-timeline.tsx:495-500` `liveThought`): the
/// thought the model is writing, or the finished thoughts the turn ends on while nothing else
/// shows after them (`turns::fold_with`, anomalyco/opencode#66349). Where thoughts group, the
/// tail's status line reads Thinking; where they stand apart, their row stands in for it. For a
/// session that is busy: read from the turn's last parts, never a fold of the turn, as each poll
/// asks.
pub fn thinking<S: TimelineHost>(s: &S, session: &str) -> bool {
    let detail = s.timeline_detail();
    if detail.placement(crate::detail::Category::Thinking) == crate::detail::Placement::Hidden {
        return false;
    }
    if s.session_revert(session).is_some() || s.subagents_awaited(session) > 0 {
        return false;
    }
    let executing = s.is_session_executing(session);
    s.with_transcript(session, |t| crate::turns::ends_in_thought(&t.messages, &detail, executing)) == Some(true)
}

/// Trailing live reasoning parts of the active turn (`packages/session-ui/src/timeline-next/projection.ts`:
/// `trailingThoughts`, `TimelineRow.Thinking`), owned by `TurnTail` when `Category::Thinking` is
/// `Placement::Grouped` so clicking `Thinking <heading>` expands the live thoughts in place under
/// the same disclosure key (`r-{msg}-{ordinal}`) they keep once settled.
pub struct LiveThoughts<'a> {
    pub key: String,
    pub parts: Vec<crate::style::ThoughtPart<'a>>,
    pub heading: Option<String>,
    pub has_details: bool,
}

/// Walks consecutive trailing reasoning parts of the active unended run at the end of `messages`
/// in reverse (`(msg_id, ordinal, body, streaming)`), without allocating, while `keep_going`
/// returns `true`. Returns `true` when `keep_going` stopped early. Only the latest step must
/// still be live (`a.completed.is_none() || executing`); earlier unhalted steps in the same
/// trailing thought run stay part of it (`turns::take_tail`).
pub(crate) fn walk_trailing_thoughts<'a>(
    messages: &'a [opencode_kit::model::Message],
    detail: &crate::detail::Detail,
    executing: bool,
    mut keep_going: impl FnMut(&'a str, usize, &'a str, bool) -> bool,
) -> bool {
    use opencode_kit::model::{Message, NoticeKind, Part};
    let mut saw_live = false;
    for m in messages.iter().rev() {
        let a = match m {
            Message::Assistant(a) => a,
            Message::Notice(n) if n.kind != NoticeKind::Idle && (crate::detail::notice_placement(n, detail) == crate::detail::Placement::Hidden || crate::timeline::echoes_user_shell(n, messages)) => continue,
            _ => break,
        };
        if crate::turns::step_halted(a) || (!saw_live && a.completed.is_some() && !executing) {
            break;
        }
        saw_live = true;
        let mut ordinal = None;
        for part in a.parts.iter().rev() {
            match part {
                Part::Text { text } if text.trim().is_empty() => {}
                Part::Reasoning { text, completed, .. } => {
                    let ord = ordinal.get_or_insert_with(|| a.parts.iter().filter(|p| matches!(p, Part::Reasoning { .. })).count());
                    *ord = ord.saturating_sub(1);
                    if !keep_going(&a.id, *ord, text.as_str(), completed.is_none()) {
                        return true;
                    }
                }
                Part::Tool(t)
                    if crate::activity::rules::rule_summary(&t.name, t.payload.summary()).hidden
                        || (crate::activity::rules::stopped_summary(&t.status, t.payload.summary()) && t.payload.summary().input.empty_input) => {}
                _ => return false,
            }
        }
    }
    false
}

/// Collects the consecutive trailing reasoning parts of the active unended run at the end of
/// `messages`, matching `turns::ends_in_thought` and `turns::fold_with_flags`.
pub fn live_thoughts<'a>(messages: &'a [opencode_kit::model::Message], detail: &crate::detail::Detail, executing: bool) -> Option<LiveThoughts<'a>> {
    let mut found: Vec<(&'a str, usize, &'a str, bool)> = Vec::new();
    walk_trailing_thoughts(messages, detail, executing, |msg, ord, body, streaming| {
        found.push((msg, ord, body, streaming));
        true
    });
    if found.is_empty() {
        return None;
    }
    found.reverse();
    let has_details = found.iter().any(|(_, _, body, _)| !body.trim().is_empty());
    let (msg, idx, _, _) = found.iter().copied().find(|(_, _, body, _)| !body.trim().is_empty()).unwrap_or(found[0]);
    let parts: Vec<crate::style::ThoughtPart<'a>> = found
        .into_iter()
        .filter(|(_, _, body, streaming)| !has_details || *streaming || !body.trim().is_empty())
        .map(|(_, _, body, streaming)| crate::style::ThoughtPart { body, streaming })
        .collect();
    let heading = parts.iter().rev().find_map(|p| reasoning_heading(p.body));
    Some(LiveThoughts { key: format!("r-{msg}-{idx}"), parts, heading, has_details })
}

impl Working {
    /// Current poll/callback app clock, readable during view without subscribing to 60 Hz `clock`.
    pub fn poll_clock(&self) -> f64 {
        self.poll_clock.get()
    }

    /// Monotonic generation of `Working` state transitions.
    pub fn transition_gen(&self) -> u64 {
        self.transitions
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
        matches!(&self.handoff, Handoff::Settling { session: s, run_key: r, .. } if s == session && r == run_key)
    }
    /// Last live activity seen for `session`, preserved across `Handoff::Settling`.
    pub fn settling_activity(&self, session: &str) -> Option<LiveActivity> {
        self.last_activity.as_ref().and_then(|(s, a)| (s == session).then_some(*a))
    }
}

/// Called from `El::on_growth_settled_tx` on the exact frame a streaming reply row's `GrowTrack`
/// finishes landing and its bottom feather reaches 0. Releases `Handoff::Settling -> Settled`.
pub fn on_growth_settled<S: TimelineHost>(s: &mut S, tx: &mut rune::Tx) {
    let should_release = matches!(s.working_state().handoff, Handoff::Settling { .. });
    if !should_release {
        return;
    }
    let clock = s.clock();
    let w = s.working_state_mut();
    w.poll_clock.set(clock);
    if let Handoff::Settling { session, run_key, .. } = std::mem::take(&mut w.handoff) {
        w.handoff = Handoff::Settled { session, run_key };
        w.transitions = w.transitions.wrapping_add(1);
        tx.wake_after(std::time::Duration::from_secs_f64(f64::from(fade::FADE_OUT)));
    }
}

/// Active turn's `(run_key, reply_id)` for synchronizing `Handoff` in `working::sync`.
fn active_turn_info<S: TimelineHost>(s: &S, session: &str) -> Option<TurnInfo> {
    let revert = s.session_revert(session);
    s.with_transcript(session, |t| {
        let vis = &t.messages[..t.visible_len(revert)];
        let last_user = vis.iter().rposition(|m| matches!(m, opencode_kit::model::Message::User { .. }))?;
        let idle = vis[..last_user]
            .iter()
            .rposition(|m| matches!(m, opencode_kit::model::Message::Notice(n) if n.kind == opencode_kit::model::NoticeKind::Idle))
            .map_or(0, |i| i + 1);
        let run_start = (idle..=last_user).find(|&i| matches!(vis[i], opencode_kit::model::Message::User { .. })).unwrap_or(last_user);
        let run_key = vis[run_start].id().to_owned();
        let reply_id = vis[last_user + 1..].iter().rev().find_map(|m| match m {
            opencode_kit::model::Message::Assistant(a)
                if a.parts.iter().any(|p| matches!(p, opencode_kit::model::Part::Text { text } if !text.trim().is_empty())) =>
            {
                Some(a.id.clone())
            }
            _ => None,
        });
        Some((run_key, reply_id))
    })
    .flatten()
}

/// Reads `active_turn_info` from `Working::turn_cache` when `(source_id, session, version, revert)`
/// matches, avoiding per-frame O(turn) scans and `String` clones. Unversioned hosts scan directly.
fn read_turn_info<S: TimelineHost, R>(s: &S, session: &str, f: impl FnOnce(Option<(&str, Option<&str>)>) -> R) -> R {
    let (source_id, revert) = (s.transcript_source_id(), s.session_revert(session));
    if let Some(version) = s.transcript_version(session) {
        let cache = &s.working_state().turn_cache;
        let hit = cache.borrow().as_ref().is_some_and(|c| {
            c.source_id == source_id && c.version == version && c.session == session && c.revert.as_deref() == revert
        });
        if !hit {
            let info = active_turn_info(s, session);
            *cache.borrow_mut() = Some(TurnInfoCache { source_id, session: session.to_owned(), version, revert: revert.map(str::to_owned), info });
        }
        let guard = cache.borrow();
        return f(guard.as_ref().and_then(|c| c.info.as_ref()).map(|(rk, r)| (rk.as_str(), r.as_deref())));
    }
    let info = active_turn_info(s, session);
    f(info.as_ref().map(|(rk, r)| (rk.as_str(), r.as_deref())))
}

enum HandoffNext<'a> { Keep, Idle, Active(&'a str, &'a str, bool), Settling(&'a str, &'a str, f64), Settled(&'a str, &'a str) }

struct SyncUpdate {
    active_sid: Option<String>,
    active_has_prose: bool,
    handoff: Option<Handoff>,
    shown: Option<Option<(String, &'static str)>>,
    relabel: Option<Relabel>,
    live_activity: Option<LiveActivity>,
}

fn eval_sync<S: TimelineHost>(
    s: &S, clock: f64, active_sid: Option<&str>, active_live: bool,
    turn_info: Option<(&str, Option<&str>)>, steady_changed: bool, check_tracked: bool,
) -> Option<SyncUpdate> {
    let w = s.working_state();
    let active_draining = active_sid.zip(turn_info.and_then(|(_, r)| r)).is_some_and(|(id, mid)| s.line_hold().is_draining(id, mid));
    let active_has_prose = turn_info.is_some_and(|(_, r)| r.is_some());
    let active_run = active_sid.filter(|_| active_live).map(|id| (id, s.run_state(id)));
    let raw = active_run.and_then(|(id, run)| {
        let separate = s.timeline_detail().placement(crate::detail::Category::Thinking) == crate::detail::Placement::Separate;
        // Where Thinking stands apart, `Block::Thought { live: true }` stands in for the status lane.
        (!(separate && run.activity() == Some(LiveActivity::Thinking))).then(|| (id, status(s, run)))
    });
    let handoff_next = match (&w.handoff, active_sid, turn_info) {
        (cur, Some(sid), Some((rk, r))) if active_live || active_draining => {
            if matches!(cur, Handoff::Active { session, run_key, saw_reply } if session == sid && run_key == rk && *saw_reply == r.is_some()) {
                HandoffNext::Keep
            } else { HandoffNext::Active(sid, rk, r.is_some()) }
        }
        (Handoff::Active { session, run_key, saw_reply }, Some(sid), Some((rk, r))) if session == sid && run_key == rk => {
            if (*saw_reply || r.is_some()) && s.ends().at_end(sid) && !s.is_session_stopped(sid) && !s.reduced_motion() {
                HandoffNext::Settling(sid, rk, clock + SETTLE_CAP)
            } else { HandoffNext::Settled(sid, rk) }
        }
        (Handoff::Settling { session, run_key, deadline }, Some(sid), Some((rk, _))) if session == sid && run_key == rk => {
            if clock >= *deadline || !s.ends().at_end(sid) || s.is_session_stopped(sid) || s.reduced_motion() {
                HandoffNext::Settled(sid, rk)
            } else { HandoffNext::Keep }
        }
        (Handoff::Settled { session, run_key }, Some(sid), Some((rk, _))) if session == sid && run_key == rk => HandoffNext::Keep,
        (Handoff::Idle, _, _) => HandoffNext::Keep,
        _ => HandoffNext::Idle,
    };
    let live_activity = active_run.and_then(|(_, run)| run.activity());
    let next_idle_or_settled = match handoff_next {
        HandoffNext::Keep => matches!(w.handoff, Handoff::Idle | Handoff::Settled { .. }),
        HandoffNext::Idle | HandoffNext::Settled(..) => true,
        HandoffNext::Active(..) | HandoffNext::Settling(..) => false,
    };
    let next_activity = match (active_sid, live_activity) {
        (Some(sid), Some(act)) => Some((sid, act)),
        _ if next_idle_or_settled => None,
        _ => w.last_activity.as_ref().map(|(sid, act)| (sid.as_str(), *act)),
    };
    let same_activity = w.last_activity.as_ref().map(|(sid, act)| (sid.as_str(), *act)) == next_activity;
    let words = raw;
    let same_words = w.shown.as_ref().map(|(a, x)| (a.as_str(), *x)) == words;
    let is_live = |id: &str| if active_sid == Some(id) { active_live } else { s.is_session_live(id) };
    let mut quiet = !steady_changed && same_words && same_activity && matches!(handoff_next, HandoffNext::Keep)
        && !w.fades.due(clock) && pass_end(s, w).is_none_or(|end| clock < end);
    if quiet && check_tracked {
        quiet = w.since.keys().all(|id| is_live(id));
        if quiet { s.for_each_tracked_session(|id| if quiet { quiet = w.since.contains_key(id) || !is_live(id); }); }
    }
    if quiet { return None; }
    // New words on the same run: the pass under way carries on from where it was rather than
    // the sweep starting afresh (`Relabel::Finishing`), so its light never jumps.
    let relabel = match (&w.shown, words) {
        (Some((a, old)), Some((b, new))) if a == b && old != &new => Some(relabeled(s, w, b, old, new, clock)),
        _ => None,
    };
    let handoff = match handoff_next {
        HandoffNext::Keep => None,
        HandoffNext::Idle => Some(Handoff::Idle),
        HandoffNext::Active(session, run_key, saw_reply) => Some(Handoff::Active { session: session.to_owned(), run_key: run_key.to_owned(), saw_reply }),
        HandoffNext::Settling(session, run_key, deadline) => Some(Handoff::Settling { session: session.to_owned(), run_key: run_key.to_owned(), deadline }),
        HandoffNext::Settled(session, run_key) => Some(Handoff::Settled { session: session.to_owned(), run_key: run_key.to_owned() }),
    };
    Some(SyncUpdate {
        active_sid: active_sid.map(str::to_owned),
        active_has_prose,
        handoff,
        shown: (!same_words).then(|| words.map(|(id, words)| (id.to_owned(), words))),
        relabel,
        live_activity,
    })
}

/// Fast path when all host state inputs to [`sync`] are unchanged: updates `poll_clock`, arms
/// `tx` for pending timers, and returns `true` when no deadline or post-turn drip drain is due.
pub fn idle_tick<S: TimelineHost>(s: &S, tx: &mut rune::Tx) -> bool {
    let (clock, w) = (s.clock(), s.working_state());
    w.poll_clock.set(clock);
    let active_live = s.active_session_id().is_some_and(|id| w.since.contains_key(id));
    let steady_due = w.steady.borrow().due(Timing::of(s.knobs())).is_some_and(|until| clock >= until);
    let due = steady_due
        || matches!(w.handoff, Handoff::Settling { deadline, .. } if clock >= deadline)
        || (!active_live && (!s.line_hold().is_empty() || matches!(w.handoff, Handoff::Active { .. })))
        || w.fades.due(clock) || pass_end(s, w).is_some_and(|end| clock >= end);
    if due { return false; }
    arm(s, clock, tx);
    true
}

/// Like [`sync`], when the host already verified that no tracked session's liveness changed.
pub fn sync_active<S: TimelineHost>(s: &mut S, tx: &mut rune::Tx) -> bool { sync_with(s, tx, false) }

/// After the frame's events: starts the clock of each run that began and drops those that
/// ended, and ends a pass a new label interrupted once it's over. True when what's drawn
/// changed. It asks `tx` to wake when a fade finishes leaving, a finishing pass ends, or the
/// status line's waiting activity may show, so none waits on input that never comes.
pub fn sync<S: TimelineHost>(s: &mut S, tx: &mut rune::Tx) -> bool { sync_with(s, tx, true) }

fn sync_with<S: TimelineHost>(s: &mut S, tx: &mut rune::Tx, check_tracked: bool) -> bool {
    // Every poll comes here: with every live session counted, none ended, the active one's
    // words and activity as they were, no finishing pass over and no fade out, nothing below
    // changes, so the state isn't written (`Tracked<Working>` stays clean). Suppressed blips only arm `tx`.
    let clock = s.clock();
    s.working_state().poll_clock.set(clock);
    let steady_changed = step_steady(s, clock);
    let sr: &S = s;
    let active_sid = sr.active_session_id();
    let active_live = active_sid.is_some_and(|id| sr.is_session_live(id));
    let need_turn_info = active_sid.is_some()
        && (active_live || !sr.line_hold().is_empty() || !matches!(sr.working_state().handoff, Handoff::Idle));
    let update = match active_sid.filter(|_| need_turn_info) {
        Some(sid) => read_turn_info(sr, sid, |info| eval_sync(sr, clock, active_sid, active_live, info, steady_changed, check_tracked)),
        None => eval_sync(sr, clock, active_sid, active_live, None, steady_changed, check_tracked),
    };
    let Some(update) = update else {
        arm(s, clock, tx);
        return false;
    };
    let active_sid = update.active_sid;
    let mut working = std::mem::take(s.working_state_mut());
    let handoff_changed = update.handoff.is_some();
    let words_changed = update.shown.is_some();
    let fades_settled = working.fades.settle(clock);
    if let Some(handoff) = update.handoff { working.handoff = handoff; }
    if let Some(shown) = update.shown { working.shown = shown; }
    let next_activity = match (active_sid.as_deref(), update.live_activity) {
        (Some(sid), Some(act)) => Some((sid.to_owned(), act)),
        _ if matches!(working.handoff, Handoff::Idle | Handoff::Settled { .. }) => None,
        _ => working.last_activity.clone(),
    };
    let activity_changed = working.last_activity != next_activity;
    let mut active_changed = words_changed || steady_changed || handoff_changed || fades_settled || activity_changed;
    let mut changed = words_changed || steady_changed || handoff_changed || fades_settled || activity_changed;
    working.last_activity = next_activity;
    // Advance fades in background when a turn settles while scrolled offscreen so scrolling back
    // never replays a stale Working -> Copy transition.
    if handoff_changed
        && let Handoff::Settled { ref session, ref run_key } = working.handoff
        && !s.ends().at_end(session)
    {
        let tk = format!("{session}\u{0}{run_key}");
        working.fades.working.show(&tk, false, clock, true);
        working.fades.footer.show(&tk, update.active_has_prose, clock, true);
    }
    if let Some(next) = update.relabel {
        active_changed |= working.relabeled != next;
        working.relabeled = next;
    }
    let prev_active_since = active_sid.as_deref().and_then(|id| working.since.get(id).copied());
    if check_tracked {
        let runs = working.since.len();
        working.since.retain(|id, _| if active_sid.as_deref() == Some(id.as_str()) { active_live } else { s.is_session_live(id) });
        changed |= working.since.len() != runs;
        s.for_each_tracked_session(|id| {
            let live = if active_sid.as_deref() == Some(id) { active_live } else { s.is_session_live(id) };
            if !working.since.contains_key(id) && live { working.since.insert(id.to_owned(), clock); changed = true; }
        });
    }
    if pass_end(s, &working).is_some_and(|end| clock >= end) {
        // The new words' passes run from the end of the one they interrupted, where the
        // band is out of sight: a row that mounts again picks up the same rhythm.
        if let (Some(id), Some(end)) = (s.active_session_id(), pass_end(s, &working).filter(|end| end.is_finite())) {
            working.since.insert(id.to_owned(), end);
        }
        working.relabeled = Relabel::Steady;
        active_changed = true;
        changed = true;
    }
    active_changed |= active_sid.as_deref().and_then(|id| working.since.get(id).copied()) != prev_active_since;
    working.poll_clock.set(clock);
    if active_changed {
        working.transitions = working.transitions.wrapping_add(1);
    }
    *s.working_state_mut() = working;
    if changed {
        // The lane this builds may start a fade out (`Fade::show`) or a change of words
        // (`WordMorph::show`): the poll after the soonest could end asks for its end.
        tx.wake_after(std::time::Duration::from_secs_f64(f64::from(fade::FADE)));
    }
    arm(s, clock, tx);
    changed
}

/// Steps the active session's [`Steady`] line by what its run reads as now without dirtying
/// `Tracked<Working>`. True only when the line's visible output (`(session, shown, heading)`)
/// changed; suppressed blips mutate pending settle timing inside `RefCell<Steady>` and return false.
fn step_steady<S: TimelineHost>(s: &S, clock: f64) -> bool {
    let seen = s.active_session_id().and_then(|id| crate::run_state::derive_raw(s, id).activity().map(|a| (id, a)));
    let detail = s.timeline_detail();
    let separate = detail.placement(crate::detail::Category::Thinking) == crate::detail::Placement::Separate;
    let holds = seen.is_some_and(|(id, a)| s.working_state().steady.borrow().holds_thinking(id, a, separate));
    let thought_folded = holds && seen.is_some_and(|(id, _)| crate::run_state::thought_folded_in_group(s, id, &detail));
    // The heading only shows where thoughts group into the status line (`tail::turn_tail`).
    let heading = seen.filter(|(_, a)| *a == LiveActivity::Thinking).and_then(|(id, _)| {
        s.with_transcript(id, |t| crate::timeline::tail::grouped_live_thoughts(s, t, true, true, &detail).and_then(|lt| lt.heading)).flatten()
    });
    steady::step(
        &mut s.working_state().steady.borrow_mut(),
        steady::Event::Seen { active: seen, heading, now: clock, timing: Timing::of(s.knobs()), separate, thought_folded },
    )
    .changed
}

/// When the pass a new label interrupted ends, on the app clock, while one is finishing:
/// at once (`NEG_INFINITY`) when the active session has no run to count it from.
fn pass_end<S: TimelineHost>(s: &S, w: &Working) -> Option<f64> {
    let Relabel::Finishing { old, at, .. } = w.relabeled else { return None };
    let Some(since) = s.active_session_id().and_then(|id| w.since.get(id).copied()) else { return Some(f64::NEG_INFINITY) };
    let period = band_of(s, old).period;
    Some(since + (((at - since) / period).floor() + 1.0) * period)
}

/// The sweep after the active `session`'s words change from `old` to `new` at `clock`. A
/// steady sweep starts finishing its pass over the new words. One already finishing (the words
/// changed twice in a pass, as Working between two shell calls does) carries on from where its
/// band is now, so a wider label never throws it sideways.
fn relabeled<S: TimelineHost>(s: &S, w: &Working, session: &str, old: &'static str, new: &str, clock: f64) -> Relabel {
    let Relabel::Finishing { old: first, at, band } = w.relabeled else { return Relabel::Finishing { old, at: clock, band: None } };
    let Some(since) = w.since.get(session).copied() else { return w.relabeled };
    let was = band_of(s, first);
    let now = finishing(was, band, width(old), since, at);
    Relabel::Finishing { old: first, at, band: Some(finish_pass(now, width(new), pass_phase(clock, since, was.period))) }
}

/// The rest of the pass `was` was on when its words changed `at`, over words `w` wide (or the
/// `band` a later change set it to).
fn finishing(was: Band, band: Option<Band>, w: f32, since: f64, at: f64) -> Band {
    band.unwrap_or_else(|| finish_pass(was, w, pass_phase(at, since, was.period)))
}

/// How far through its pass a sweep counted from `since` is at `t`, from 0 to 1.
fn pass_phase(t: f64, since: f64, period: f64) -> f32 {
    ((t - since) / period).rem_euclid(1.0) as f32
}

/// Asks `tx` to wake when the next fade finishes leaving, the finishing pass ends, or the status
/// line's waiting activity may show.
fn arm<S: TimelineHost>(s: &S, clock: f64, tx: &mut rune::Tx) {
    let w = s.working_state();
    let steady = w.steady.borrow().due(Timing::of(s.knobs()));
    let settle = match w.handoff {
        Handoff::Settling { deadline, .. } => Some(deadline),
        _ => None,
    };
    let due = [w.fades.leaving_until(), pass_end(s, w), steady, settle].into_iter().flatten().fold(f64::INFINITY, f64::min);
    if due.is_finite() {
        let wait = (due - clock).max(0.0);
        if let Some(armed) = w.wake_due.get()
            && armed > clock + 1e-6
            && armed <= due + 1e-6
            && armed - clock <= wait + 0.5
        {
            return;
        }
        w.wake_due.set(Some(clock + wait));
        tx.wake_after(std::time::Duration::from_secs_f64(wait));
    } else {
        w.wake_due.set(None);
    }
}

/// The label alone, as wide as its `words`, as Desktop's Working is. Hidden, it is drawn still:
/// its loops would keep waking frames. On the active session's last lane (`morph`) new words
/// take its one slot once the old are out ([`WordMorph`]), so it changes width only out of sight.
pub fn row<S: TimelineHost>(s: &S, p: &Pal, session: &str, live: bool, words: &'static str, drum_key: Option<&str>) -> El {
    let reduced_live = live && s.reduced_motion();
    let font = if reduced_live { UI_MED } else { UI };
    let Some(key) = drum_key else {
        let w = rune::text::measure(words, &[], font, None).0;
        return rune::row().w(w).h(LINE).center_y().child(label_str(s, p, session, live, true, words));
    };
    // Only the live face sweeps: it keeps one node across new words, so the light carries on
    // over them. A face rolling out is a fresh node whose loops would only wait unseen.
    opencode_ui::drum::Drum::new(format!("status/{key}"), words, font, p.muted)
        .reduced(s.reduced_motion())
        .face(&|w, is_live| label_str(s, p, session, live, is_live, w))
        .build()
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
/// The lane's row (`timeline-status-lane`: flex, centred, 8 apart): the status line and what
/// sits beside it, the background hint's 24 pt button centred on the line and reaching 4 past it.
pub const ROW_TOP: f32 = LANE_TEXT_TOP - (H - LINE) / 2.0;

/// Desktop's reply Copy in that lane (`text-part-copy-wrapper`): a 20 pt square holding a 14 pt
/// glyph in its middle, 8 pt under the reply's last line, pulled 2 pt toward the text edge when
/// it leads the footer (`message-part.css:607-609`, `margin-inline-start: -2px`).
pub const COPY: f32 = 20.0;
pub const COPY_GLYPH: f32 = 14.0;
pub const COPY_AT: (f32, f32) = (-2.0, 8.0);

/// A label's width at the row's 13 px Inter.
pub fn width(label: &str) -> f32 {
    rune::text::measure(label, &[], UI, None).0
}

/// The label in its ink (Working's weak ink while `on`), with the sweep over it when `sweep`
/// too, unless motion is reduced.
fn label_str<S: TimelineHost>(s: &S, p: &Pal, session: &str, on: bool, sweep: bool, words: &str) -> El {
    let (weak, strong) = colors(p);
    let reduced_active = on && sweep && s.reduced_motion();
    let (font, ink) = if reduced_active { (UI_MED, strong) } else if on { (UI, weak) } else { (UI, p.muted) };
    let base = rune::row().key("label").w_full().h(LINE).child(text(words.to_owned()).key("a").font(font).color(ink));
    if !on || !sweep || words.is_empty() || s.reduced_motion() {
        return base;
    }
    let clock = s.working_state().poll_clock();
    let run = Run { since: s.working_state().since.get(session).copied().unwrap_or(clock), now: clock };
    let lit = weak.mix(strong, s.knobs().get(&WORKING_INTENSITY));
    let w = width(words);
    let mut b = band_of(s, words);
    // The sweep's finishing pass is the active session's (`sync`): another session drawn
    // beside it keeps its own rhythm. The pass carries on over the words the slot shows now,
    // never the words it showed before.
    let relabeled = if s.active_session_id() == Some(session) { s.working_state().relabeled } else { Relabel::Steady };
    if let Relabel::Finishing { old, at, band } = relabeled {
        let was = band_of(s, old);
        if ((clock - run.since) / was.period).floor() == ((at - run.since) / was.period).floor() {
            b = finishing(was, band, w, run.since, at);
        }
    }
    base.child(sheen(run, words, font, lit, b))
}

/// Another running label in the Working label's light (Desktop's `TextShimmer`, as a running
/// tool's title has it). Its sweep starts as it mounts, as a CSS animation does: the first pass
/// comes in from the left at once rather than waiting out of sight for a shared rhythm. Still
/// in its weak ink when motion is reduced (Rune holds an endless slide at its midpoint, which
/// would park the light mid-word).
pub fn shimmer<S: TimelineHost>(s: &S, p: &Pal, words: &str, font: TextStyle) -> El {
    let (weak, strong) = colors(p);
    if s.reduced_motion() {
        let active_font = if font == UI { UI_MED } else { font };
        return rune::row().child(text(words.to_owned()).key("label").font(active_font).color(strong));
    }
    let base = text(words.to_owned()).key("label").font(font).color(weak);
    let lit = weak.mix(strong, s.knobs().get(&WORKING_INTENSITY));
    let w = rune::text::measure(words, &[], font, None).0;
    sweep(Run { since: 0.0, now: 0.0 }, words, font, base, lit, band(s, w))
}

/// Where a run is: when it started and the app clock now.
#[derive(Clone, Copy)]
pub struct Run {
    pub since: f64,
    pub now: f64,
}

impl Run {
    /// The delay that starts a loop mounting now in step with the run. A loop that mounts
    /// mid-pass waits for the next.
    pub fn delay(self, period: f64) -> f64 {
        let d = (-(self.now - self.since) / period).rem_euclid(1.0) * period;
        if d > period - 1e-6 { 0.0 } else { d }
    }
}

/// A sweep: a band `width` wide whose left edge goes from `x0` to `x1` once a `period`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Band {
    pub width: f32,
    /// The soft part of each edge.
    pub soft: f32,
    pub x0: f32,
    pub x1: f32,
    pub period: f64,
}

/// The sweep over a label `w` wide. The band leaves the label entirely before it comes round;
/// a pause is more travel past the end, out of sight.
pub fn band<S: TimelineHost>(s: &S, w: f32) -> Band {
    band_for(s, w, s.knobs().get(&WORKING_SPEED))
}

/// The status line's sweep over `words`: "Waiting for shell" runs faster than the knob's speed.
/// Every reading of a label's rhythm (the sweep drawn, the pass a new label finishes, when that
/// pass ends) goes through here, so they agree.
fn band_of<S: TimelineHost>(s: &S, words: &str) -> Band {
    let waiting = words == opencode_i18n::t!("session.timeline.status.waitingShell");
    band_for(s, width(words), if waiting { WAITING_SPEED } else { s.knobs().get(&WORKING_SPEED) })
}

/// "Waiting for shell"'s sweep speed, in points a second.
const WAITING_SPEED: f32 = 190.0;
/// Nominal sample rate for the text shimmer sweep (matches Soft Radar and `AnimRate::DEFAULT_ICON_FPS`).
const SHEEN_FPS: f32 = rune::AnimRate::DEFAULT_ICON_FPS;

fn band_for<S: TimelineHost>(s: &S, w: f32, speed: f32) -> Band {
    let k = s.knobs();
    let width = (if k.get(&WORKING_UNIT) > 0.5 { w * k.get(&WORKING_BAND) / 100.0 } else { k.get(&WORKING_BAND) }).max(4.0);
    let span = w + width;
    let pass = if k.get(&WORKING_PACE) > 0.5 { f64::from(span / speed.max(20.0)) } else { secs(k, &WORKING_PERIOD) };
    let period = pass + secs(k, &WORKING_PAUSE);
    let soft = k.get(&WORKING_SOFTNESS) * width / 2.0;
    let x0 = -width;
    let x1 = x0 + span * (period / pass) as f32;
    let (x0, x1) = if k.get(&WORKING_DIRECTION) > 0.5 { (w - x0 - width, w - x1 - width) } else { (x0, x1) };
    Band { width, soft, x0, x1, period }
}

/// The rest of a pass a new label `w` wide interrupted `at` of the way through: the band
/// carries on from where it was, at its old size, speed and period. Only if that wouldn't
/// clear the new words before the pass ends does it speed up, just enough to: it never jumps,
/// and the next pass is the new label's, in the run's rhythm.
fn finish_pass(was: Band, w: f32, at: f32) -> Band {
    let here = was.x0 + at * (was.x1 - was.x0);
    let speed = was.x1 - was.x0;
    let left = (1.0 - at).max(1e-3);
    let slope = if speed >= 0.0 { speed.max((w - here) / left) } else { speed.min((-was.width - here) / left) };
    Band { x0: here - at * slope, x1: here + (1.0 - at) * slope, ..was }
}

/// A soft-edged window of the lit `words` sliding over the weak label: the window travels, and
/// the lit copy inside it slides back so it stays on the label.
fn sweep(run: Run, words: &str, font: TextStyle, base: El, lit: Color, b: Band) -> El {
    rune::row().child(base).child(sheen(run, words, font, lit, b))
}

/// The sweep's window over a label laid out at its parent's start.
fn sheen(run: Run, words: &str, font: TextStyle, lit: Color, b: Band) -> El {
    let w = b.width;
    let (a, c) = (b.x0 / w, b.x1 / w);
    let delay = run.delay(b.period);
    let spec = |x0: f32, x1: f32| LoopSpec { delay, ..LoopSpec::slide(b.period, [x0, 0.0], [x1, 0.0]).easing(Easing::LINEAR).fps(SHEEN_FPS) };
    let copy = el().key("lit").absolute(0.0, 0.0).w(w).h_full().transition(rune::Transition::none()).instant_changes().looping(spec(-a, -c))
        .child(text(words.to_owned()).key("a").font(font).color(lit).absolute(0.0, 0.0));
    el().key("sheen").absolute(0.0, 0.0).w(w).h_full().clip_fade_x(b.soft).transition(rune::Transition::none()).instant_changes().looping(spec(a, c)).child(copy)
}

/// Semantic resting and peak shimmer inks (`p.muted` sweeping to `p.text`), passing WCAG AA in
/// both light and dark mode across every theme.
pub fn colors(p: &Pal) -> (Color, Color) {
    (p.muted, p.text)
}
