//! Explicit luminance-to-tone state machine. A time-based low-pass (exact for any frame rate,
//! because published luma holds between samples) rejects flashes and threshold noise, calm content
//! still commits in `CALM_DWELL_SECS`, reversals soon after a flip need `REVERSAL_DWELL_SECS`, and
//! a second volatile flip inside `LOCK_WINDOW_SECS` locks the tone until the signal calms down.

use super::PageTone;

const DARK_THRESHOLD: f32 = 0.36;
const LIGHT_THRESHOLD: f32 = 0.50;
const UNKNOWN_SPLIT: f32 = 0.43;
/// Decision low-pass: smooths per-frame threshold noise while a hard cut still crosses in ~80 ms.
const FAST_TAU_SECS: f64 = 0.08;
/// Release low-pass: the long-window average that picks the tone when a lock ends.
const SLOW_TAU_SECS: f64 = 1.0;
/// Samples gathered before the first commit; `page_tone` keeps its cached tone meanwhile.
const SEED_SECS: f64 = 0.12;
/// Raw luma must stay opposite this long: longer than a 4-frame flash at 30 fps (133 ms) plus one
/// 60 Hz frame of delivery jitter, yet short enough that scrolling between sections feels instant.
const CALM_DWELL_SECS: f64 = 0.16;
/// Calm dwell while wheel or scroll-key input is moving the page: the change is user-driven.
const SCROLL_DWELL_SECS: f64 = 0.05;
/// Evidence needed to reverse a recent flip; also the floor between any two flips (>= 334 ms).
const REVERSAL_DWELL_SECS: f64 = 0.40;
/// Quiet time (no flip and no dark/light alternation of the raw luma) before the calm dwell applies.
const CALM_SECS: f64 = 0.70;
/// A reversal committed this soon after the previous flip, while not calm, locks the tone.
const LOCK_WINDOW_SECS: f64 = 2.5;
const LOCK_HOLD_SECS: f64 = 3.0;
/// A locked tone releases only after the raw luma stops alternating for this long.
const LOCK_QUIET_SECS: f64 = 1.0;
/// Absorbs float rounding so a deadline that lands exactly on a frame timestamp fires on that frame.
const DEADLINE_EPS_SECS: f64 = 1e-4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TonePolarity {
    Light,
    Dark,
}

impl TonePolarity {
    const fn opposite(self) -> Self {
        match self {
            Self::Light => Self::Dark,
            Self::Dark => Self::Light,
        }
    }

    const fn as_page_tone(self) -> PageTone {
        match self {
            Self::Light => PageTone::Light,
            Self::Dark => PageTone::Dark,
        }
    }

    fn split(luma: f32) -> Self {
        if luma < UNKNOWN_SPLIT { Self::Dark } else { Self::Light }
    }
}

fn outside(luma: f32) -> Option<TonePolarity> {
    if luma < DARK_THRESHOLD {
        Some(TonePolarity::Dark)
    } else if luma > LIGHT_THRESHOLD {
        Some(TonePolarity::Light)
    } else {
        None
    }
}

/// Zero-order-hold low-pass of the published band luma plus the last dark/light zone it visited.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct LumaFilter {
    at: f64,
    raw: f32,
    fast: f32,
    slow: f32,
    zone: TonePolarity,
}

impl LumaFilter {
    fn new(luma: f32, now: f64) -> Self {
        Self { at: now, raw: luma, fast: luma, slow: luma, zone: outside(luma).unwrap_or(TonePolarity::split(luma)) }
    }

    fn advance(&mut self, now: f64) {
        let dt = now - self.at;
        if dt <= 0.0 {
            return;
        }
        self.fast = self.raw + (self.fast - self.raw) * (-dt / FAST_TAU_SECS).exp() as f32;
        self.slow = self.raw + (self.slow - self.raw) * (-dt / SLOW_TAU_SECS).exp() as f32;
        self.at = now;
    }

    /// Feeds one published sample. Returns `true` when the raw luma alternated dark <-> light.
    fn sample(&mut self, luma: f32, now: f64) -> bool {
        self.advance(now);
        self.raw = luma;
        match outside(luma) {
            Some(zone) if zone != self.zone => {
                self.zone = zone;
                true
            }
            _ => false,
        }
    }

    /// When the fast signal is past `side`'s threshold: now, a predicted time, or never while the
    /// raw luma is not past it.
    fn fast_ready_at(&self, side: TonePolarity) -> f64 {
        if outside(self.fast) == Some(side) {
            return self.at;
        }
        if outside(self.raw) != Some(side) {
            return f64::INFINITY;
        }
        let threshold = if side == TonePolarity::Dark { DARK_THRESHOLD } else { LIGHT_THRESHOLD };
        let ratio = f64::from((self.fast - self.raw) / (threshold - self.raw));
        self.at + FAST_TAU_SECS * ratio.max(1.0).ln() + DEADLINE_EPS_SECS
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Origin {
    Calm,
    Guarded { calm_at: f64, lock_until: f64 },
}

/// Dwell/lock stabilizer for the floating HUD's glass tone.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum ToneStabilizer {
    #[default]
    Unseeded,
    /// Low-passing the first `SEED_SECS` of samples; commits the seed tone at `seed_at`.
    Seeding { filter: LumaFilter, seed_at: f64, base: PageTone },
    /// Calm: a reversal needs `CALM_DWELL_SECS` of raw evidence.
    Settled { tone: TonePolarity, filter: LumaFilter },
    /// Recently flipped or volatile until `calm_at`; a reversal before `lock_until` locks.
    Guarded { tone: TonePolarity, filter: LumaFilter, calm_at: f64, lock_until: f64 },
    /// Raw luma has been on the opposite side since `since`.
    Pending { tone: TonePolarity, filter: LumaFilter, since: f64, origin: Origin },
    /// Volatile signal: hold `tone` until `release_at`, which each raw alternation pushes out.
    Locked { tone: TonePolarity, filter: LumaFilter, release_at: f64 },
}

#[derive(Clone, Copy, Debug)]
pub(super) enum StabilizeEvent {
    Reset,
    Sample { luma: f32, seed_base: PageTone, now: f64, scrolling: bool },
    Tick { now: f64, scrolling: bool },
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct StabilizeEffect {
    pub(super) commit: Option<PageTone>,
    pub(super) wake_at: Option<f64>,
}

impl StabilizeEffect {
    const fn wake(at: f64) -> Self {
        Self { commit: None, wake_at: Some(at) }
    }
}

impl ToneStabilizer {
    /// Whether a seed, flip, or lock release is waiting on a deadline (needs ticks or a wake).
    pub(super) const fn awaits_deadline(&self) -> bool {
        matches!(self, Self::Seeding { .. } | Self::Pending { .. } | Self::Locked { .. })
    }

    pub(super) fn step(&mut self, ev: StabilizeEvent) -> StabilizeEffect {
        match ev {
            StabilizeEvent::Reset => {
                *self = Self::Unseeded;
                StabilizeEffect::default()
            }
            StabilizeEvent::Sample { luma, seed_base, now, scrolling } => {
                if !now.is_finite() || !luma.is_finite() {
                    return StabilizeEffect::default();
                }
                if let Self::Unseeded = self {
                    let seed_at = now + SEED_SECS;
                    *self = Self::Seeding { filter: LumaFilter::new(luma, now), seed_at, base: seed_base };
                    return StabilizeEffect::wake(seed_at);
                }
                if let Self::Seeding { base, .. } = self {
                    *base = seed_base;
                }
                let alternated = self.filter_mut().is_some_and(|f| f.sample(luma, now));
                self.evaluate(now, alternated, scrolling)
            }
            StabilizeEvent::Tick { now, scrolling } => {
                if !now.is_finite() {
                    return StabilizeEffect::default();
                }
                if let Some(f) = self.filter_mut() {
                    f.advance(now);
                }
                self.evaluate(now, false, scrolling)
            }
        }
    }

    fn filter_mut(&mut self) -> Option<&mut LumaFilter> {
        match self {
            Self::Unseeded => None,
            Self::Seeding { filter, .. }
            | Self::Settled { filter, .. }
            | Self::Guarded { filter, .. }
            | Self::Pending { filter, .. }
            | Self::Locked { filter, .. } => Some(filter),
        }
    }

    fn evaluate(&mut self, now: f64, alternated: bool, scrolling: bool) -> StabilizeEffect {
        match *self {
            Self::Unseeded => StabilizeEffect::default(),
            Self::Seeding { filter, seed_at, base } => {
                if now + DEADLINE_EPS_SECS < seed_at {
                    return StabilizeEffect::wake(seed_at);
                }
                // Prefer the low-passed tone; inside the band, trust the latest frame when it is outside.
                let tone = outside(filter.fast).or(outside(filter.raw)).unwrap_or(match base {
                    PageTone::Light => TonePolarity::Light,
                    PageTone::Dark => TonePolarity::Dark,
                    PageTone::Unknown => TonePolarity::split(filter.raw),
                });
                *self = Self::Guarded { tone, filter, calm_at: now + CALM_SECS, lock_until: now };
                StabilizeEffect { commit: Some(tone.as_page_tone()), wake_at: None }
            }
            Self::Settled { tone, filter } => self.watch(tone, filter, now, scrolling, Origin::Calm),
            Self::Guarded { tone, filter, calm_at, lock_until } => {
                // Check calm before this sample's alternation so evidence after a quiet spell gets
                // the calm dwell.
                if now + DEADLINE_EPS_SECS >= calm_at {
                    return self.watch(tone, filter, now, scrolling, Origin::Calm);
                }
                let calm_at = if alternated { calm_at.max(now + CALM_SECS) } else { calm_at };
                self.watch(tone, filter, now, scrolling, Origin::Guarded { calm_at, lock_until })
            }
            Self::Pending { tone, filter, since, origin } => {
                let origin = match origin {
                    Origin::Guarded { calm_at, lock_until } if alternated => {
                        Origin::Guarded { calm_at: calm_at.max(now + CALM_SECS), lock_until }
                    }
                    other => other,
                };
                if outside(filter.raw) != Some(tone.opposite()) {
                    *self = match origin {
                        Origin::Calm if alternated => {
                            Self::Guarded { tone, filter, calm_at: now + CALM_SECS, lock_until: now }
                        }
                        Origin::Calm => Self::Settled { tone, filter },
                        Origin::Guarded { calm_at, lock_until } => Self::Guarded { tone, filter, calm_at, lock_until },
                    };
                    return StabilizeEffect::default();
                }
                let dwell = match origin {
                    Origin::Calm if scrolling => SCROLL_DWELL_SECS,
                    Origin::Calm => CALM_DWELL_SECS,
                    Origin::Guarded { .. } => REVERSAL_DWELL_SECS,
                };
                let ready_at = (since + dwell).max(filter.fast_ready_at(tone.opposite()));
                *self = Self::Pending { tone, filter, since, origin };
                if now + DEADLINE_EPS_SECS < ready_at {
                    return StabilizeEffect { commit: None, wake_at: ready_at.is_finite().then_some(ready_at) };
                }
                self.commit_flip(tone.opposite(), filter, now, since, origin)
            }
            Self::Locked { tone, filter, release_at } => {
                let release_at = if alternated { release_at.max(now + LOCK_QUIET_SECS) } else { release_at };
                if now + DEADLINE_EPS_SECS < release_at {
                    *self = Self::Locked { tone, filter, release_at };
                    return StabilizeEffect::wake(release_at);
                }
                let next = outside(filter.slow).unwrap_or(tone);
                *self = Self::Guarded { tone: next, filter, calm_at: now + CALM_SECS, lock_until: now + LOCK_WINDOW_SECS };
                StabilizeEffect { commit: (next != tone).then_some(next.as_page_tone()), wake_at: None }
            }
        }
    }

    /// Holds `tone`, entering `Pending` when the raw luma is on the opposite side.
    fn watch(&mut self, tone: TonePolarity, filter: LumaFilter, now: f64, scrolling: bool, origin: Origin) -> StabilizeEffect {
        if outside(filter.raw) == Some(tone.opposite()) {
            *self = Self::Pending { tone, filter, since: now, origin };
            return self.evaluate(now, false, scrolling);
        }
        *self = match origin {
            Origin::Calm => Self::Settled { tone, filter },
            Origin::Guarded { calm_at, lock_until } => Self::Guarded { tone, filter, calm_at, lock_until },
        };
        StabilizeEffect::default()
    }

    /// Calm flips measure quiet time from the evidence start (`since`), guarded ones from `now`.
    fn commit_flip(&mut self, next: TonePolarity, filter: LumaFilter, now: f64, since: f64, origin: Origin) -> StabilizeEffect {
        let wake_at = match origin {
            Origin::Guarded { lock_until, .. } if now < lock_until => {
                let release_at = now + LOCK_HOLD_SECS;
                *self = Self::Locked { tone: next, filter, release_at };
                Some(release_at)
            }
            Origin::Guarded { .. } => {
                *self = Self::Guarded { tone: next, filter, calm_at: now + CALM_SECS, lock_until: now + LOCK_WINDOW_SECS };
                None
            }
            Origin::Calm => {
                *self = Self::Guarded { tone: next, filter, calm_at: since + CALM_SECS, lock_until: now + LOCK_WINDOW_SECS };
                None
            }
        };
        StabilizeEffect { commit: Some(next.as_page_tone()), wake_at }
    }
}
