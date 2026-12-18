//! Untracked O(1) quiet-settled predicate bridge for `browser_rpc.poll` and the explicit
//! [`LineRevealQuiet`] settle state machine (`SKIP_BROWSER_RPC_QUIET`, `SKIP_LINE_REVEAL_QUIET`).

#![forbid(unsafe_code)]

use super::host::TickCadenceHost;

/// O(1) quiet-settled predicate for `"browser_rpc.poll"` (`SKIP_BROWSER_RPC_QUIET`).
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub fn is_browser_rpc_quiet_settled(host: &dyn TickCadenceHost, browser_dormant: bool) -> bool {
    host.is_browser_rpc_quiet_settled(browser_dormant)
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn is_browser_rpc_quiet_settled(_: &dyn TickCadenceHost, _: bool) -> bool {
    false
}

/// FNV-1a hash of an ordered `(a, b)` string pair separated by `0xff`, always odd and non-zero.
#[inline]
pub fn hash_pair(a: &str, b: &str) -> u64 {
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
pub struct LineRevealStamp {
    pub watched_sid_hash: u64,
    pub transcript: (u64, u64),
    pub expanded: (u64, u64),
    pub line_hold_ver: u64,
    pub liveness: [u64; 8],
    pub flags: u8,
}

pub use session_view::line_reveal::{
    EARLY_WAKE_GUARD as LINE_REVEAL_EARLY_WAKE_GUARD,
    MAX_ARMED_SPAN as LINE_REVEAL_MAX_ARMED_SPAN,
};

/// Explicit settle state machine for `"line_reveal.poll"` (`SKIP_LINE_REVEAL_QUIET`).
#[derive(Clone, Copy, Default)]
pub enum LineRevealQuiet {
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
    pub fn can_skip(self, now: f64, stamp: LineRevealStamp, next_due: Option<f64>) -> bool {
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
    pub fn matches_post(self, stamp: LineRevealStamp, next_due: Option<f64>) -> bool {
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
pub enum LineRevealQuietEvent {
    /// `line_reveal.poll` ran on this tick and finished with `(stamp, next_due)`.
    Polled { stamp: LineRevealStamp, next_due: Option<f64> },
    /// Inputs diverged, a wake came due, or an armed wake changed while skipped.
    Invalidate,
}

#[inline]
pub fn step_line_reveal_quiet(state: &mut LineRevealQuiet, event: LineRevealQuietEvent) {
    *state = match event {
        LineRevealQuietEvent::Polled { stamp, next_due: None } => LineRevealQuiet::Settled(stamp),
        LineRevealQuietEvent::Polled { stamp, next_due: Some(due) } => {
            LineRevealQuiet::Armed { stamp, due }
        }
        LineRevealQuietEvent::Invalidate => LineRevealQuiet::Unsettled,
    };
}
