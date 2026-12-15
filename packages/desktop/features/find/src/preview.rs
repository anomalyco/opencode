//! Explicit state machine for session Find match previews.

use rune::machine::Effects;
use rune::{Tx, WakeKey};

use crate::FindHost;

/// Timer wake key for closing a hover-opened preview after the pointer leaves both zones.
pub(crate) const PREVIEW_CLOSE_WAKE: WakeKey = WakeKey::new(0x6669_6e64_7072_6576);
const HOVER_GRACE_SECS: f64 = 0.16;
const WHEEL_STEP_PT: f32 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    Trigger,
    Surface,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoverZone {
    Trigger,
    Surface,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PreviewMode {
    Hover(HoverZone),
    Closing { due: f64 },
    Pinned,
}

/// Explicit state machine for the Find match preview popover.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Preview {
    #[default]
    Closed,
    Open {
        index: usize,
        wheel: f32,
        mode: PreviewMode,
    },
}

impl Preview {
    pub fn index(&self) -> Option<usize> {
        match *self {
            Self::Closed => None,
            Self::Open { index, .. } => Some(index),
        }
    }

    pub fn is_open(&self) -> bool {
        self.index().is_some()
    }

    pub fn is_pinned(&self) -> bool {
        matches!(self, Self::Open { mode: PreviewMode::Pinned, .. })
    }

    pub(crate) fn closing_due(&self) -> Option<f64> {
        match *self {
            Self::Open { mode: PreviewMode::Closing { due }, .. } => Some(due),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PreviewEvent {
    ZoneHover {
        zone: Zone,
        inside: bool,
        active: usize,
        total: usize,
        now: f64,
    },
    TogglePin {
        active: usize,
        total: usize,
    },
    Select {
        index: usize,
        total: usize,
    },
    Wheel {
        dy: f32,
        precise: bool,
        active: usize,
        total: usize,
        now: f64,
    },
    CloseDue {
        now: f64,
    },
    Sync {
        index: usize,
        total: usize,
    },
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PreviewEffect {
    WakeAt(f64),
    CancelWake,
}

fn wrap_index(index: usize, delta: i32, total: usize) -> usize {
    (index as i64 + i64::from(delta)).rem_euclid(total as i64) as usize
}

fn close_state(state: &mut Preview) -> Effects<PreviewEffect> {
    let cancel = state.closing_due().is_some();
    *state = Preview::Closed;
    if cancel {
        Effects::one(PreviewEffect::CancelWake)
    } else {
        Effects::none()
    }
}

fn wheel_delta(prev: f32, dy: f32, precise: bool) -> (i32, f32) {
    if !precise {
        return (if dy > 0.0 { -1 } else { 1 }, 0.0);
    }
    let dir = -dy;
    let base = if prev != 0.0 && prev.signum() != dir.signum() { 0.0 } else { prev };
    let accum = base + dir;
    let raw = (accum / WHEEL_STEP_PT).trunc() as i32;
    let next = if raw != 0 { accum - raw as f32 * WHEEL_STEP_PT } else { accum };
    (raw.clamp(-4, 4), next)
}

/// Pure transition over [`Preview`].
pub fn step(state: &mut Preview, event: PreviewEvent) -> Effects<PreviewEffect> {
    let hz = |z| match z {
        Zone::Trigger => HoverZone::Trigger,
        Zone::Surface => HoverZone::Surface,
    };
    match event {
        PreviewEvent::Close => close_state(state),
        PreviewEvent::ZoneHover { zone, inside: true, active, total, .. } => {
            if total == 0 {
                return close_state(state);
            }
            match state {
                Preview::Closed if zone == Zone::Trigger => {
                    *state = Preview::Open {
                        index: active.min(total - 1),
                        wheel: 0.0,
                        mode: PreviewMode::Hover(HoverZone::Trigger),
                    };
                }
                Preview::Open { index, mode: PreviewMode::Hover(cur), .. } => {
                    *index = (*index).min(total - 1);
                    if *cur != hz(zone) {
                        *cur = HoverZone::Both;
                    }
                }
                Preview::Open { index, mode: mode @ PreviewMode::Closing { .. }, .. } => {
                    *index = (*index).min(total - 1);
                    *mode = PreviewMode::Hover(hz(zone));
                    return Effects::one(PreviewEffect::CancelWake);
                }
                _ => {}
            }
            Effects::none()
        }
        PreviewEvent::ZoneHover { zone, inside: false, now, .. } => {
            let Preview::Open { mode: mode @ PreviewMode::Hover(_), .. } = state else {
                return Effects::none();
            };
            match (*mode, zone) {
                (PreviewMode::Hover(HoverZone::Both), Zone::Trigger) => {
                    *mode = PreviewMode::Hover(HoverZone::Surface);
                }
                (PreviewMode::Hover(HoverZone::Both), Zone::Surface) => {
                    *mode = PreviewMode::Hover(HoverZone::Trigger);
                }
                (PreviewMode::Hover(HoverZone::Trigger), Zone::Trigger)
                | (PreviewMode::Hover(HoverZone::Surface), Zone::Surface) => {
                    let due = now + HOVER_GRACE_SECS;
                    *mode = PreviewMode::Closing { due };
                    return Effects::one(PreviewEffect::WakeAt(due));
                }
                _ => {}
            }
            Effects::none()
        }
        PreviewEvent::TogglePin { active, total } => {
            if total == 0 || state.is_pinned() {
                return close_state(state);
            }
            let cancel = state.closing_due().is_some();
            let (index, wheel) = match *state {
                Preview::Open { index, wheel, .. } => (index.min(total - 1), wheel),
                Preview::Closed => (active.min(total - 1), 0.0),
            };
            *state = Preview::Open { index, wheel, mode: PreviewMode::Pinned };
            if cancel {
                Effects::one(PreviewEffect::CancelWake)
            } else {
                Effects::none()
            }
        }
        PreviewEvent::Select { index, total } => {
            if total == 0 {
                return close_state(state);
            }
            let Preview::Open { index: cur, wheel, mode } = state else {
                return Effects::none();
            };
            *cur = index.min(total - 1);
            *wheel = 0.0;
            if matches!(mode, PreviewMode::Closing { .. }) {
                *mode = PreviewMode::Hover(HoverZone::Surface);
                return Effects::one(PreviewEffect::CancelWake);
            }
            Effects::none()
        }
        PreviewEvent::Wheel { dy, precise, active, total, now } => {
            if total == 0 || !dy.is_finite() || dy == 0.0 {
                return Effects::none();
            }
            let prev = match *state {
                Preview::Open { wheel, .. } => wheel,
                Preview::Closed => 0.0,
            };
            let (delta, next_w) = wheel_delta(prev, dy, precise);
            match state {
                Preview::Closed if delta != 0 => {
                    *state = Preview::Open {
                        index: wrap_index(active.min(total - 1), delta, total),
                        wheel: next_w,
                        mode: PreviewMode::Hover(HoverZone::Trigger),
                    };
                }
                Preview::Open { index, wheel, mode } => {
                    *wheel = next_w;
                    if delta != 0 {
                        *index = wrap_index((*index).min(total - 1), delta, total);
                    }
                    if let PreviewMode::Closing { due } = mode {
                        *due = now + HOVER_GRACE_SECS;
                        return Effects::one(PreviewEffect::WakeAt(*due));
                    }
                }
                Preview::Closed => {}
            }
            Effects::none()
        }
        PreviewEvent::CloseDue { now } => match state.closing_due() {
            Some(due) if now + 1e-6 >= due => {
                *state = Preview::Closed;
                Effects::one(PreviewEffect::CancelWake)
            }
            Some(due) => Effects::one(PreviewEffect::WakeAt(due)),
            None => Effects::none(),
        },
        PreviewEvent::Sync { index, total } => {
            if total == 0 {
                return close_state(state);
            }
            if let Preview::Open { index: cur, wheel, .. } = state {
                *cur = index.min(total - 1);
                *wheel = 0.0;
            }
            Effects::none()
        }
    }
}

pub(crate) fn dispatch(s: &mut dyn FindHost, event: PreviewEvent, tx: Option<&mut Tx>) -> bool {
    let Some(mut next) = s.find().open().map(|o| o.preview) else {
        return false;
    };
    let before = next;
    let effects = step(&mut next, event);
    let changed = next != before;
    if changed
        && let Some(open) = s.find_mut().open_mut()
    {
        open.preview = next;
    }
    if let Some(tx) = tx {
        for effect in effects {
            run_effect(effect, tx);
        }
    }
    changed
}

pub(crate) fn run_effect(effect: PreviewEffect, tx: &mut Tx) {
    match effect {
        PreviewEffect::WakeAt(at) => tx.wake_at_key(PREVIEW_CLOSE_WAKE, at),
        PreviewEffect::CancelWake => tx.cancel_wake(PREVIEW_CLOSE_WAKE),
    }
}
