//! Explicit quiet-scroll state machine for timeline-derive systems (`SKIP_TIMELINE_QUIET`).

#![forbid(unsafe_code)]

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct TimelineStamp {
    pub transcript_cell: u64,
    pub displayed_transcript: u64,
    pub active_summary: u64,
    pub session_signal: (u64, u64),
    pub sessions_lineage: u64,
    pub working: u64,
    pub line_hold: u64,
    pub expanded: u64,
    pub media_store: u64,
    pub route: u64,
    pub live_ops: u64,
}

/// Explicit state machine tracking whether timeline animations / due timers / active-session
/// mutations are active or settled into quiet scrolling.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum TimelineQuiet {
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
pub struct TimelineQuietInput {
    pub busy: bool,
    pub stamp: TimelineStamp,
}

#[inline]
pub fn step_timeline_quiet(state: &mut TimelineQuiet, i: TimelineQuietInput) -> (bool, bool) {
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
