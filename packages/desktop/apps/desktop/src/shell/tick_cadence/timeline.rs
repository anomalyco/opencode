//! Explicit quiet-scroll state machine for timeline-derive systems (`SKIP_TIMELINE_QUIET`).

use rune::Tracked;

/// Grace window (seconds) after live turn, transcript, disclosure, or media activity during
/// which timeline-derive animations (Adaptive Drip, `Working` handoff/fades, fold springs, todo
/// fills, partial projection climbs) keep running at full frame rate.
const TIMELINE_QUIET_GRACE_SECS: f64 = 1.5;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TimelineStamp {
    transcripts: u64,
    working: u64,
    line_hold: u64,
    expanded: u64,
    media_store: u64,
    route: u64,
    live_ops: u64,
}

/// Explicit state machine tracking whether timeline animations / streaming / post-turn settles
/// are active or settled into quiet scrolling.
#[derive(Clone, Copy, Default)]
pub(crate) enum TimelineQuiet {
    #[default]
    Initial,
    Active {
        stamp: TimelineStamp,
        until: f64,
        /// True when driven by live busy work or a post-boot stamp transition (false during
        /// silent cold-boot grace so idle startup jobs retain their full slice budget).
        animating: bool,
    },
    Quiet {
        stamp: TimelineStamp,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct TimelineQuietInput {
    pub(crate) now: f64,
    pub(crate) busy: bool,
    pub(crate) stamp: TimelineStamp,
}

#[inline]
pub(crate) fn step_timeline_quiet(state: &mut TimelineQuiet, i: TimelineQuietInput) -> (bool, bool) {
    let next = match *state {
        TimelineQuiet::Initial => TimelineQuiet::Active {
            stamp: i.stamp,
            until: i.now + TIMELINE_QUIET_GRACE_SECS,
            animating: i.busy,
        },
        TimelineQuiet::Active { stamp, until, animating } => {
            let clock_rewound = i.now + 1e-6 < until - TIMELINE_QUIET_GRACE_SECS;
            if i.busy || i.stamp != stamp || clock_rewound {
                TimelineQuiet::Active {
                    stamp: i.stamp,
                    until: i.now + TIMELINE_QUIET_GRACE_SECS,
                    animating: i.busy || i.stamp != stamp || animating,
                }
            } else if i.now >= until {
                TimelineQuiet::Quiet { stamp: i.stamp }
            } else {
                TimelineQuiet::Active { stamp, until, animating }
            }
        }
        TimelineQuiet::Quiet { stamp } => {
            if i.busy || i.stamp != stamp {
                TimelineQuiet::Active {
                    stamp: i.stamp,
                    until: i.now + TIMELINE_QUIET_GRACE_SECS,
                    animating: true,
                }
            } else {
                TimelineQuiet::Quiet { stamp }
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

/// Samples untracked per-frame timeline animation work (`line_hold`, `working.fades`, settling
/// handoff, media lightbox/playback, projection climb, splash, shell timers) plus structural
/// versions (`transcripts`, `working`, `line_hold`, `expanded`, `media_store`, `route`,
/// `running`/`pending`/`requests`/`inboxes`) so quiet spinner frames with zero deltas settle while
/// any real mutation immediately re-arms `TimelineQuiet::Active`.
pub(crate) fn capture_timeline_quiet_input(s: &crate::App, now: f64) -> TimelineQuietInput {
    let working = Tracked::untracked(&s.timeline_fx.working);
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
    let agent_rows_due = s
        .kernel
        .slots
        .try_untracked(&crate::agent_rows::AGENT_ROWS)
        .is_some_and(|ar| ar.has_due_timer(now));
    let busy = !Tracked::untracked(&s.timeline_fx.line_hold).is_empty()
        || active_sid.is_some_and(|sid| working.settling_row_key(sid).is_some())
        || crate::working::has_due_timer(s, now)
        || agent_rows_due
        || store.viewing.is_some()
        || store.zoom.gliding()
        || store.has_active_playback()
        || session_view::timeline::projection_climbing()
        || splash_active
        || shells_busy;
    let live_ops = Tracked::version(&s.running)
        ^ Tracked::version(&s.pending).rotate_left(13)
        ^ Tracked::version(&s.requests).rotate_left(29)
        ^ Tracked::version(&s.inboxes).rotate_left(47);
    let stamp = TimelineStamp {
        transcripts: Tracked::version(&s.transcripts),
        working: Tracked::version(&s.timeline_fx.working),
        line_hold: Tracked::version(&s.timeline_fx.line_hold),
        expanded: Tracked::version(&s.timeline_fx.expanded),
        media_store: Tracked::version(&s.composer_ext.attach.store),
        route: Tracked::version(&s.route),
        live_ops,
    };
    TimelineQuietInput { now, busy, stamp }
}