//! Explicit quiet-scroll state machine for timeline-derive systems (`SKIP_TIMELINE_QUIET`).

use rune::Tracked;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TimelineStamp {
    transcript_cell: u64,
    displayed_transcript: u64,
    active_summary: u64,
    session_signal: (u64, u64),
    sessions_lineage: u64,
    working: u64,
    line_hold: u64,
    expanded: u64,
    media_store: u64,
    route: u64,
    live_ops: u64,
}

/// Explicit state machine tracking whether timeline animations / due timers / active-session
/// mutations are active or settled into quiet scrolling.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum TimelineQuiet {
    #[default]
    Initial,
    Active {
        stamp: TimelineStamp,
        /// True when driven by live animation/timer work or a post-boot stamp transition (false
        /// during silent cold boot so idle startup jobs retain their full slice budget).
        animating: bool,
    },
    Quiet {
        stamp: TimelineStamp,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct TimelineQuietInput {
    pub(crate) busy: bool,
    pub(crate) stamp: TimelineStamp,
}

#[inline]
pub(crate) fn step_timeline_quiet(state: &mut TimelineQuiet, i: TimelineQuietInput) -> (bool, bool) {
    let next = match *state {
        TimelineQuiet::Initial => TimelineQuiet::Active {
            stamp: i.stamp,
            animating: i.busy,
        },
        TimelineQuiet::Active { stamp, .. } | TimelineQuiet::Quiet { stamp } => {
            if i.busy || i.stamp != stamp {
                TimelineQuiet::Active { stamp: i.stamp, animating: true }
            } else {
                TimelineQuiet::Quiet { stamp: i.stamp }
            }
        }
    };
    *state = next;
    match next {
        TimelineQuiet::Quiet { .. } => (true, false),
        TimelineQuiet::Active { animating, .. } => (false, animating),
        TimelineQuiet::Initial => (false, false),
    }
}

/// Samples untracked per-frame timeline animation/timer predicates (`line_hold` due wake,
/// `expanded` due fold/tail timer, `working` timers/handoff, `agent_rows` due timer, media
/// lightbox/playback, projection climb, splash, shell timers) plus active-session-scoped
/// structural versions so between-token and background-subagent frames settle immediately into
/// `Quiet` while any active-session mutation or due timer wakes in `0 ms`.
pub(crate) fn capture_timeline_quiet_input(s: &crate::App, now: f64) -> TimelineQuietInput {
    let working = Tracked::untracked(&s.timeline_fx.working);
    working.sync_knobs_version(
        (Tracked::id(&s.diag.knobs), Tracked::version(&s.diag.knobs)),
        Tracked::untracked(&s.diag.knobs).as_ref(),
    );
    let store = Tracked::untracked(&s.composer_ext.attach.store);
    let now_ms = *s.now_ms;
    let shells_busy = s
        .kernel
        .slots
        .try_untracked(&crate::subagents::SHELLS)
        .is_some_and(|sh| !sh.timers_quiet(now_ms, now));
    let splash_active = s
        .kernel
        .slots
        .try_untracked(&crate::view::splash::SPLASH)
        .is_some_and(|sp| !sp.is_revealed());
    let active_sid = match Tracked::untracked(&s.route) {
        crate::Route::Session { id, .. } => Some(id.as_str()),
        _ => None,
    };
    let displayed_sid = active_sid.and_then(|id| {
        match Tracked::untracked(&s.opening).as_ref().filter(|o| o.id == id && !o.loading()) {
            Some(o) => match &o.from {
                crate::Route::Session { id: from, .. } => Some(from.as_str()),
                _ => None,
            },
            None => Some(id),
        }
    });
    let agent_rows_due = s
        .kernel
        .slots
        .try_untracked(&crate::agent_rows::AGENT_ROWS)
        .is_some_and(|ar| ar.has_due_timer(now));
    let todos_filling = s
        .kernel
        .slots
        .try_untracked(&crate::todos::TODO_TICKS)
        .is_some_and(|t| t.has_active_fills(now));
    let line_hold_due = Tracked::untracked(&s.timeline_fx.line_hold).next_wake_due().is_some_and(|due| {
        now + super::rpc::LINE_REVEAL_EARLY_WAKE_GUARD >= due
            || due - now > super::rpc::LINE_REVEAL_MAX_ARMED_SPAN
    });
    let disclosure_due = Tracked::untracked(&s.timeline_fx.expanded).has_due_timer(now);
    let busy = line_hold_due
        || disclosure_due
        || active_sid.is_some_and(|sid| working.settling_row_key(sid).is_some())
        || crate::working::has_due_timer(s, now)
        || crate::background::has_due_timer(s, now_ms)
        || agent_rows_due
        || todos_filling
        || store.viewing.is_some()
        || store.zoom.gliding()
        || store.has_active_playback()
        || session_view::timeline::projection_climbing()
        || splash_active
        || shells_busy;
    let transcript_cell = Tracked::id(&s.transcripts);
    let session_signal = s.transcript_edits.session_signal_version(transcript_cell, Tracked::version(&s.transcripts));
    let displayed_transcript = displayed_sid.map_or(0, |sid| s.own_transcript_version(sid));
    let active_summary = match (active_sid, displayed_sid) {
        (Some(a), Some(d)) if a == d => s.own_transcript_summary_version(a),
        (Some(a), _) => s.own_transcript_version(a) ^ s.own_transcript_summary_version(a).rotate_left(19),
        (None, _) => 0,
    };
    let lineage = crate::session_cost::sessions_lineage_version(s);
    let live_ops = Tracked::version(&s.running)
        ^ Tracked::version(&s.pending).rotate_left(13)
        ^ Tracked::version(&s.requests).rotate_left(29)
        ^ Tracked::version(&s.inboxes).rotate_left(47);
    let stamp = TimelineStamp {
        transcript_cell,
        displayed_transcript,
        active_summary,
        session_signal,
        sessions_lineage: lineage.0 ^ lineage.1.rotate_left(17),
        working: Tracked::version(&s.timeline_fx.working),
        line_hold: Tracked::version(&s.timeline_fx.line_hold),
        expanded: Tracked::version(&s.timeline_fx.expanded),
        media_store: Tracked::version(&s.composer_ext.attach.store),
        route: Tracked::version(&s.route) ^ Tracked::version(&s.opening).rotate_left(19),
        live_ops,
    };
    TimelineQuietInput { busy, stamp }
}
