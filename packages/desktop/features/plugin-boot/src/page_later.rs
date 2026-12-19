//! Explicit single-flight pacing state machine for `wasm32` post-first-frame deferred plugin
//! startup (`deferred::start_one_later`).
//!
//! Spaces unrecorded built-in JS VM boots across idle browser turns after initial load settles,
//! preventing back-to-back main-thread freezes on mobile Safari while ensuring duplicate
//! `plugin-later` timers can never stack across re-entrant calls and slow/stalled transcript
//! loads can never starve deferred recording indefinitely.

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::time::Duration;

use rune::Tx;

use super::host::{HostQuery, PluginBootHost};

/// Initial settle window after post-first-frame store hydration before background plugin
/// recording begins on `wasm32`: lets Frame 0, initial server connect, transcript hydration,
/// WebGPU handover, and lazy fonts/icons finish without main-thread contention.
pub(super) const PAGE_LATER_AFTER: Duration = Duration::from_millis(2500);

/// Quiet-input window required before starting the next unrecorded built-in on `wasm32`:
/// Safari takes 200-650 ms per built-in JS VM boot, so typing, tapping, or scrolling pushes
/// background recording back until the page is quiet.
pub(super) const PAGE_IDLE: Duration = Duration::from_millis(1500);

/// Breather left between consecutive deferred plugin boots (and after `app_half::ensure` or
/// busy-frame deferrals) so browser input, paint, scrolling, and animations stay responsive.
pub(super) const PAGE_LATER_GAP: Duration = Duration::from_millis(350);

/// Maximum consecutive `PAGE_LATER_GAP` deferrals granted to an in-flight transcript fetch per
/// boot step (`4 * 350 ms = 1.4 s` past the `2.5 s` initial settle), preventing slow or stalled
/// servers from starving deferred plugin recording or spinning 350 ms wakes indefinitely.
const MAX_LOAD_DEFERS: u8 = 4;

/// Why a due `wasm32` deferred-boot timer should defer before stepping the next plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeferReason {
    /// Page is idle enough to step one deferred plugin now.
    None,
    /// Recent user input, waiting input, pointer press/drag, resize drag, or active scroll/inertia.
    Interactive(Duration),
    /// Active session transcript fetch is still awaiting its initial page (`!received`).
    TranscriptLoading,
}

/// Explicit single-flight pacing state for `wasm32` deferred plugin startup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageLaterState {
    /// No deferred-boot timer is in flight; `next_token` is the next generation to arm.
    Idle { next_token: u64 },
    /// Exactly one `plugin-later` timer with generation `token` is in flight; `load_defers`
    /// bounds consecutive transcript-load deferrals before proceeding.
    Scheduled { token: u64, load_defers: u8 },
    /// Executing one deferred-boot step (`app_half::ensure` or adopting one plugin); re-entrant
    /// `Schedule` events are ignored until `StepFinished` arms the next gap or settles `Idle`.
    Stepping { next_token: u64 },
}

impl Default for PageLaterState {
    fn default() -> Self {
        Self::Idle { next_token: 1 }
    }
}

/// Input events driving [`PageLaterState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageLaterEvent {
    /// Request to arm the initial deferred-boot timer after `after` when `has_more` is true.
    Schedule { after: Duration, has_more: bool },
    /// A `plugin-later` timer fired with its generation `token`.
    TimerFired {
        token: u64,
        has_more: bool,
        defer: DeferReason,
    },
    /// One deferred-boot step completed; arm the next [`PAGE_LATER_GAP`] if `has_more` is true.
    StepFinished { has_more: bool },
    /// The deferred boot queue drained outside the timer callback (e.g. via on-demand adoption).
    Drained,
}

/// Side effect returned by [`step`] for the caller (`boot`) to execute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageLaterEffect {
    /// No timer change and no plugin boot step to run.
    None,
    /// Spawn one `plugin-later` timer task carrying generation `token` after `after`.
    ArmTimer { token: u64, after: Duration },
    /// Advance deferred boot by one step now, then report [`PageLaterEvent::StepFinished`].
    RunStep,
}

/// Pure state transition function for [`PageLaterState`].
pub fn step(state: &mut PageLaterState, event: PageLaterEvent) -> PageLaterEffect {
    match (*state, event) {
        (PageLaterState::Idle { next_token }, PageLaterEvent::Schedule { after, has_more }) => {
            if !has_more {
                return PageLaterEffect::None;
            }
            *state = PageLaterState::Scheduled { token: next_token, load_defers: 0 };
            PageLaterEffect::ArmTimer { token: next_token, after }
        }
        (
            PageLaterState::Scheduled { token, .. },
            PageLaterEvent::Schedule { has_more: false, .. },
        ) => {
            *state = PageLaterState::Idle { next_token: token.wrapping_add(1) };
            PageLaterEffect::None
        }
        (
            PageLaterState::Scheduled { .. } | PageLaterState::Stepping { .. },
            PageLaterEvent::Schedule { .. },
        ) => PageLaterEffect::None,
        (
            PageLaterState::Scheduled { token: armed, load_defers },
            PageLaterEvent::TimerFired { token, has_more, defer },
        ) if token == armed => {
            let next_token = armed.wrapping_add(1);
            if !has_more {
                *state = PageLaterState::Idle { next_token };
                return PageLaterEffect::None;
            }
            match defer {
                DeferReason::Interactive(after) => {
                    *state = PageLaterState::Scheduled { token: next_token, load_defers };
                    PageLaterEffect::ArmTimer { token: next_token, after }
                }
                DeferReason::TranscriptLoading if load_defers < MAX_LOAD_DEFERS => {
                    *state = PageLaterState::Scheduled {
                        token: next_token,
                        load_defers: load_defers.saturating_add(1),
                    };
                    PageLaterEffect::ArmTimer { token: next_token, after: PAGE_LATER_GAP }
                }
                DeferReason::None | DeferReason::TranscriptLoading => {
                    *state = PageLaterState::Stepping { next_token };
                    PageLaterEffect::RunStep
                }
            }
        }
        (_, PageLaterEvent::TimerFired { .. }) => PageLaterEffect::None,
        (PageLaterState::Stepping { next_token }, PageLaterEvent::StepFinished { has_more }) => {
            if !has_more {
                *state = PageLaterState::Idle { next_token };
                return PageLaterEffect::None;
            }
            *state = PageLaterState::Scheduled { token: next_token, load_defers: 0 };
            PageLaterEffect::ArmTimer { token: next_token, after: PAGE_LATER_GAP }
        }
        (_, PageLaterEvent::StepFinished { .. }) => PageLaterEffect::None,
        (PageLaterState::Scheduled { token, .. }, PageLaterEvent::Drained) => {
            *state = PageLaterState::Idle { next_token: token.wrapping_add(1) };
            PageLaterEffect::None
        }
        (
            PageLaterState::Idle { .. } | PageLaterState::Stepping { .. },
            PageLaterEvent::Drained,
        ) => PageLaterEffect::None,
    }
}

/// Per-window interior-mutable handle for [`PageLaterState`] so timer deferrals never dirty
/// tracked reactive host state.
#[derive(Default)]
pub struct PageLater(Cell<PageLaterState>);

impl PageLater {
    pub fn step(&self, event: PageLaterEvent) -> PageLaterEffect {
        let mut state = self.0.get();
        let effect = step(&mut state, event);
        self.0.set(state);
        effect
    }
}

/// Classifies whether the next `wasm32` deferred plugin boot must defer:
/// waits for [`PAGE_IDLE`] after the last user input and defers by at least [`PAGE_LATER_GAP`]
/// on waiting input, pointer press/drag, resize drag, or active scroll/inertia (never
/// `TimelineQuiet`'s unbounded running/pending/request/lightbox flags); grants bounded
/// [`DeferReason::TranscriptLoading`] deferrals while an initial session page is in flight.
pub(super) fn defer_reason(host: &dyn PluginBootHost, tx: &Tx) -> DeferReason {
    let idle_wait = rune::last_input()
        .map(|at| PAGE_IDLE.saturating_sub(at.elapsed()))
        .filter(|w| !w.is_zero());
    let interactive = tx.input_waiting()
        || tx.pressing()
        || tx.is_app_dragging()
        || host.query(HostQuery::PageInteractive);
    match (idle_wait, interactive) {
        (Some(wait), true) => DeferReason::Interactive(wait.max(PAGE_LATER_GAP)),
        (Some(wait), false) => DeferReason::Interactive(wait),
        (None, true) => DeferReason::Interactive(PAGE_LATER_GAP),
        (None, false) if host.query(HostQuery::TranscriptLoading) => DeferReason::TranscriptLoading,
        (None, false) => DeferReason::None,
    }
}
