//! First-displayable-frame liveness watchdog for Linux accelerated (`shared_texture_enabled = 1`) tabs.
//!
//! If Chromium's GPU process silently fails to deliver an accepted/displayable accelerated frame
//! for a visible tab (for example, on hybrid GPU mismatches or Wayland/XWayland DRI3 capture
//! failures where DOM/CDP screenshots still work), the pane would otherwise stay black forever.
//! This per-tab state machine nudges that tab once with `invalidate` after `ACCEL_NUDGE_DELAY`
//! and then triggers one-way failover to direct CEF BGRA (`Transport::Bgra`) after
//! `ACCEL_FAIL_DELAY`. It resets cleanly on visibility loss, disarms per tab for the active host
//! generation once host acceptance is confirmed (never reloading static pages), re-arms on host
//! reconnect or for later tabs, and never loops.

use std::time::{Duration, Instant};

const ACCEL_NUDGE_DELAY: Duration = Duration::from_millis(1500);
const ACCEL_FAIL_DELAY: Duration = Duration::from_millis(3000);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AccelWatchdog {
    #[default]
    Idle,
    Waiting {
        generation: u64,
        nudge_at: Instant,
        fail_at: Instant,
        nudged: bool,
    },
    Delivered {
        generation: u64,
    },
    Tripped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchdogEffect {
    None,
    NudgeInvalidate,
    FailToBgra,
}

impl AccelWatchdog {
    pub fn wake_at(&self) -> Option<Instant> {
        match *self {
            Self::Waiting { nudge_at, nudged: false, .. } => Some(nudge_at),
            Self::Waiting { fail_at, nudged: true, .. } => Some(fail_at),
            Self::Idle | Self::Delivered { .. } | Self::Tripped => None,
        }
    }

    pub fn poll(
        &mut self,
        now: Instant,
        visible_accel_tab: bool,
        generation: u64,
        accepted: bool,
    ) -> WatchdogEffect {
        if *self == Self::Tripped {
            return WatchdogEffect::None;
        }
        if accepted {
            *self = Self::Delivered { generation };
            return WatchdogEffect::None;
        }
        if matches!(*self, Self::Delivered { generation: prev } if prev == generation) {
            return WatchdogEffect::None;
        }
        if !visible_accel_tab {
            *self = Self::Idle;
            return WatchdogEffect::None;
        }
        match *self {
            Self::Idle | Self::Delivered { .. } => {
                *self = Self::Waiting {
                    generation,
                    nudge_at: now + ACCEL_NUDGE_DELAY,
                    fail_at: now + ACCEL_FAIL_DELAY,
                    nudged: false,
                };
                WatchdogEffect::None
            }
            Self::Waiting { generation: prev, .. } if prev != generation => {
                *self = Self::Waiting {
                    generation,
                    nudge_at: now + ACCEL_NUDGE_DELAY,
                    fail_at: now + ACCEL_FAIL_DELAY,
                    nudged: false,
                };
                WatchdogEffect::None
            }
            Self::Waiting { fail_at, .. } if now >= fail_at => {
                *self = Self::Tripped;
                WatchdogEffect::FailToBgra
            }
            Self::Waiting { generation, nudge_at, fail_at, nudged: false } if now >= nudge_at => {
                *self = Self::Waiting { generation, nudge_at, fail_at, nudged: true };
                WatchdogEffect::NudgeInvalidate
            }
            Self::Waiting { .. } | Self::Tripped => WatchdogEffect::None,
        }
    }
}
