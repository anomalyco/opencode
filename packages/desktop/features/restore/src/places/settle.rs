//! The debounce a change waits in until it has held still, as an explicit state machine.

/// Debounce state for a pending persistence value waiting to hold still for a settle delay.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Settle<T> {
    #[default]
    Idle,
    /// Holding `value` unchanged since `since`; ready to persist once `now - since >= delay`.
    Waiting { value: T, since: f64 },
}

pub(crate) enum SettleEvent<T> {
    /// Current value matches what is already persisted (or was written immediately): reset to idle.
    Matched,
    /// Current value differs from what is persisted; arm or complete the settle delay.
    Changed { value: T, now: f64, delay: f64 },
}

pub(crate) enum SettleEffect<T> {
    None,
    /// Wait until this clock timestamp before polling again.
    WakeAt(f64),
    /// The value held still for `delay`: persist it now.
    Ready(T),
}

impl<T: PartialEq> Settle<T> {
    pub(crate) fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    /// Read-only check for the hot path: returns `Some(wake_at)` when already waiting on the same
    /// value and `delay` has not elapsed yet, so callers avoid mutating `Tracked` state.
    pub(crate) fn wake_if(&self, same: impl FnOnce(&T) -> bool, now: f64, delay: f64) -> Option<f64> {
        match self {
            Self::Waiting { value, since } if same(value) && now - *since + 1e-9 < delay => Some(*since + delay),
            _ => None,
        }
    }

    pub(crate) fn step(&mut self, event: SettleEvent<T>) -> SettleEffect<T> {
        match (std::mem::take(self), event) {
            (_, SettleEvent::Matched) => SettleEffect::None,
            (Self::Waiting { value: prev, since }, SettleEvent::Changed { value, now, delay }) if prev == value => {
                if now - since + 1e-9 >= delay {
                    SettleEffect::Ready(value)
                } else {
                    *self = Self::Waiting { value: prev, since };
                    SettleEffect::WakeAt(since + delay)
                }
            }
            (_, SettleEvent::Changed { value, now, delay }) => {
                *self = Self::Waiting { value, since: now };
                SettleEffect::WakeAt(now + delay)
            }
        }
    }
}
