//! Pure explicit state machine for per-window live performance monitoring.
//!
//! All I/O, lease acquisition/release, frame-gate mutation, redraw wakes, and snapshot projection
//! are returned as [`Effect`] values for `super` (`shell/perf/mod.rs`) to execute.

use std::rc::Rc;
use std::time::Duration;

use rune::time::Instant;
use rune_perf_monitor::{Capture, ProcessHistory};

use super::snapshot::{PerfActivity, PerfProcess, PerfSnapshot};

/// Maximum publication rate to JS (`4 Hz` ceiling, never a repeating clock).
const PUBLISH_INTERVAL: Duration = Duration::from_millis(250);

/// Single non-rearming settle delay so moving activity transitions to `Idle` once drawing stops.
const IDLE_SETTLE_SECS: f64 = 2.15;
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

/// Non-rearming idle settle schedule while [`PerfState::Visible`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum SettlePhase {
    #[default]
    Quiet,
    Armed { due_clock: f64 },
}

/// Pending publication state while [`PerfState::Visible`].
pub(super) enum PublishedView {
    None,
    Ready { snapshot: Rc<PerfSnapshot>, at: Instant },
}

impl PublishedView {
    fn snapshot(&self) -> Option<&Rc<PerfSnapshot>> {
        match self {
            Self::None => None,
            Self::Ready { snapshot, .. } => Some(snapshot),
        }
    }

    fn interval_elapsed(&self, now: Instant) -> bool {
        match self {
            Self::None => true,
            Self::Ready { at, .. } => now.saturating_duration_since(*at) >= PUBLISH_INTERVAL,
        }
    }
}

/// Reason a visible monitor must publish on the next poll even within the 250 ms ceiling.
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
        settle: SettlePhase,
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
    /// Returns whether [`step`] with `Event::Poll` would mutate state or emit a publish, lease, or
    /// gate effect. Allows `mod.rs::poll` to return early without `DerefMut` on `PERF` during
    /// cooldown, frozen, seeded, or unchanged self-image frames. Cumulative `FeedCache` deltas
    /// (`last_plugin_hits`/`last_plugin_renders`) wait and flush together on the next `step`
    /// (`WindowMonitor::record_cache` is a monotonic `saturating_add`).
    pub(super) fn needs_poll_step(
        &self,
        displayed: bool,
        clock: f64,
        now: Instant,
        capture: Capture,
        raw_gen: u64,
        proc_rev: u64,
    ) -> bool {
        match self {
            Self::Seeded { .. } => false,
            Self::Hidden { .. } => displayed,
            Self::Visible { capture_lease, settle, published, control_sync, counters } => {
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
                let settle_due = matches!(
                    settle,
                    SettlePhase::Armed { due_clock } if clock + 1e-6 >= *due_clock
                );
                let immediate = matches!(published, PublishedView::None)
                    || *control_sync != ControlSync::Clean
                    || capture_changed;
                immediate
                    || lease_mismatch
                    || ((has_new_win || has_new_proc) && interval_ok)
                    || settle_due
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
        self_image_only: bool,
        clock: f64,
        now: Instant,
        capture: Capture,
        raw_gen: u64,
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
            if matches!(prev, PerfState::Visible { .. }) {
                fx.push(Effect::SetGateVisible(false));
                fx.push(Effect::DropLease);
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
            PerfState::Visible { capture_lease, published, counters, .. },
            Event::Hide { fallback_history },
        ) => {
            fx.push(Effect::SetGateVisible(false));
            fx.push(Effect::DropLease);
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
        (PerfState::Visible { published, counters, .. }, Event::Close) => {
            fx.push(Effect::SetGateVisible(false));
            fx.push(Effect::DropLease);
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
            PerfState::Visible { capture_lease, settle, published, control_sync, counters },
            Event::Rest,
        ) => {
            if matches!(capture_lease, CaptureLease::Frozen { .. }) {
                *state = PerfState::Visible {
                    capture_lease,
                    settle,
                    published,
                    control_sync,
                    counters,
                };
            } else {
                fx.push(Effect::NoteRest);
                let next_sync = match control_sync {
                    ControlSync::NeedsPublish => ControlSync::NeedsPublish,
                    ControlSync::Clean | ControlSync::ActivityOnly => ControlSync::ActivityOnly,
                };
                // Never schedule a wake inside `on_rest`; wait for a real user wake to publish `Rest`.
                *state = PerfState::Visible {
                    capture_lease,
                    settle: SettlePhase::Quiet,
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
            PerfState::Visible { mut capture_lease, settle, published, mut counters, .. },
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
                    let retained_process = published
                        .snapshot()
                        .map(|s| s.process.clone())
                        .or(fallback_process)
                        .unwrap_or_else(PerfProcess::empty);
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
                settle,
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
            PerfState::Visible { capture_lease, published, counters, .. },
            Event::Poll { displayed: false, fallback_history, .. },
        ) => {
            fx.push(Effect::SetGateVisible(false));
            fx.push(Effect::DropLease);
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
                settle: SettlePhase::Quiet,
                published: PublishedView::None,
                control_sync: ControlSync::Clean,
                counters,
            };
        }
        (
            PerfState::Visible {
                mut capture_lease,
                settle,
                published,
                control_sync,
                mut counters,
            },
            Event::Poll {
                displayed: true,
                app_changed,
                self_image_only,
                clock,
                now,
                capture,
                raw_gen,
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
                    let retained_process = published
                        .snapshot()
                        .map(|s| s.process.clone())
                        .or(fallback_process)
                        .unwrap_or_else(PerfProcess::empty);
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
            let settle_due =
                matches!(settle, SettlePhase::Armed { due_clock } if clock + 1e-6 >= due_clock);
            let control_dirty = control_sync == ControlSync::NeedsPublish;
            let activity_dirty = control_sync == ControlSync::ActivityOnly;
            let immediate = matches!(published, PublishedView::None) || control_dirty || trigger_fired;
            let should_publish = immediate
                || activity_dirty
                || ((has_new_win || has_new_proc) && interval_ok)
                || settle_due;

            if should_publish {
                // Only bump `window.revision` when actual frame/control data changed — never on an
                // idle/rest activity transition alone, so JS keeps its existing SVG handles intact.
                let bump_win_rev = immediate || has_new_win;
                let next_win_rev =
                    if bump_win_rev { counters.win_rev.wrapping_add(1) } else { counters.win_rev };
                let only_settle =
                    settle_due && !immediate && !activity_dirty && !has_new_win && !has_new_proc;
                let self_only_draw = (!app_changed || self_image_only) && !has_new_win;
                fx.push(Effect::Publish {
                    next_win_rev,
                    has_new_win,
                    settle_due,
                    only_settle,
                    self_only_draw,
                });
            } else if self_image_only {
                // A repaint triggered purely by perf's own SVG decode finishing must not re-enter
                // `raw_gen` and restart the idle settle cycle.
                fx.push(Effect::SuppressNextSelfDraw);
            }

            *state = PerfState::Visible {
                capture_lease,
                settle,
                published,
                control_sync,
                counters,
            };
        }
        (
            PerfState::Visible { capture_lease, settle: prev_settle, mut counters, .. },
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

            // Single non-rearming settle wake:
            // - `Active` / `PhantomWake`: always settle to `Idle` once drawing stops.
            // - `Unknown`: settle when samples exist or a frame delta was observed so short bursts
            //   never stall on `"warming"`.
            // - `Rest`: settle once when a poll publishes `Rest` after a user wake (never from
            //   `on_rest`, and never re-arming when `settle_due` fired).
            let needs_settle = next_capture != Capture::Frozen
                && match next_activity {
                    PerfActivity::Active { .. } | PerfActivity::PhantomWake { .. } => true,
                    PerfActivity::Unknown => has_frames || has_new_win,
                    PerfActivity::Rest => !settle_due,
                    PerfActivity::Idle => false,
                };
            let settle = if needs_settle {
                match prev_settle {
                    SettlePhase::Armed { due_clock } if due_clock > clock + 1e-6 => {
                        SettlePhase::Armed { due_clock }
                    }
                    _ => {
                        let due_clock = clock + IDLE_SETTLE_SECS;
                        fx.push(Effect::WakeAt(due_clock));
                        SettlePhase::Armed { due_clock }
                    }
                }
            } else {
                SettlePhase::Quiet
            };
            if self_only_draw {
                fx.push(Effect::SuppressNextSelfDraw);
            }
            *state = PerfState::Visible {
                capture_lease,
                settle,
                published: PublishedView::Ready { snapshot, at: now },
                control_sync: ControlSync::Clean,
                counters,
            };
        }
        (
            PerfState::Visible { capture_lease, published, control_sync, counters, .. },
            Event::SettleNoChange,
        ) => {
            *state = PerfState::Visible {
                capture_lease,
                settle: SettlePhase::Quiet,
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
