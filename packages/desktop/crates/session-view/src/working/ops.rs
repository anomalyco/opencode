//! Non-generic state, timer, and handoff transitions outlined from [`super`].

use opencode_kit::model::Transcript;
use rune::Tx;
use rune_knobs::Knobs;

use super::handoff::{STALL, TurnInfoRef, read_turn_info};
use super::steady::{self, Steady, Timing};
use super::sweep::{Band, band_of, finish_pass, finishing, pass_phase, width};
use super::{
    Handoff, LandingOwner, Relabel, SyncApplyCtx, SyncUpdate, Working, apply_sync_update, arm_due,
    fade, has_due_armed, has_due_state, idle_tick_arm, idle_tick_settles, landings, min_due,
    steady_due_cached,
};
use crate::TimelineHost;
use crate::detail::{Category, Detail, Placement};
use crate::jump::Ends;
use crate::line_reveal::Hold;
use crate::run_state::{LiveActivity, SessionRunState};

/// Object-safe host boundary for non-generic `working` transitions compiled once inside
/// `session-view`. Read-only methods never call [`TimelineHost::working_state_mut`], preserving
/// `Tracked<Working>` cleanliness when nothing changes.
pub(super) trait WorkingOps: 'static {
    fn knobs(&self) -> &Knobs;
    fn clock(&self) -> f64;
    fn reduced_motion(&self) -> bool;
    fn software_decorative_reduced(&self) -> bool;
    fn smooth_timeline(&self) -> bool;
    fn active_session_id(&self) -> Option<&str>;
    fn visit_transcript(&self, id: &str, f: &mut dyn FnMut(&Transcript)) -> bool;
    fn transcript_version(&self, session: &str) -> Option<u64>;
    fn transcript_changed_from(&self, session: &str, since: u64) -> Option<usize>;
    fn transcript_source_id(&self) -> u64;
    fn is_session_live(&self, session: &str) -> bool;
    fn is_session_executing(&self, session: &str) -> bool;
    fn is_session_stopped(&self, session: &str) -> bool;
    fn run_state(&self, session: &str) -> SessionRunState;
    fn working_label_for(&self, session: &str) -> Option<&'static str>;
    fn session_revert(&self, session: &str) -> Option<&str>;
    fn visit_tracked_sessions(&self, f: &mut dyn FnMut(&str));
    fn working_state(&self) -> &Working;
    fn working_state_mut(&mut self) -> &mut Working;
    fn line_hold(&self) -> &Hold;
    fn ends(&self) -> &Ends;
    fn turn_tail_extra_version(&self, session: &str) -> Option<(&str, u64)>;
    fn timeline_detail(&self) -> Detail;
    fn turn_diffs(&self) -> bool;
    fn derive_raw(&self, session: &str) -> SessionRunState;
    fn thought_folded_in_group(&self, session: &str, detail: &Detail) -> bool;
    fn thought_row_for(&self, id: &str, activity: Option<LiveActivity>) -> bool;
    fn grouped_thought_heading(&self, session: &str, detail: &Detail) -> Option<String>;
    fn band_of(&self, words: &str) -> Band;
}

const _: Option<&dyn WorkingOps> = None;

impl<S: TimelineHost> WorkingOps for S {
    fn knobs(&self) -> &Knobs {
        <S as TimelineHost>::knobs(self)
    }
    fn clock(&self) -> f64 {
        <S as TimelineHost>::clock(self)
    }
    fn reduced_motion(&self) -> bool {
        <S as TimelineHost>::reduced_motion(self)
    }
    fn software_decorative_reduced(&self) -> bool {
        <S as TimelineHost>::software_decorative_reduced(self)
    }
    fn smooth_timeline(&self) -> bool {
        <S as TimelineHost>::smooth_timeline(self)
    }
    fn active_session_id(&self) -> Option<&str> {
        <S as TimelineHost>::active_session_id(self)
    }
    fn visit_transcript(&self, id: &str, f: &mut dyn FnMut(&Transcript)) -> bool {
        <S as TimelineHost>::with_transcript(self, id, f).is_some()
    }
    fn transcript_version(&self, session: &str) -> Option<u64> {
        <S as TimelineHost>::transcript_version(self, session)
    }
    fn transcript_changed_from(&self, session: &str, since: u64) -> Option<usize> {
        <S as TimelineHost>::transcript_changed_from(self, session, since)
    }
    fn transcript_source_id(&self) -> u64 {
        <S as TimelineHost>::transcript_source_id(self)
    }
    fn is_session_live(&self, session: &str) -> bool {
        <S as TimelineHost>::is_session_live(self, session)
    }
    fn is_session_executing(&self, session: &str) -> bool {
        <S as TimelineHost>::is_session_executing(self, session)
    }
    fn is_session_stopped(&self, session: &str) -> bool {
        <S as TimelineHost>::is_session_stopped(self, session)
    }
    fn run_state(&self, session: &str) -> SessionRunState {
        <S as TimelineHost>::run_state(self, session)
    }
    fn working_label_for(&self, session: &str) -> Option<&'static str> {
        <S as TimelineHost>::working_label_for(self, session)
    }
    fn session_revert(&self, session: &str) -> Option<&str> {
        <S as TimelineHost>::session_revert(self, session)
    }
    fn visit_tracked_sessions(&self, f: &mut dyn FnMut(&str)) {
        <S as TimelineHost>::for_each_tracked_session(self, f);
    }
    fn working_state(&self) -> &Working {
        <S as TimelineHost>::working_state(self)
    }
    fn working_state_mut(&mut self) -> &mut Working {
        <S as TimelineHost>::working_state_mut(self)
    }
    fn line_hold(&self) -> &Hold {
        <S as TimelineHost>::line_hold(self)
    }
    fn ends(&self) -> &Ends {
        <S as TimelineHost>::ends(self)
    }
    fn turn_tail_extra_version(&self, session: &str) -> Option<(&str, u64)> {
        <S as TimelineHost>::turn_tail_extra_version(self, session)
    }
    fn timeline_detail(&self) -> Detail {
        <S as TimelineHost>::timeline_detail(self)
    }
    fn turn_diffs(&self) -> bool {
        <S as TimelineHost>::turn_diffs(self)
    }
    fn derive_raw(&self, session: &str) -> SessionRunState {
        crate::run_state::derive_raw(self, session)
    }
    fn thought_folded_in_group(&self, session: &str, detail: &Detail) -> bool {
        crate::run_state::thought_folded_in_group(self, session, detail)
    }
    fn thought_row_for(&self, id: &str, activity: Option<LiveActivity>) -> bool {
        <S as TimelineHost>::with_transcript(self, id, |t| {
            crate::timeline::tail::thought_row(self, t, true, activity)
        }) == Some(true)
    }
    fn grouped_thought_heading(&self, session: &str, detail: &Detail) -> Option<String> {
        <S as TimelineHost>::with_transcript(self, session, |t| {
            crate::timeline::tail::grouped_live_thoughts(self, t, true, true, detail)
                .and_then(|lt| lt.heading)
        })
        .flatten()
    }
    fn band_of(&self, words: &str) -> Band {
        band_of(self, words)
    }
}

/// Zero-allocation bridge over [`WorkingOps::visit_transcript`].
#[inline]
pub(super) fn with_transcript<R>(
    s: &dyn WorkingOps,
    id: &str,
    f: impl FnOnce(&Transcript) -> R,
) -> Option<R> {
    let mut out = None;
    let mut f = Some(f);
    s.visit_transcript(id, &mut |t| {
        if let Some(f) = f.take() {
            out = Some(f(t));
        }
    });
    out
}

#[inline(never)]
pub(super) fn status(s: &dyn WorkingOps, run: SessionRunState) -> &'static str {
    match run.activity() {
        Some(LiveActivity::Preparing(words)) => words,
        activity => s.working_state().label.unwrap_or_else(|| {
            activity.map_or(
                opencode_i18n::t!("session.timeline.status.working"),
                LiveActivity::words,
            )
        }),
    }
}

#[inline(never)]
pub(super) fn thinking(s: &dyn WorkingOps, session: &str) -> bool {
    let detail = s.timeline_detail();
    if detail.placement(Category::Thinking) == Placement::Hidden {
        return false;
    }
    if s.session_revert(session).is_some() {
        return false;
    }
    let executing = s.is_session_executing(session);
    with_transcript(s, session, |t| {
        crate::turns::ends_in_thought(&t.messages, &detail, executing)
    }) == Some(true)
}

#[inline(never)]
pub(super) fn on_growth_settled_row(s: &mut dyn WorkingOps, tx: &mut Tx, owner: &LandingOwner) {
    if s.line_hold().is_draining(&owner.session, &owner.reply_id)
        || !s.working_state().settling_owner(owner)
    {
        return;
    }
    let now = s.clock().max(tx.clock());
    if s.working_state_mut().release_sealed(owner, now) {
        arm(s, now, tx);
    } else {
        settle_now(s, tx);
    }
}

fn resting_landing_due(s: &dyn WorkingOps) -> bool {
    s.working_state().waiting().any(|owner| {
        !s.line_hold().is_draining(&owner.session, &owner.reply_id)
            && s.ends()
                .recall
                .marks(&owner.session)
                .at_rest(&owner.row_key)
    })
}

/// A settling reply already at rest acknowledges the handoff at once, since its growth callback
/// will never fire. The row writes its laid-out target while settling, even unshaped.
fn release_resting_landing(s: &mut dyn WorkingOps, tx: &mut Tx) -> bool {
    if !resting_landing_due(s) {
        return false;
    }
    let clock = s.clock().max(tx.clock());
    let active_resting = matches!(
        &s.working_state().handoff,
        Handoff::Settling { owner, .. }
            if !s.line_hold().is_draining(&owner.session, &owner.reply_id)
                && s.ends().recall.marks(&owner.session).at_rest(&owner.row_key)
    );
    let mut released = active_resting && settle_now(s, tx);
    let sealed_released = {
        let mut working = std::mem::take(s.working_state_mut());
        let ok = working.release_resting_sealed(s, clock);
        if ok {
            working.poll_clock.set(clock);
        }
        *s.working_state_mut() = working;
        ok
    };
    if sealed_released {
        arm(s, clock, tx);
        released = true;
    }
    released
}

/// Releases `Handoff::Settling -> Settled` and starts Copy's fade.
fn settle_now(s: &mut dyn WorkingOps, tx: &mut Tx) -> bool {
    let clock = s.clock().max(tx.clock());
    let released = {
        let w = s.working_state_mut();
        w.poll_clock.set(clock);
        if let Handoff::Settling { owner, .. } = std::mem::take(&mut w.handoff) {
            w.bump_session(&owner.session);
            w.handoff = Handoff::Settled {
                session: owner.session,
                run_key: owner.run_key,
            };
            true
        } else {
            false
        }
    };
    if released {
        arm_with(s, clock, Some(clock + f64::from(fade::FADE_OUT)), tx);
    }
    released
}

enum HandoffNext<'a> {
    Keep,
    Idle,
    Active(&'a str, &'a str),
    Settling(&'a LandingOwner, f64),
    Settled(&'a str, &'a str),
}

fn eval_sync(
    s: &dyn WorkingOps,
    clock: f64,
    active_sid: Option<&str>,
    active_live: bool,
    turn_info: Option<TurnInfoRef<'_>>,
    check_tracked: bool,
    visible: bool,
) -> Option<(landings::Change, SyncUpdate)> {
    let w = s.working_state();
    let active_draining = active_sid
        .zip(turn_info.and_then(|(_, r, _)| r))
        .is_some_and(|(id, owner)| s.line_hold().is_draining(id, &owner.reply_id));
    let landing = w.landing_change(active_sid, turn_info, active_live || active_draining);
    let steady_changed = step_steady(
        s,
        clock,
        matches!(landing, landings::Change::Replace { seal: true, .. }),
        visible,
    );
    let gated = active_live
        && w.fades.pending_gate.get() == 0.0
        && turn_info.is_some_and(|(_, _, prompt)| w.fades.launched(prompt));
    let turn_info = turn_info.map(|(run, owner, _)| (run, owner));
    let active_has_prose = turn_info.is_some_and(|(_, r)| r.is_some());
    let active_run = active_sid
        .filter(|_| active_live)
        .map(|id| (id, s.run_state(id)));
    let thought_row = active_run.is_some_and(|(id, run)| s.thought_row_for(id, run.activity()));
    let words = active_run
        .filter(|_| !thought_row)
        .map(|(id, run)| (id, status(s, run)));
    let quiet = !visible || s.reduced_motion() || s.software_decorative_reduced();
    let handoff_next = match (&w.handoff, active_sid, turn_info) {
        (cur, Some(sid), Some((rk, _))) if active_live || active_draining => {
            if matches!(cur, Handoff::Active { session, run_key } if session == sid && run_key == rk)
            {
                HandoffNext::Keep
            } else {
                HandoffNext::Active(sid, rk)
            }
        }
        (Handoff::Active { session, run_key }, Some(sid), Some((rk, r)))
            if session == sid && run_key == rk =>
        {
            if let Some(owner) = r
                && s.ends().at_end(sid)
                && !quiet
            {
                HandoffNext::Settling(owner, clock + STALL)
            } else {
                HandoffNext::Settled(sid, rk)
            }
        }
        (
            Handoff::Settling {
                owner,
                deadline,
                height,
            },
            Some(sid),
            Some((rk, r)),
        ) if owner.session == sid && owner.run_key == rk => {
            if !s.ends().at_end(sid) || quiet {
                HandoffNext::Settled(sid, rk)
            } else if let Some(next) = r
                && next != owner
            {
                HandoffNext::Settling(next, clock + STALL)
            } else if clock < *deadline {
                HandoffNext::Keep
            } else if landings::progress(s, owner) != *height {
                HandoffNext::Settling(owner, clock + STALL)
            } else {
                HandoffNext::Settled(sid, rk)
            }
        }
        (Handoff::Settled { session, run_key }, Some(sid), Some((rk, _)))
            if session == sid && run_key == rk =>
        {
            HandoffNext::Keep
        }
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
        _ => w
            .last_activity
            .as_ref()
            .map(|(sid, act)| (sid.as_str(), *act)),
    };
    let same_activity = w
        .last_activity
        .as_ref()
        .map(|(sid, act)| (sid.as_str(), *act))
        == next_activity;
    let same_words = w.shown.as_ref().map(|(a, x)| (a.as_str(), *x)) == words;
    let clear_relabel = (quiet || gated) && w.relabeled != Relabel::Steady;
    // Collect both deltas in one pass over the tracked sessions.
    let (mut ended_sessions, mut started_sessions) = (Vec::new(), Vec::new());
    if check_tracked {
        for id in w.since.keys() {
            if !session_live(s, active_sid, active_live, id) {
                ended_sessions.push(id.clone());
            }
        }
        s.visit_tracked_sessions(&mut |id| {
            if !w.since.contains_key(id) && session_live(s, active_sid, active_live, id) {
                started_sessions.push(id.to_owned());
            }
        });
    }
    let unchanged = matches!(landing, landings::Change::Same)
        && w.settle_deadline().is_none_or(|due| clock < due)
        && !w.landings_due(s, clock)
        && !steady_changed
        && !clear_relabel
        && same_words
        && same_activity
        && matches!(handoff_next, HandoffNext::Keep)
        && !w.fades.due(clock)
        && pass_end(s, w).is_none_or(|end| clock < end)
        && ended_sessions.is_empty()
        && started_sessions.is_empty();
    if unchanged {
        return None;
    }
    // New words on the same run: the pass under way carries on from where it was rather than
    // the sweep starting afresh (`Relabel::Finishing`), so its light never jumps.
    // No visible pass to finish if the launch gate is still holding these words back.
    let relabel = if gated || quiet {
        clear_relabel.then_some(Relabel::Steady)
    } else {
        match (&w.shown, words) {
            (Some((a, old)), Some((b, new))) if a == b && old != &new => {
                Some(relabeled(s, w, b, old, new, clock))
            }
            _ => None,
        }
    };
    let handoff = match handoff_next {
        HandoffNext::Keep => None,
        HandoffNext::Idle => Some(Handoff::Idle),
        HandoffNext::Active(session, run_key) => Some(Handoff::Active {
            session: session.to_owned(),
            run_key: run_key.to_owned(),
        }),
        HandoffNext::Settling(owner, deadline) => Some(Handoff::Settling {
            height: landings::progress(s, owner),
            owner: owner.clone(),
            deadline,
        }),
        HandoffNext::Settled(session, run_key) => Some(Handoff::Settled {
            session: session.to_owned(),
            run_key: run_key.to_owned(),
        }),
    };
    Some((
        landing,
        SyncUpdate {
            active_sid: active_sid.map(str::to_owned),
            active_has_prose,
            thought_row,
            steady_changed,
            handoff,
            shown: (!same_words).then(|| words.map(|(id, words)| (id.to_owned(), words))),
            relabel,
            next_activity: (!same_activity)
                .then(|| next_activity.map(|(sid, act)| (sid.to_owned(), act))),
            ended_sessions,
            started_sessions,
        },
    ))
}

#[inline]
fn steady_due_for(s: &dyn WorkingOps, w: &Working) -> Option<f64> {
    steady_due_cached(w).unwrap_or_else(|| w.steady.borrow().due(Timing::of(s.knobs())))
}

#[inline(never)]
pub(super) fn has_due_timer(s: &dyn WorkingOps, now: f64) -> bool {
    let w = s.working_state();
    has_due_armed(w, now)
        || steady_due_for(s, w).is_some_and(|u| now >= u)
        || has_due_state(w, now)
        || pass_end(s, w).is_some_and(|end| now >= end)
        || resting_landing_due(s)
        || w.landings_due(s, now)
        || crate::turns::has_due_settle(now)
}

#[inline(never)]
pub(super) fn idle_tick(s: &dyn WorkingOps, tx: &mut Tx) -> bool {
    let (clock, w, visible) = (s.clock(), s.working_state(), tx.window_visible());
    w.poll_clock.set(clock);
    let active_live = s
        .active_session_id()
        .is_some_and(|id| w.since.contains_key(id));
    let (steady, leaving, pass) = (
        steady_due_for(s, w),
        w.fades.leaving_until(),
        pass_end(s, w),
    );
    let (settle, turns_due) = idle_tick_settles(w);
    let due = steady.is_some_and(|u| !visible || clock >= u)
        || settle.is_some_and(|d| clock >= d)
        || (!visible && matches!(w.handoff, Handoff::Settling { .. }))
        || (!active_live
            && (s.line_hold().next_wake_due().is_some()
                || matches!(w.handoff, Handoff::Active { .. })))
        || leaving.is_some_and(|u| !visible || clock >= u)
        || pass.is_some_and(|end| !visible || clock >= end)
        || resting_landing_due(s)
        || w.landings_due(s, clock)
        || turns_due.is_some_and(|u| clock >= u);
    if due {
        return false;
    }
    if !visible {
        disarm_wake(w, tx);
        return true;
    }
    idle_tick_arm(w, clock, [leaving, pass, steady, settle, turns_due], tx)
}

fn session_live(s: &dyn WorkingOps, active_sid: Option<&str>, active_live: bool, id: &str) -> bool {
    if active_sid == Some(id) {
        active_live
    } else {
        s.is_session_live(id)
    }
}

#[inline(never)]
pub(super) fn sync_with(s: &mut dyn WorkingOps, tx: &mut Tx, check_tracked: bool) -> bool {
    // Every poll comes here: with every live session counted, none ended, the active one's
    // words and activity as they were, no finishing pass over and no fade out, nothing below
    // changes, so the state isn't written (`Tracked<Working>` stays clean). Suppressed blips only arm `tx`.
    let clock = s.clock();
    let visible = tx.window_visible();
    let landing_acked = visible && release_resting_landing(s, tx);
    s.working_state().poll_clock.set(clock);
    let labels_settled = crate::turns::settle_due(clock);
    let fades_snapped = !visible
        && s.working_state().fades.leaving_until().is_some()
        && s.working_state_mut().fades.settle(f64::INFINITY);
    let sr: &dyn WorkingOps = s;
    let active_sid = sr.active_session_id();
    let active_live =
        active_sid.is_some_and(|id| sr.is_session_live(id) && !sr.is_session_stopped(id));
    let need_turn_info = active_sid.is_some_and(|id| {
        active_live || sr.working_state().tracks_turn(id) || sr.line_hold().has_draining(id)
    });
    let update = match active_sid.filter(|_| need_turn_info) {
        Some(sid) => {
            let mut out = None;
            read_turn_info(sr, sid, &mut |info| {
                out = eval_sync(sr, clock, active_sid, active_live, info, check_tracked, visible);
            });
            out
        }
        None => eval_sync(sr, clock, active_sid, active_live, None, check_tracked, visible),
    };
    let Some((landing, update)) = update else {
        if labels_settled || fades_snapped {
            let active = active_sid.map(str::to_owned);
            let w = s.working_state_mut();
            if let Some(sid) = active.as_deref() {
                w.bump_session(sid);
            } else {
                w.transitions = w.transitions.wrapping_add(1);
            }
        }
        arm(s, clock, tx);
        return landing_acked || labels_settled || fades_snapped;
    };
    let thought_row = update.thought_row;
    let mut working = std::mem::take(s.working_state_mut());
    let sealed = working.advance_landings(s, clock, landing);
    let settled_offscreen = (update.handoff.is_some() || sealed)
        && match update.handoff.as_ref().unwrap_or(&working.handoff) {
            Handoff::Settled { session, .. } => {
                (!visible || !s.ends().at_end(session)) && !s.run_state(session).stopped()
            }
            _ => false,
        };
    let active_now = s.active_session_id().map(str::to_owned);
    let has_since = active_now.as_deref().is_some_and(|id| {
        (working.since.contains_key(id) && !update.ended_sessions.iter().any(|e| e == id))
            || update.started_sessions.iter().any(|e| e == id)
    });
    let relabel_period = match update.relabel.unwrap_or(working.relabeled) {
        Relabel::Finishing { old, .. } if has_since => Some(s.band_of(old).period),
        _ => None,
    };
    let (changed, may_start_fade) = apply_sync_update(
        &mut working,
        update,
        SyncApplyCtx {
            clock,
            active_now: active_now.as_deref(),
            relabel_period,
            flags: [sealed, settled_offscreen, labels_settled, landing_acked || fades_snapped],
        },
    );
    *s.working_state_mut() = working;
    let fade_due = (visible && may_start_fade)
        .then(|| clock + f64::from(fade::status_exit(thought_row && s.smooth_timeline())));
    arm_with(s, clock, fade_due, tx);
    changed
}

/// Steps the active session's [`Steady`] line by what its run reads as now without dirtying
/// `Tracked<Working>`. True only when the line's visible output (`(session, shown, heading)`)
/// changed; suppressed blips mutate pending settle timing inside `RefCell<Steady>` and return false.
fn step_steady(s: &dyn WorkingOps, clock: f64, new_turn: bool, visible: bool) -> bool {
    if new_turn {
        *s.working_state().steady.borrow_mut() = Steady::Idle;
    }
    let seen = s
        .active_session_id()
        .and_then(|id| s.derive_raw(id).activity().map(|a| (id, a)));
    let detail = s.timeline_detail();
    let separate = detail.placement(Category::Thinking) == Placement::Separate;
    let holds = seen.is_some_and(|(id, a)| {
        s.working_state()
            .steady
            .borrow()
            .holds_thinking(id, a, separate)
    });
    let thought_folded =
        holds && seen.is_some_and(|(id, _)| s.thought_folded_in_group(id, &detail));
    let w = s.working_state();
    let timing = if visible {
        w.timing_for(s.knobs())
    } else {
        Timing { settle: 0.0, dwell: 0.0 }
    };
    let mut steady = w.steady.borrow_mut();
    let event = steady::Event::Seen {
        active: seen,
        now: clock,
        timing,
        separate,
        thought_folded,
    };
    let fx = steady::step(&mut steady, event, |shown| match (seen, shown) {
        (Some((id, LiveActivity::Thinking)), LiveActivity::Thinking) => {
            s.grouped_thought_heading(id, &detail)
        }
        _ => None,
    });
    w.steady_due.set(steady.due(timing));
    fx.changed
}

/// When the pass a new label interrupted ends, on the app clock, while one is finishing:
/// at once (`NEG_INFINITY`) when the active session has no run to count it from.
fn pass_end(s: &dyn WorkingOps, w: &Working) -> Option<f64> {
    let Relabel::Finishing { old, at, .. } = w.relabeled else {
        return None;
    };
    let Some(since) = s
        .active_session_id()
        .and_then(|id| w.since.get(id).copied())
    else {
        return Some(f64::NEG_INFINITY);
    };
    let period = s.band_of(old).period;
    Some(since + (((at - since) / period).floor() + 1.0) * period)
}

/// The sweep after the active `session`'s words change from `old` to `new` at `clock`. A
/// steady sweep starts finishing its pass over the new words. One already finishing (the words
/// changed twice in a pass, as Working between two shell calls does) carries on from where its
/// band is now, so a wider label never throws it sideways.
fn relabeled(
    s: &dyn WorkingOps,
    w: &Working,
    session: &str,
    old: &'static str,
    new: &str,
    clock: f64,
) -> Relabel {
    let Relabel::Finishing {
        old: first,
        at,
        band,
    } = w.relabeled
    else {
        return Relabel::Finishing {
            old,
            at: clock,
            band: None,
        };
    };
    let Some(since) = w.since.get(session).copied() else {
        return w.relabeled;
    };
    let was = s.band_of(first);
    if ((clock - since) / was.period).floor() != ((at - since) / was.period).floor() {
        return Relabel::Finishing {
            old,
            at: clock,
            band: None,
        };
    }
    let now = finishing(was, band, width(old), since, at);
    Relabel::Finishing {
        old: first,
        at: clock,
        band: Some(finish_pass(
            now,
            width(new),
            pass_phase(clock, since, was.period),
        )),
    }
}

/// Immediately cancels any armed `Working` wake (including a pending speculative `fade_check`
/// deadline) without touching `TxCold` when already disarmed.
#[inline]
pub(super) fn disarm_wake(w: &Working, tx: &mut Tx) {
    if let fade::WakeState::Armed { key, .. } = w.wake.get() {
        w.wake.set(fade::WakeState::Disarmed);
        tx.cancel_wake(key);
    }
}

/// Asks `tx` to wake when the next fade finishes leaving, the finishing pass ends, or the status
/// line's waiting activity may show, cancelling its keyed wake once no deadline remains.
fn arm(s: &dyn WorkingOps, clock: f64, tx: &mut Tx) {
    arm_with(s, clock, None, tx);
}

fn arm_with(s: &dyn WorkingOps, clock: f64, fade_due: Option<f64>, tx: &mut Tx) {
    let w = s.working_state();
    if !tx.window_visible() {
        disarm_wake(w, tx);
        return;
    }
    let due = min_due([
        w.fades.leaving_until(),
        pass_end(s, w),
        steady_due_for(s, w),
        w.settle_deadline(),
        crate::turns::next_settle_due(),
    ]);
    arm_due(w, clock, due, fade_due, tx);
}
