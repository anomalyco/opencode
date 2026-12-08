//! Pure explicit state machine for per-window live performance monitoring.
//!
//! All I/O, lease acquisition/release, frame-gate mutation, redraw wakes, and snapshot projection
//! are returned as [`Effect`] values for `super` (`shell/perf/mod.rs`) to execute.

use std::rc::Rc;
use std::time::Duration;

use rune::time::Instant;
use rune_perf_monitor::{Capture, ProcessHistory};

use super::snapshot::{PerfActivity, PerfProcess, PerfSnapshot, ProcessStatus};

/// Faster initial publication ceiling (`4 Hz`) while the panel still lacks its first frame or
/// first OS memory sample so opening or resetting populates promptly instead of holding `—` for 1 s.
const WARMUP_INTERVAL: Duration = Duration::from_millis(250);

/// One-shot trailing flush delay matching [`WARMUP_INTERVAL`] during initial panel warmup.
const WARMUP_TRAILING_SECS: f64 = 0.25;

/// Maximum steady-state scalar publication rate to JS (`1 Hz` ceiling, never a repeating clock).
/// Live GPU bar charts (`ui.perfChart` via `El::shape_with_rev`) keep animating at full display
/// rate inside paint via passive `drawn_gen`, while user control actions and upward ceiling
/// step-ups still flush immediately.
const PUBLISH_INTERVAL: Duration = Duration::from_millis(1000);

/// One-shot trailing flush delay matching [`PUBLISH_INTERVAL`] so a burst ending mid-cooldown
/// flushes its final settled 1 Hz scalar numbers once without spinning.
const TRAILING_FLUSH_SECS: f64 = 1.0;

/// Single non-rearming settle delay so moving activity transitions to `Idle` once drawing stops.
const IDLE_SETTLE_SECS: f64 = 2.15;

/// Explicit marker replacing a `bool` for whether `lifecycle::poll` settled strictly `perf`'s own
/// decoded image(s).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PendingImageDecode {
    #[default]
    None,
    SelfOnly,
}

/// Shared monotonic counters carried across `Hidden <-> Visible` transitions.
#[derive(Clone, Copy, Debug)]
pub(super) struct Counters {
    pub(super) last_capture: Capture,
    pub(super) last_raw_gen: u64,
    pub(super) last_proc_rev: u64,
    pub(super) win_rev: u64,
    pub(super) pub_rev: u64,
    pub(super) last_plugin_hits: u64,
    pub(super) last_plugin_renders: u64,
}

impl Default for Counters {
    fn default() -> Self {
        Self {
            last_capture: Capture::Live,
            last_raw_gen: 0,
            last_proc_rev: u64::MAX,
            win_rev: 0,
            pub_rev: 0,
            last_plugin_hits: 0,
            last_plugin_renders: 0,
        }
    }
}

/// Whether a visible monitor is actively sampling OS memory or frozen on a retained view.
pub(super) enum CaptureLease {
    Live,
    Frozen {
        retained_process: PerfProcess,
        retained_history: Option<ProcessHistory>,
    },
}

/// Non-rearming trailing-flush and idle-settle schedule while [`PerfState::Visible`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum IdleTimer {
    #[default]
    Quiet,
    TrailingFlush { due_clock: f64 },
    IdleSettle { due_clock: f64 },
}

/// Pending publication state while [`PerfState::Visible`].
pub(super) enum PublishedView {
    None,
    Ready { snapshot: Rc<PerfSnapshot>, at: Instant, at_clock: f64 },
}

impl PublishedView {
    fn snapshot(&self) -> Option<&Rc<PerfSnapshot>> {
        match self {
            Self::None => None,
            Self::Ready { snapshot, .. } => Some(snapshot),
        }
    }

    fn is_warming(&self) -> bool {
        match self {
            Self::None => true,
            Self::Ready { snapshot, .. } => {
                (snapshot.window.latency.count == 0 && snapshot.window.frames.is_empty())
                    || snapshot.process.status == ProcessStatus::Waiting
            }
        }
    }

    fn interval_elapsed(&self, now: Instant) -> bool {
        match self {
            Self::None => true,
            Self::Ready { at, .. } => {
                let interval = if self.is_warming() { WARMUP_INTERVAL } else { PUBLISH_INTERVAL };
                now.saturating_duration_since(*at) >= interval
            }
        }
    }

    fn ceil_rose(&self, ceil_ms: f32) -> bool {
        self.snapshot()
            .and_then(|s| s.window.ceil_ms)
            .is_some_and(|prev| ceil_ms.is_finite() && ceil_ms > prev)
    }

    fn trailing_due_clock(&self, clock: f64) -> f64 {
        let delay = if self.is_warming() { WARMUP_TRAILING_SECS } else { TRAILING_FLUSH_SECS };
        match self {
            Self::None => clock + delay,
            Self::Ready { at_clock, .. } => (at_clock + delay).max(clock + 1e-3),
        }
    }
}

/// Prefers `fallback` (the latest ingested OS memory sample) when it has a newer revision than
/// the last published snapshot without regressing an `Available` sample back to `Waiting`.
fn pick_frozen_process(published: &PublishedView, fallback: Option<PerfProcess>) -> PerfProcess {
    match (published.snapshot().map(|s| &s.process), fallback) {
        (Some(prev), Some(fresh))
            if fresh.revision > prev.revision
                && (fresh.status != ProcessStatus::Waiting
                    || prev.status == ProcessStatus::Waiting) =>
        {
            fresh
        }
        (Some(prev), _) => prev.clone(),
        (None, Some(fresh)) => fresh,
        (None, None) => PerfProcess::empty(),
    }
}

/// Reason a visible monitor must publish on the next poll even within the 1000 ms ceiling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ControlSync {
    #[default]
    Clean,
    ActivityOnly,
    NeedsPublish,
}

/// Single explicit per-window performance monitor state machine.
pub(super) enum PerfState {
    /// Not displayed (or window hidden/minimized/closed). Zero leases, zero scheduled wakes.
    Hidden {
        retained: Option<Rc<PerfSnapshot>>,
        retained_history: Option<ProcessHistory>,
        counters: Counters,
    },
    /// Actively displayed in a visible global window slot (`window.bottom` or `window.right`).
    Visible {
        capture_lease: CaptureLease,
        timer: IdleTimer,
        published: PublishedView,
        control_sync: ControlSync,
        counters: Counters,
    },
    /// Deterministic frozen snapshot installed strictly for headless `--snap` scenes.
    Seeded {
        snapshot: Rc<PerfSnapshot>,
        pub_rev: u64,
    },
}

impl PerfState {
    /// Returns whether [`step`] with `Event::Poll` would mutate state or emit a publish, wake,
    /// lease, or gate effect. Allows `mod.rs::poll` to return early without `DerefMut` on `PERF`
    /// during cooldown (once `TrailingFlush` is armed), frozen, seeded, or unchanged frames.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn needs_poll_step(
        &self,
        displayed: bool,
        clock: f64,
        now: Instant,
        capture: Capture,
        raw_gen: u64,
        ceil_ms: f32,
        proc_rev: u64,
    ) -> bool {
        match self {
            Self::Seeded { .. } => false,
            Self::Hidden { .. } => displayed,
            Self::Visible { capture_lease, timer, published, control_sync, counters } => {
                if !displayed {
                    return true;
                }
                let capture_changed = capture != counters.last_capture;
                let lease_mismatch = (capture == Capture::Frozen)
                    != matches!(capture_lease, CaptureLease::Frozen { .. });
                let effective_proc_rev = match capture_lease {
                    CaptureLease::Live => proc_rev,
                    CaptureLease::Frozen { retained_process, .. } => retained_process.revision,
                };
                let has_new_win = raw_gen != counters.last_raw_gen;
                let has_new_proc = effective_proc_rev != counters.last_proc_rev;
                let interval_ok = published.interval_elapsed(now);
                let ceil_rose = published.ceil_rose(ceil_ms);
                let timer_due = match timer {
                    IdleTimer::Quiet => false,
                    IdleTimer::TrailingFlush { due_clock }
                    | IdleTimer::IdleSettle { due_clock } => clock + 1e-6 >= *due_clock,
                };
                let arm_trailing = (has_new_win || (has_new_proc && published.is_warming()))
                    && !interval_ok
                    && capture != Capture::Frozen
                    && !matches!(timer, IdleTimer::TrailingFlush { .. });
                let immediate = matches!(published, PublishedView::None)
                    || *control_sync != ControlSync::Clean
                    || capture_changed
                    || ceil_rose;
                immediate
                    || lease_mismatch
                    || ((has_new_win || has_new_proc) && interval_ok)
                    || timer_due
                    || arm_trailing
            }
        }
    }
}

impl Default for PerfState {
    fn default() -> Self {
        Self::Hidden { retained: None, retained_history: None, counters: Counters::default() }
    }
}

/// Inputs to the pure [`step`] transition function.
pub(super) enum Event {
    Hide {
        fallback_history: Option<ProcessHistory>,
    },
    Close,
    Rest,
    ControlApplied {
        capture_after: Capture,
        reset_cache_baseline: bool,
        hits: u64,
        renders: u64,
        fallback_process: Option<PerfProcess>,
        fallback_history: Option<ProcessHistory>,
    },
    Poll {
        displayed: bool,
        app_changed: bool,
        pending_image: PendingImageDecode,
        clock: f64,
        now: Instant,
        capture: Capture,
        raw_gen: u64,
        ceil_ms: f32,
        proc_rev: u64,
        hits: u64,
        renders: u64,
        fallback_process: Option<PerfProcess>,
        fallback_history: Option<ProcessHistory>,
    },
    Published {
        snapshot: Rc<PerfSnapshot>,
        now: Instant,
        clock: f64,
        raw_gen: u64,
        win_rev: u64,
        has_new_win: bool,
        settle_due: bool,
        self_only_draw: bool,
    },
    SettleNoChange,
    InstallSeeded(Rc<PerfSnapshot>),
}

/// Side effects emitted by [`step`] and executed by the caller.
pub(super) enum Effect {
    SetGateVisible(bool),
    AcquireLease,
    DropLease,
    FeedCache { hits: u64, misses: u64 },
    NoteRest,
    Publish {
        next_win_rev: u64,
        has_new_win: bool,
        settle_due: bool,
        only_settle: bool,
        self_only_draw: bool,
    },
    WakeAt(f64),
    CancelWake,
    SuppressNextSelfDraw,
}

pub(super) fn step(state: &mut PerfState, event: Event) -> Vec<Effect> {
    let mut fx = Vec::new();
    match (std::mem::take(state), event) {
        (PerfState::Seeded { pub_rev, .. }, Event::InstallSeeded(next)) => {
            *state = PerfState::Seeded { snapshot: next, pub_rev: pub_rev.wrapping_add(1).max(1) };
        }
        (prev, Event::InstallSeeded(next)) => {
            let next_rev = match &prev {
                PerfState::Hidden { counters, .. } | PerfState::Visible { counters, .. } => {
                    counters.pub_rev.wrapping_add(1).max(1)
                }
                PerfState::Seeded { pub_rev, .. } => pub_rev.wrapping_add(1).max(1),
            };
            if let PerfState::Visible { timer, .. } = &prev {
                fx.push(Effect::SetGateVisible(false));
                fx.push(Effect::DropLease);
                if *timer != IdleTimer::Quiet {
                    fx.push(Effect::CancelWake);
                }
            }
            *state = PerfState::Seeded { snapshot: next, pub_rev: next_rev };
        }
        (seeded @ PerfState::Seeded { .. }, _) => {
            *state = seeded;
        }
        (PerfState::Hidden { retained, retained_history, counters }, Event::Hide { .. }) => {
            *state = PerfState::Hidden { retained, retained_history, counters };
        }
        (
            PerfState::Visible { capture_lease, timer, published, counters, .. },
            Event::Hide { fallback_history },
        ) => {
            fx.push(Effect::SetGateVisible(false));
            fx.push(Effect::DropLease);
            if timer != IdleTimer::Quiet {
                fx.push(Effect::CancelWake);
            }
            let retained_history = match capture_lease {
                CaptureLease::Frozen { retained_history, .. } => retained_history,
                CaptureLease::Live => fallback_history,
            };
            *state = PerfState::Hidden {
                retained: published.snapshot().cloned(),
                retained_history,
                counters,
            };
        }
        (PerfState::Hidden { retained, counters, .. }, Event::Close) => {
            *state = PerfState::Hidden { retained, retained_history: None, counters };
        }
        (PerfState::Visible { timer, published, counters, .. }, Event::Close) => {
            fx.push(Effect::SetGateVisible(false));
            fx.push(Effect::DropLease);
            if timer != IdleTimer::Quiet {
                fx.push(Effect::CancelWake);
            }
            *state = PerfState::Hidden {
                retained: published.snapshot().cloned(),
                retained_history: None,
                counters,
            };
        }
        (hidden @ PerfState::Hidden { .. }, Event::Rest) => {
            *state = hidden;
        }
        (
            PerfState::Visible { capture_lease, timer, published, control_sync, counters },
            Event::Rest,
        ) => {
            if matches!(capture_lease, CaptureLease::Frozen { .. }) {
                *state = PerfState::Visible {
                    capture_lease,
                    timer,
                    published,
                    control_sync,
                    counters,
                };
            } else {
                fx.push(Effect::NoteRest);
                if timer != IdleTimer::Quiet {
                    fx.push(Effect::CancelWake);
                }
                let next_sync = match control_sync {
                    ControlSync::NeedsPublish => ControlSync::NeedsPublish,
                    ControlSync::Clean | ControlSync::ActivityOnly => ControlSync::ActivityOnly,
                };
                // Never schedule a wake inside `on_rest`; wait for a real user wake to publish `Rest`.
                *state = PerfState::Visible {
                    capture_lease,
                    timer: IdleTimer::Quiet,
                    published,
                    control_sync: next_sync,
                    counters,
                };
            }
        }
        (
            PerfState::Hidden { retained, retained_history, mut counters },
            Event::ControlApplied { capture_after, reset_cache_baseline, hits, renders, .. },
        ) => {
            counters.last_capture = capture_after;
            if reset_cache_baseline {
                counters.last_plugin_hits = hits;
                counters.last_plugin_renders = renders;
            }
            let retained_history = if capture_after == Capture::Frozen {
                retained_history
            } else {
                None
            };
            *state = PerfState::Hidden { retained, retained_history, counters };
        }
        (
            PerfState::Visible { mut capture_lease, timer, published, mut counters, .. },
            Event::ControlApplied {
                capture_after,
                reset_cache_baseline,
                hits,
                renders,
                fallback_process,
                fallback_history,
            },
        ) => {
            counters.last_capture = capture_after;
            if reset_cache_baseline {
                counters.last_plugin_hits = hits;
                counters.last_plugin_renders = renders;
            }
            if capture_after == Capture::Frozen {
                if matches!(capture_lease, CaptureLease::Live) {
                    let retained_process = pick_frozen_process(&published, fallback_process);
                    capture_lease = CaptureLease::Frozen {
                        retained_process,
                        retained_history: fallback_history,
                    };
                    fx.push(Effect::DropLease);
                }
            } else if matches!(capture_lease, CaptureLease::Frozen { .. }) {
                capture_lease = CaptureLease::Live;
                fx.push(Effect::AcquireLease);
            }
            *state = PerfState::Visible {
                capture_lease,
                timer,
                published,
                control_sync: ControlSync::NeedsPublish,
                counters,
            };
        }
        (
            PerfState::Hidden { retained, retained_history, counters },
            Event::Poll { displayed: false, .. },
        ) => {
            *state = PerfState::Hidden { retained, retained_history, counters };
        }
        (
            PerfState::Visible { capture_lease, timer, published, counters, .. },
            Event::Poll { displayed: false, fallback_history, .. },
        ) => {
            fx.push(Effect::SetGateVisible(false));
            fx.push(Effect::DropLease);
            if timer != IdleTimer::Quiet {
                fx.push(Effect::CancelWake);
            }
            let retained_history = match capture_lease {
                CaptureLease::Frozen { retained_history, .. } => retained_history,
                CaptureLease::Live => fallback_history,
            };
            *state = PerfState::Hidden {
                retained: published.snapshot().cloned(),
                retained_history,
                counters,
            };
        }
        (
            PerfState::Hidden { retained, retained_history, mut counters },
            Event::Poll {
                displayed: true,
                capture,
                hits,
                renders,
                fallback_process,
                fallback_history,
                ..
            },
        ) => {
            fx.push(Effect::SetGateVisible(true));
            counters.last_plugin_hits = hits;
            counters.last_plugin_renders = renders;
            counters.last_capture = capture;
            let capture_lease = if capture == Capture::Frozen {
                let retained_process = retained
                    .as_ref()
                    .map(|s| s.process.clone())
                    .or(fallback_process)
                    .unwrap_or_else(PerfProcess::empty);
                CaptureLease::Frozen {
                    retained_process,
                    retained_history: retained_history.or(fallback_history),
                }
            } else {
                fx.push(Effect::AcquireLease);
                CaptureLease::Live
            };
            let next_win_rev = counters.win_rev.wrapping_add(1);
            fx.push(Effect::Publish {
                next_win_rev,
                has_new_win: true,
                settle_due: false,
                only_settle: false,
                self_only_draw: false,
            });
            *state = PerfState::Visible {
                capture_lease,
                timer: IdleTimer::Quiet,
                published: PublishedView::None,
                control_sync: ControlSync::Clean,
                counters,
            };
        }
        (
            PerfState::Visible {
                mut capture_lease,
                mut timer,
                published,
                control_sync,
                mut counters,
            },
            Event::Poll {
                displayed: true,
                app_changed,
                pending_image,
                clock,
                now,
                capture,
                raw_gen,
                ceil_ms,
                proc_rev,
                hits,
                renders,
                fallback_process,
                fallback_history,
            },
        ) => {
            let trigger_fired =
                counters.last_capture == Capture::ArmedTrigger && capture == Capture::Frozen;
            counters.last_capture = capture;

            if capture == Capture::Frozen {
                if matches!(capture_lease, CaptureLease::Live) {
                    let retained_process = pick_frozen_process(&published, fallback_process);
                    capture_lease = CaptureLease::Frozen {
                        retained_process,
                        retained_history: fallback_history,
                    };
                    fx.push(Effect::DropLease);
                }
            } else {
                if matches!(capture_lease, CaptureLease::Frozen { .. }) {
                    capture_lease = CaptureLease::Live;
                    fx.push(Effect::AcquireLease);
                }
                let dh = hits.saturating_sub(counters.last_plugin_hits);
                let dr = renders.saturating_sub(counters.last_plugin_renders);
                counters.last_plugin_hits = hits;
                counters.last_plugin_renders = renders;
                if dh > 0 || dr > 0 {
                    fx.push(Effect::FeedCache { hits: dh, misses: dr });
                }
            }

            let effective_proc_rev = match &capture_lease {
                CaptureLease::Live => proc_rev,
                CaptureLease::Frozen { retained_process, .. } => retained_process.revision,
            };
            let has_new_win = raw_gen != counters.last_raw_gen;
            let has_new_proc = effective_proc_rev != counters.last_proc_rev;
            let interval_ok = published.interval_elapsed(now);
            let ceil_rose = published.ceil_rose(ceil_ms);
            let trailing_due = matches!(
                timer,
                IdleTimer::TrailingFlush { due_clock } if clock + 1e-6 >= due_clock
            );
            let settle_due = matches!(
                timer,
                IdleTimer::IdleSettle { due_clock } if clock + 1e-6 >= due_clock
            );
            let control_dirty = control_sync == ControlSync::NeedsPublish;
            let activity_dirty = control_sync == ControlSync::ActivityOnly;
            let immediate = matches!(published, PublishedView::None)
                || control_dirty
                || trigger_fired
                || ceil_rose;
            let should_publish = immediate
                || activity_dirty
                || ((has_new_win || has_new_proc) && interval_ok)
                || trailing_due
                || settle_due;
            let is_self_img = pending_image == PendingImageDecode::SelfOnly;

            if should_publish {
                // Only bump `window.revision` when actual frame/control/ceiling data changed —
                // never on an idle/rest activity transition alone.
                let bump_win_rev = immediate || has_new_win;
                let next_win_rev =
                    if bump_win_rev { counters.win_rev.wrapping_add(1) } else { counters.win_rev };
                let only_settle = (settle_due || trailing_due)
                    && !immediate
                    && !activity_dirty
                    && !has_new_win
                    && !has_new_proc;
                // Any publish fired without an app-side mutation (`TrailingFlush`, `IdleSettle`,
                // 1 Hz memory tick, or self-image decode) is tagged `IgnoreNextUnprompted` so it
                // never bumps `raw_gen` into a self-observation loop (`LiveBarRing` stays 1:1 with
                // `WindowMonitor` via passive `drawn_gen`); post-poll input or trigger freeze bypasses.
                let self_only_draw = !app_changed || is_self_img;
                fx.push(Effect::Publish {
                    next_win_rev,
                    has_new_win,
                    settle_due,
                    only_settle,
                    self_only_draw,
                });
            } else {
                if (has_new_win || (has_new_proc && published.is_warming()))
                    && !interval_ok
                    && capture != Capture::Frozen
                    && !matches!(timer, IdleTimer::TrailingFlush { .. })
                {
                    let due_clock = published.trailing_due_clock(clock);
                    fx.push(Effect::WakeAt(due_clock));
                    timer = IdleTimer::TrailingFlush { due_clock };
                }
                if is_self_img {
                    fx.push(Effect::SuppressNextSelfDraw);
                }
            }

            *state = PerfState::Visible {
                capture_lease,
                timer,
                published,
                control_sync,
                counters,
            };
        }
        (
            PerfState::Visible { capture_lease, timer: prev_timer, mut counters, .. },
            Event::Published {
                snapshot,
                now,
                clock,
                raw_gen,
                win_rev,
                has_new_win,
                settle_due,
                self_only_draw,
            },
        ) => {
            let next_activity = snapshot.window.activity;
            let next_capture = snapshot.window.capture;
            let has_frames =
                snapshot.window.latency.count > 0 || !snapshot.window.frames.is_empty();
            counters.win_rev = win_rev;
            counters.last_raw_gen = raw_gen;
            counters.last_proc_rev = snapshot.process.revision;
            counters.pub_rev = counters.pub_rev.wrapping_add(1);

            // Single non-rearming idle-settle wake (`TrailingFlush` always transitions to
            // `IdleSettle` or `Quiet` once flushed; never arm an idle wake for `CeilState`).
            let needs_settle = next_capture != Capture::Frozen
                && match next_activity {
                    PerfActivity::Active { .. } | PerfActivity::PhantomWake { .. } => true,
                    PerfActivity::Unknown => has_frames || has_new_win,
                    PerfActivity::Rest => !settle_due,
                    PerfActivity::Idle => false,
                };
            let timer = if needs_settle {
                match prev_timer {
                    IdleTimer::IdleSettle { due_clock } if due_clock > clock + 1e-6 => {
                        IdleTimer::IdleSettle { due_clock }
                    }
                    _ => {
                        let due_clock = clock + IDLE_SETTLE_SECS;
                        fx.push(Effect::WakeAt(due_clock));
                        IdleTimer::IdleSettle { due_clock }
                    }
                }
            } else {
                if prev_timer != IdleTimer::Quiet {
                    fx.push(Effect::CancelWake);
                }
                IdleTimer::Quiet
            };
            if self_only_draw {
                fx.push(Effect::SuppressNextSelfDraw);
            }
            *state = PerfState::Visible {
                capture_lease,
                timer,
                published: PublishedView::Ready { snapshot, at: now, at_clock: clock },
                control_sync: ControlSync::Clean,
                counters,
            };
        }
        (
            PerfState::Visible { capture_lease, timer, published, control_sync, counters },
            Event::SettleNoChange,
        ) => {
            if timer != IdleTimer::Quiet {
                fx.push(Effect::CancelWake);
            }
            *state = PerfState::Visible {
                capture_lease,
                timer: IdleTimer::Quiet,
                published,
                control_sync,
                counters,
            };
        }
        (other, Event::Published { .. } | Event::SettleNoChange) => {
            *state = other;
        }
    }
    fx
}
