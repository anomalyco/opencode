//! What a terminal's worker owes the UI, as an explicit machine ([`Publish`]), and the hand-off
//! of snapshots between them ([`Handoff`]).
//!
//! The worker extracts a snapshot only when the UI has read the last one, so it extracts at most
//! once per frame the UI draws, and a terminal nobody draws (a hidden tab, a window that isn't
//! painting) costs one extraction after its last frame and nothing more: its output is still fed
//! to the emulator, but no rows are built and the UI is never woken for it. Reading a snapshot
//! the worker fell behind on wakes the worker; when the reader hadn't looked for a while (a tab
//! coming back), it waits for the fresh one so the first frame shows the screen as it is.
//!
//! Under measured UI consumer pressure (sustained contention where published snapshots sit unread
//! past `PRESSURE_ENTER_US`), [`Publish`] coalesces only replaceable visual output snapshots into
//! a bounded window (`16..=33 ms`) while the worker continues ingesting PTY bytes and serving
//! interactive commands immediately without sleeping.

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use rune_core::time::Instant;

/// How long a program may hold its frame (synchronized output, `?2026`) before it shows anyway.
pub(crate) const RENDER_HOLD_TIMEOUT: Duration = Duration::from_secs(1);

/// Immediate foreground echo/flush window after user keyboard, mouse, paste, or interact input.
pub(crate) const FOREGROUND_ECHO_WINDOW: Duration = Duration::from_millis(150);

/// Measured publish-to-read lag above which replaceable visual snapshots enter pressure coalescing
/// (strictly above 60 Hz frame time so fast hardware GPUs keep zero coalescing delay).
const PRESSURE_ENTER_US: u32 = 18_000;
/// Hysteresis exit threshold below which pressure coalescing disengages.
const PRESSURE_EXIT_US: u32 = 12_000;
/// Upper bound on publish-to-read lag samples counted as active consumer pressure; longer gaps
/// indicate a hidden or idle tab returning and must not skew the active lag estimate.
const MAX_ACTIVE_LAG_US: u32 = 250_000;
/// Bounds for replaceable visual snapshot coalescing under measured CPU pressure (~60..30 Hz).
const MIN_COALESCE_WINDOW: Duration = Duration::from_millis(16);
const MAX_COALESCE_WINDOW: Duration = Duration::from_millis(33);

/// The snapshot slot between worker and UI, plus lock-free active consumer lag measurement.
#[derive(Default)]
pub(crate) struct Handoff {
    state: AtomicU8,
    /// Monotonic ns when the worker last published a snapshot (`0` before first publish).
    published_ns: AtomicU64,
    /// Monotonic ns when the UI last read a snapshot (`0` before first read).
    read_ns: AtomicU64,
    /// Smoothed active publish-to-read lag in microseconds (EWMA, 3/4 decay).
    lag_ema_us: AtomicU32,
}

/// The UI read the last snapshot: the next change publishes at once.
const READ: u8 = 0;
/// A snapshot waits for the UI.
const UNREAD: u8 = 1;
/// A snapshot waits for the UI, and the screen changed after it: reading it must wake the worker.
const WANTED: u8 = 2;

pub(crate) enum Claim {
    /// The slot is free: extract and publish.
    Publish,
    /// The UI hasn't read the last snapshot: the worker is behind until it does.
    Wait,
}

impl Handoff {
    /// The worker has a change to show.
    pub(crate) fn claim(&self) -> Claim {
        loop {
            match self.state.compare_exchange(READ, UNREAD, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Claim::Publish,
                Err(WANTED) => return Claim::Wait,
                Err(_) => {
                    if self.state.compare_exchange(UNREAD, WANTED, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                        return Claim::Wait;
                    }
                }
            }
        }
    }

    /// Marks the slot `WANTED` if the UI has not read the previous snapshot yet.
    /// Returns `true` when the previous snapshot is still unread (caller stays `Behind` with no
    /// timer armed), or `false` when the slot is `READ`.
    pub(crate) fn mark_wanted_if_unread(&self) -> bool {
        loop {
            match self.state.load(Ordering::Acquire) {
                READ => return false,
                WANTED => return true,
                _ => {
                    if self.state.compare_exchange(UNREAD, WANTED, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                        return true;
                    }
                }
            }
        }
    }

    /// The worker published its last screen whatever the UI had read (it is ending).
    pub(crate) fn published(&self) {
        self.state.store(UNREAD, Ordering::Release);
    }

    /// Records the monotonic timestamp (ns) when a snapshot finished publishing.
    pub(crate) fn note_published(&self, now_ns: u64) {
        self.published_ns.store(now_ns, Ordering::Release);
    }

    /// The UI read the snapshot at `now_ns`; true when the worker is waiting for that.
    pub(crate) fn read(&self, now_ns: u64) -> bool {
        let prev = self.state.swap(READ, Ordering::AcqRel);
        self.read_ns.store(now_ns, Ordering::Release);
        if prev != READ {
            let pub_ns = self.published_ns.load(Ordering::Acquire);
            if pub_ns != 0 && now_ns >= pub_ns {
                let lag_us = ((now_ns - pub_ns) / 1_000).min(u64::from(u32::MAX)) as u32;
                if lag_us <= MAX_ACTIVE_LAG_US {
                    let prev_ema = self.lag_ema_us.load(Ordering::Acquire);
                    let next_ema = if prev == WANTED {
                        if prev_ema == 0 {
                            lag_us
                        } else {
                            ((u64::from(prev_ema) * 3 + u64::from(lag_us)) / 4) as u32
                        }
                    } else if prev_ema > 0 {
                        // Uncontended read: allow smoothed lag to decay smoothly back to normal.
                        let sample = lag_us.min(prev_ema);
                        ((u64::from(prev_ema) * 3 + u64::from(sample)) / 4) as u32
                    } else {
                        0
                    };
                    self.lag_ema_us.store(next_ema, Ordering::Release);
                }
            }
        }
        prev == WANTED
    }

    /// Marks a synchronous `WorkerCmd::Show` snapshot consumed without perturbing `lag_ema_us`.
    /// Returns `true` if a newer change already marked `WANTED` so the caller must wake the worker.
    pub(crate) fn consume_shown(&self, now_ns: u64) -> bool {
        self.read_ns.store(now_ns, Ordering::Release);
        self.state.swap(READ, Ordering::AcqRel) == WANTED
    }

    pub(crate) fn last_read_ns(&self) -> u64 {
        self.read_ns.load(Ordering::Acquire)
    }

    pub(crate) fn lag_ema_us(&self) -> u32 {
        self.lag_ema_us.load(Ordering::Acquire)
    }
}

/// Explicit hysteresis mode for replaceable visual snapshot coalescing under CPU pressure.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PressureMode {
    #[default]
    Normal,
    Pressured,
}

impl PressureMode {
    /// Updates hysteresis from measured consumer lag and returns the replaceable-snapshot
    /// coalescing window (`Duration::ZERO` when unpressured).
    pub(crate) fn pace_window(&mut self, lag_ema_us: u32) -> Duration {
        *self = match *self {
            Self::Normal if lag_ema_us >= PRESSURE_ENTER_US => Self::Pressured,
            Self::Pressured if lag_ema_us < PRESSURE_EXIT_US => Self::Normal,
            same => same,
        };
        match *self {
            Self::Normal => Duration::ZERO,
            Self::Pressured => {
                // Target ~75% of measured consumer lag (clamped to 16..=33 ms) so fresh snapshots
                // land shortly before the UI finishes rasterizing the current frame.
                let target_us = (u64::from(lag_ema_us) * 3) / 4;
                Duration::from_micros(target_us).clamp(MIN_COALESCE_WINDOW, MAX_COALESCE_WINDOW)
            }
        }
    }
}

/// Whether a screen change may coalesce visually under CPU pressure or must publish immediately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Urgency {
    /// Interactive UI changes (scroll, selection, resize, find, theme, foreground echo, Show):
    /// never rate-limited or coalesced.
    Immediate,
    /// Streaming PTY output whose intermediate frames can be superseded under CPU pressure.
    Replaceable,
}

impl Urgency {
    #[inline]
    pub(crate) const fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Immediate, _) | (_, Self::Immediate) => Self::Immediate,
            (Self::Replaceable, Self::Replaceable) => Self::Replaceable,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Publish {
    /// The UI has, or can read, the screen as it is.
    Current,
    /// The screen changed after the snapshot the UI hasn't read yet; `urgency` remembers whether
    /// any queued change must publish immediately once the UI reads the parked snapshot.
    Behind { urgency: Urgency },
    /// Replaceable visual output is coalescing under measured CPU pressure until `until`;
    /// PTY ingestion continues unblocked and the final screen always publishes at `until`.
    Coalescing { until: Instant },
    /// The program holds its frame (`?2026`) since `since`; `urgency` remembers whether an
    /// immediate change arrived before or during the hold.
    Held { since: Instant, urgency: Urgency },
}

/// What the worker does after a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Nothing,
    /// Extract a snapshot and hand it over.
    Publish,
}

/// What happened to the worker's screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// Output, scrolling, selection, a resize or a theme changed the screen; `held` is whether the
    /// program is holding its frame.
    Changed { held: bool, urgency: Urgency },
    /// The worker woke: the UI may have read the snapshot, or a hold/coalesce deadline elapsed.
    Woke { held: bool, immediate: bool },
    /// Synchronous flush for a returning viewer (`WorkerCmd::Show`).
    Show { held: bool },
}

impl Publish {
    /// When the worker must wake without input: the end of a hold or coalescing window.
    pub(crate) fn deadline(self) -> Option<Instant> {
        match self {
            Publish::Held { since, .. } => Some(since + RENDER_HOLD_TIMEOUT),
            Publish::Coalescing { until } => Some(until),
            Publish::Current | Publish::Behind { .. } => None,
        }
    }

    pub(crate) fn step(
        self,
        event: Event,
        now: Instant,
        pace_window: Duration,
        since_anchor: Duration,
        handoff: &Handoff,
    ) -> (Publish, Action) {
        let show_now = |pending: Urgency| match handoff.claim() {
            Claim::Publish => (Publish::Current, Action::Publish),
            Claim::Wait => (Publish::Behind { urgency: pending }, Action::Nothing),
        };
        let show_replaceable = || {
            if pace_window.is_zero() || since_anchor >= pace_window {
                return show_now(Urgency::Replaceable);
            }
            if handoff.mark_wanted_if_unread() {
                return (Publish::Behind { urgency: Urgency::Replaceable }, Action::Nothing);
            }
            let remaining = pace_window.saturating_sub(since_anchor);
            (Publish::Coalescing { until: now + remaining }, Action::Nothing)
        };
        let event_urgency = |ev: Event| match ev {
            Event::Changed { urgency, .. } => urgency,
            Event::Woke { immediate: true, .. } | Event::Show { .. } => Urgency::Immediate,
            Event::Woke { immediate: false, .. } => Urgency::Replaceable,
        };
        let pending_urgency = |state: Publish| match state {
            Publish::Behind { urgency } | Publish::Held { urgency, .. } => urgency,
            Publish::Current | Publish::Coalescing { .. } => Urgency::Replaceable,
        };
        match (self, event) {
            (
                Publish::Held { since, urgency: prev },
                ev @ (Event::Changed { held: true, .. }
                | Event::Woke { held: true, .. }
                | Event::Show { held: true }),
            ) if now.duration_since(since) < RENDER_HOLD_TIMEOUT => (
                Publish::Held { since, urgency: prev.merge(event_urgency(ev)) },
                Action::Nothing,
            ),
            (Publish::Held { urgency: prev, .. }, ev) => match prev.merge(event_urgency(ev)) {
                Urgency::Immediate => show_now(Urgency::Immediate),
                Urgency::Replaceable => show_replaceable(),
            },
            // Mid-frame: the screen shows once the program finishes the frame.
            (state, ev @ Event::Changed { held: true, .. })
            | (
                state @ (Publish::Behind { .. } | Publish::Coalescing { .. }),
                ev @ (Event::Woke { held: true, .. } | Event::Show { held: true }),
            ) => (
                Publish::Held { since: now, urgency: pending_urgency(state).merge(event_urgency(ev)) },
                Action::Nothing,
            ),
            (_, Event::Show { held: false })
            | (_, Event::Changed { held: false, urgency: Urgency::Immediate })
            | (
                Publish::Behind { urgency: Urgency::Immediate },
                Event::Changed { held: false, urgency: Urgency::Replaceable }
                | Event::Woke { held: false, .. },
            )
            | (
                Publish::Behind { urgency: Urgency::Replaceable },
                Event::Woke { held: false, immediate: true },
            ) => show_now(Urgency::Immediate),
            (Publish::Coalescing { until }, Event::Changed { held: false, urgency: Urgency::Replaceable }) => {
                if now >= until || pace_window.is_zero() {
                    show_now(Urgency::Replaceable)
                } else if handoff.mark_wanted_if_unread() {
                    (Publish::Behind { urgency: Urgency::Replaceable }, Action::Nothing)
                } else {
                    (Publish::Coalescing { until }, Action::Nothing)
                }
            }
            (Publish::Coalescing { until }, Event::Woke { held: false, immediate }) => {
                if immediate {
                    show_now(Urgency::Immediate)
                } else if now >= until || pace_window.is_zero() {
                    show_now(Urgency::Replaceable)
                } else if handoff.mark_wanted_if_unread() {
                    (Publish::Behind { urgency: Urgency::Replaceable }, Action::Nothing)
                } else {
                    (Publish::Coalescing { until }, Action::Nothing)
                }
            }
            (
                Publish::Current | Publish::Behind { urgency: Urgency::Replaceable },
                Event::Changed { held: false, urgency: Urgency::Replaceable },
            )
            | (
                Publish::Behind { urgency: Urgency::Replaceable },
                Event::Woke { held: false, immediate: false },
            ) => show_replaceable(),
            (Publish::Current, Event::Woke { .. } | Event::Show { held: true }) => {
                (self, Action::Nothing)
            }
        }
    }
}

impl crate::TerminalSession {
    /// Approximate retained heap bytes for this session's `Arc<SharedState>`, published snapshot,
    /// off-screen worker row cache, queued events, and selection/status strings (strictly
    /// non-blocking via `try_lock`).
    pub fn estimated_bytes(&self) -> usize {
        use std::sync::Arc;
        use crate::types::VtEvent;
        let snap = self
            .shared
            .snapshot
            .try_lock()
            .map(|guard| Arc::clone(&*guard))
            .map_or(0, |s| s.estimated_bytes());
        let worker = self.shared.worker_cache_bytes.load(Ordering::Relaxed);
        let selected = self
            .shared
            .selected_text
            .try_lock()
            .map_or(0, |g| g.as_ref().map_or(0, String::capacity));
        let status = self.shared.status.try_lock().map_or(0, |g| match &*g {
            crate::SessionStatus::Failed(msg) => msg.capacity(),
            _ => 0,
        });
        let events = self.shared.events.try_lock().map_or(0, |evs| {
            let items = evs.capacity().saturating_mul(std::mem::size_of::<VtEvent>());
            let strings = evs
                .iter()
                .map(|e| match e {
                    VtEvent::TitleChanged(s) | VtEvent::PwdChanged(s) => s.capacity(),
                    VtEvent::Bell | VtEvent::RenderHold(_) => 0,
                })
                .fold(0usize, usize::saturating_add);
            items.saturating_add(strings)
        });
        std::mem::size_of::<crate::pty::SharedState>()
            .saturating_add(snap)
            .saturating_add(worker)
            .saturating_add(selected)
            .saturating_add(status)
            .saturating_add(events)
    }
}
