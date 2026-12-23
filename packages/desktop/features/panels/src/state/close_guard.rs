//! Close-tab guard preventing repeated `⌘W` / `Ctrl+W` presses from closing the session tab
//! right after emptying a side or bottom panel region.

/// Quiet window (in seconds) after closing a panel region's last tab during which repeated
/// `⌘W` / `Ctrl+W` presses are swallowed rather than closing the session tab
/// (`packages/app/src/session/commands/machine.ts`).
pub const CLOSE_TAB_GUARD_QUIET_SECS: f64 = 0.5;

/// Guards against a held or repeated `⌘W` / `Ctrl+W` closing the session tab right after emptying
/// the side region or bottom dock (`packages/app/src/session/commands/machine.ts`
/// `CloseTabGuardState`, `packages/app/src/session/commands/use-session-commands.tsx:161-213,464-482`).
///
/// Disarms after `CLOSE_TAB_GUARD_QUIET_SECS` of quiet, on any non-close/non-modifier key, on any
/// pointer press, on window blur, or when a foreground user action opens/focuses a panel tab or
/// region.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum CloseTabGuard {
    #[default]
    Disarmed,
    /// Armed after `⌘W` / `Ctrl+W` closed a panel region's last tab at `since` (`tx.clock()`
    /// seconds); swallows repeated `⌘W` within `CLOSE_TAB_GUARD_QUIET_SECS`.
    Armed { since: f64 },
}

/// Events driving [`CloseTabGuard`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CloseTabGuardEvent {
    /// Closing a tab via `⌘W` / `Ctrl+W` emptied or shut its panel region at `now` (`tx.clock()`
    /// seconds).
    Emptied { now: f64 },
    /// A `⌘W` / `Ctrl+W` close shortcut fired at `now` (`tx.clock()` seconds).
    CloseKey { now: f64 },
    /// Any non-close/non-modifier key, pointer press, or window blur disarms the guard.
    Disarm,
    /// A foreground action opened/selected a panel tab or reopened/focused a panel region.
    RegionOpened,
}

/// Effects returned by [`CloseTabGuard::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseTabGuardEffect {
    /// Swallow this `⌘W` / `Ctrl+W` so it does not fall through and close the session tab.
    Swallow,
    /// Let the key continue normally.
    Pass,
}

impl CloseTabGuard {
    pub fn is_armed(self) -> bool {
        matches!(self, Self::Armed { .. })
    }

    /// Pure transition: computes `(next_state, effect)` without mutating `self`.
    pub fn next(self, event: CloseTabGuardEvent) -> (Self, CloseTabGuardEffect) {
        match (self, event) {
            (_, CloseTabGuardEvent::Emptied { now }) => (Self::Armed { since: now }, CloseTabGuardEffect::Pass),
            (Self::Armed { since }, CloseTabGuardEvent::CloseKey { now }) => {
                if now >= since && now - since < CLOSE_TAB_GUARD_QUIET_SECS {
                    (Self::Armed { since: now }, CloseTabGuardEffect::Swallow)
                } else {
                    (Self::Disarmed, CloseTabGuardEffect::Pass)
                }
            }
            (Self::Armed { .. }, CloseTabGuardEvent::Disarm | CloseTabGuardEvent::RegionOpened) => {
                (Self::Disarmed, CloseTabGuardEffect::Pass)
            }
            (
                Self::Disarmed,
                CloseTabGuardEvent::CloseKey { .. } | CloseTabGuardEvent::Disarm | CloseTabGuardEvent::RegionOpened,
            ) => (Self::Disarmed, CloseTabGuardEffect::Pass),
        }
    }

    pub fn step(&mut self, event: CloseTabGuardEvent) -> CloseTabGuardEffect {
        let (next, effect) = self.next(event);
        *self = next;
        effect
    }
}
