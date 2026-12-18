//! Untracked O(1) quiet-settled predicates for `browser_rpc.poll`, `workspace_tools.rune_mcp`,
//! and `line_reveal.poll` (`SKIP_BROWSER_RPC_QUIET`, `SKIP_RUNE_MCP_QUIET`,
//! `SKIP_LINE_REVEAL_QUIET`).

use rune::{Tracked, Tx};

use crate::App;

/// O(1) quiet-settled predicate for `"browser_rpc.poll"` (`SKIP_BROWSER_RPC_QUIET`).
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn is_browser_rpc_quiet_settled(s: &App, browser_dormant: bool) -> bool {
    s.is_browser_rpc_quiet_settled(browser_dormant)
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(super) fn is_browser_rpc_quiet_settled(_: &App, _: bool) -> bool {
    false
}

/// O(1) quiet-settled predicate for `"workspace_tools.rune_mcp"` (`SKIP_RUNE_MCP_QUIET`).
#[inline]
pub(super) fn is_rune_mcp_quiet_settled(s: &App, now: f64, full_mode: bool, input_waiting: bool) -> bool {
    crate::rune_mcp::is_quiet_settled(s, now, full_mode, input_waiting)
}

#[inline]
fn hash_pair(a: &str, b: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in a.as_bytes() {
        h = (h ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
    }
    h ^= 0xff;
    for byte in b.as_bytes() {
        h = (h ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
    }
    h | 1
}

/// O(1) untracked input stamp covering every state read by `line_reveal::poll_outcome` without
/// scanning child sessions or transcripts (`subtree_busy`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct LineRevealStamp {
    watched_sid_hash: u64,
    transcript: (u64, u64),
    expanded: (u64, u64),
    line_hold_ver: u64,
    liveness: [u64; 8],
    flags: u8,
}

pub(crate) use session_view::line_reveal::{
    EARLY_WAKE_GUARD as LINE_REVEAL_EARLY_WAKE_GUARD,
    MAX_ARMED_SPAN as LINE_REVEAL_MAX_ARMED_SPAN,
};

/// Explicit settle state machine for `"line_reveal.poll"` (`SKIP_LINE_REVEAL_QUIET`).
#[derive(Clone, Copy, Default)]
pub(crate) enum LineRevealQuiet {
    #[default]
    Unsettled,
    Settled(LineRevealStamp),
    Armed {
        stamp: LineRevealStamp,
        due: f64,
    },
}

impl LineRevealQuiet {
    /// True when `"line_reveal.poll"` is guaranteed to be a no-op at `(now, stamp, next_due)`
    /// and can be skipped before entering `POLL_DERIVE_TIMELINE`.
    #[inline]
    pub(crate) fn can_skip(self, now: f64, stamp: LineRevealStamp, next_due: Option<f64>) -> bool {
        match (self, next_due) {
            (Self::Settled(s), None) => s == stamp,
            (Self::Armed { stamp: s, due }, Some(live_due)) => {
                s == stamp
                    && live_due.to_bits() == due.to_bits()
                    && now + LINE_REVEAL_EARLY_WAKE_GUARD < due
                    && due - now <= LINE_REVEAL_MAX_ARMED_SPAN
            }
            _ => false,
        }
    }

    /// True when post-tick `(stamp, next_due)` still matches the recorded quiet/armed state.
    #[inline]
    pub(crate) fn matches_post(self, stamp: LineRevealStamp, next_due: Option<f64>) -> bool {
        match (self, next_due) {
            (Self::Settled(s), None) => s == stamp,
            (Self::Armed { stamp: s, due }, Some(live_due)) => {
                s == stamp && live_due.to_bits() == due.to_bits()
            }
            _ => false,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum LineRevealQuietEvent {
    /// `line_reveal.poll` ran on this tick and finished with `(stamp, next_due)`.
    Polled { stamp: LineRevealStamp, next_due: Option<f64> },
    /// Inputs diverged, a wake came due, or an armed wake changed while skipped.
    Invalidate,
}

#[inline]
pub(crate) fn step_line_reveal_quiet(state: &mut LineRevealQuiet, event: LineRevealQuietEvent) {
    *state = match event {
        LineRevealQuietEvent::Polled { stamp, next_due: None } => LineRevealQuiet::Settled(stamp),
        LineRevealQuietEvent::Polled { stamp, next_due: Some(due) } => {
            LineRevealQuiet::Armed { stamp, due }
        }
        LineRevealQuietEvent::Invalidate => LineRevealQuiet::Unsettled,
    };
}

/// Captures `(stamp, next_wake_due)` for `"line_reveal.poll"` in strict O(1) time (zero scans,
/// zero allocations, direct `Hold::next_wake_due()` read).
pub(crate) fn capture_line_reveal_stamp(s: &App, tx: &Tx) -> (LineRevealStamp, Option<f64>) {
    let drip_enabled = session_view::experiments::drip(Tracked::untracked(&s.diag.knobs).as_ref());
    // Even without pacing, the watched view owns the boundary between restored and live ink.
    let visible = tx.window_visible() && session_view::TimelineHost::is_timeline_visible(s);
    let active_route = if visible {
        match Tracked::untracked(&s.route) {
            crate::Route::Session { server, id }
                if !Tracked::untracked(&s.timeline_fx.ends).is_far_untracked(id) =>
            {
                Some((server.as_str(), id.as_str()))
            }
            _ => None,
        }
    } else {
        None
    };
    let next_due = Tracked::untracked(&s.timeline_fx.line_hold).next_wake_due();
    let line_hold_ver = Tracked::version(&s.timeline_fx.line_hold);
    let Some((srv, sid)) = active_route else {
        return (
            LineRevealStamp {
                watched_sid_hash: 0,
                transcript: (0, 0),
                expanded: (0, 0),
                line_hold_ver,
                liveness: [0; 8],
                flags: u8::from(drip_enabled),
            },
            next_due,
        );
    };
    let has_transcript = Tracked::untracked(&s.transcripts).contains_key(sid);
    let reduced_motion = *Tracked::untracked(&s.appearance_state.reduced_motion);
    let sw_reduced = session_view::TimelineHost::software_decorative_reduced(s);
    let lineage = crate::session_cost::sessions_lineage_version(s);
    let expanded = Tracked::untracked(&s.timeline_fx.expanded).session_stamp(sid);
    let detail = s.settings.timeline_detail;
    let thinking_shows = session_view::turns::live_thinking_shows(&detail);
    let thinking_expanded = detail.expanded(session_view::detail::Category::Thinking);
    let flags = u8::from(drip_enabled)
        | (u8::from(has_transcript) << 1)
        | (u8::from(reduced_motion) << 2)
        | (u8::from(sw_reduced) << 3)
        | (u8::from(thinking_shows) << 4)
        | (u8::from(thinking_expanded) << 5);
    let stamp = LineRevealStamp {
        watched_sid_hash: hash_pair(srv, sid),
        transcript: (Tracked::id(&s.transcripts), s.own_transcript_version(sid)),
        expanded,
        line_hold_ver,
        liveness: [
            Tracked::version(&s.running),
            Tracked::version(&s.stops),
            Tracked::version(&s.inboxes),
            Tracked::version(&s.pending),
            Tracked::version(&s.requests),
            Tracked::version(&s.queue.starts),
            Tracked::version(&s.unsent),
            lineage.0 ^ lineage.1.rotate_left(17),
        ],
        flags,
    };
    (stamp, next_due)
}
