//! The Inbox's first-load settle machine (`packages/app/src/shell/titlebar/inbox-settle-machine.ts`).

use std::collections::HashSet;
use std::time::Duration;

const SETTLE_TIMEOUT_MS: i64 = 10_000;

/// Whether the reveal timer (`SETTLE_TIMEOUT_MS`) has started (`timerArmed` in `inbox-settle-machine.ts`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum RevealTimer { #[default] Unarmed, Armed { since: i64 } }

/// The inbox's first load (`packages/app/src/shell/titlebar/inbox-settle-machine.ts`): settles
/// once the session list is in and every working root's requests are read, or when the timeout
/// passes; once settled it stays settled, so a session starting later never blanks it. Unlike
/// Desktop, `session_status::RequestReads` owns pending-request fetches, so `heard` lives only
/// in `Loading` and drops on settle (and there is no `Disposed` variant).
#[derive(Clone, Debug)]
pub(super) enum Settle { Loading { timer: RevealTimer, heard: Heard }, Settled }
impl Default for Settle {
    fn default() -> Self { Self::Loading { timer: RevealTimer::Unarmed, heard: Heard::default() } }
}

pub(super) enum SettleEvent<'a> { HeardSessions, HeardPending(&'a str), Sync { live: bool, working: &'a [String], now: i64 } }
pub(super) enum SettleEffect { None, PendingAdded, WakeAfter(Duration), Settled }

impl Settle {
    pub(super) fn step(&mut self, event: SettleEvent<'_>) -> SettleEffect {
        match (self, event) {
            (Self::Loading { heard, .. }, SettleEvent::HeardSessions) => { heard.sessions = true; SettleEffect::None }
            (Self::Loading { heard, .. }, SettleEvent::HeardPending(s)) => {
                if heard.read.insert(s.to_owned()) { SettleEffect::PendingAdded } else { SettleEffect::None }
            }
            (state @ Self::Loading { .. }, SettleEvent::Sync { live, working, now }) => {
                let Self::Loading { timer, heard } = state else { unreachable!() };
                let since = match *timer {
                    RevealTimer::Unarmed if !live => { *state = Self::Settled; return SettleEffect::Settled; }
                    RevealTimer::Unarmed => { *timer = RevealTimer::Armed { since: now }; now }
                    RevealTimer::Armed { since } => since,
                };
                if !(heard.sessions && working.iter().all(|id| heard.read.contains(id))) && now - since < SETTLE_TIMEOUT_MS {
                    return SettleEffect::WakeAfter(Duration::from_millis((since + SETTLE_TIMEOUT_MS - now).max(1) as u64));
                }
                *state = Self::Settled;
                SettleEffect::Settled
            }
            (Self::Settled, _) => SettleEffect::None,
        }
    }
}

/// What the first load waits on: the session list, and which sessions' pending requests are read.
#[derive(Clone, Debug, Default)]
pub(super) struct Heard { sessions: bool, read: HashSet<String> }
