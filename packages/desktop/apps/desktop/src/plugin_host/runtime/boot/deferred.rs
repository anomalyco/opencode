//! Post-first-frame deferred plugin startup (`start_one_later`, `run_later_slice`, and
//! `spawn_read_folders`).
//!
//! On native targets, consecutive deferred steps are coalesced inside [`LATER_TURN_BUDGET`] (driven
//! by the explicit [`LaterTurn`] state machine) while yielding immediately whenever user input is
//! waiting. Steps whose changes stay off-screen (background `app_half` starts, bundled plugins that
//! immediately sleep via `dormant_sweep::sleep_recorded` with no static visible contribution,
//! OS-filtered/disabled built-ins, and empty folder scans) mark `tx.live_only()` so
//! `jobs::drain_window_jobs` skips redundant root commits and redraws.

#![forbid(unsafe_code)]

use opencode_plugin_runtime::boot::BootEvent;
use opencode_plugin_runtime::machines::Trust;
use opencode_plugin_runtime::sources::{Found, Tier};
use rune::Tx;

use super::core::{adopt, folders_read, runs_here};
#[cfg(target_arch = "wasm32")]
use super::host::PluginLifeKind;
use super::host::{
    BoolAction, BootAction, FolderScan, HostQuery, PluginBootHost, ReadMode, TextQuery,
};
#[cfg(target_arch = "wasm32")]
use super::page_later;

/// Maximum wall time one native deferred-boot turn spends stepping `boot.later()` before yielding
/// back to the event loop, coalescing quiet record-and-sleep steps while keeping input responsive.
#[cfg(not(target_arch = "wasm32"))]
const LATER_TURN_BUDGET: std::time::Duration = std::time::Duration::from_millis(3);

/// Outcome of a single deferred post-first-frame boot step in [`step_one_later`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepOutcome {
    /// `boot.later()` was empty; nothing ran.
    Empty,
    /// Started a background `app_half` or recorded-and-slept (or skipped) a bundled plugin with
    /// no visible change on the active screen.
    Quiet,
    /// Changed (or may have changed) a visible surface and warrants a UI commit.
    Visible,
}

/// Visibility accumulated across a single native deferred-boot turn.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TurnCommit {
    /// Every step in the turn stayed off-screen (`Tx::live_only()` eligible).
    Quiet,
    /// At least one step changed a visible surface (`Tx::instant()` required).
    Visible,
}

/// Why a native deferred-boot turn finished.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TurnEnd {
    /// `boot.later()` is empty.
    Drained,
    /// Remaining plugins wait for the next turn via the host's next-turn queue.
    Yielded,
}

/// Explicit state machine for one native deferred-boot turn ([`run_later_slice`]).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LaterTurn {
    Running(TurnCommit),
    Done { commit: TurnCommit, end: TurnEnd },
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LaterTurnEvent {
    Step {
        outcome: StepOutcome,
        has_more: bool,
        over_budget: bool,
        input_waiting: bool,
    },
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LaterTurnEffect {
    Continue,
    Finish { commit: TurnCommit, end: TurnEnd },
}

#[cfg(not(target_arch = "wasm32"))]
fn step_later_turn(state: &mut LaterTurn, event: LaterTurnEvent) -> LaterTurnEffect {
    let LaterTurnEvent::Step {
        outcome,
        has_more,
        over_budget,
        input_waiting,
    } = event;
    let prev = match *state {
        LaterTurn::Running(prev) => prev,
        LaterTurn::Done { commit, end } => return LaterTurnEffect::Finish { commit, end },
    };
    let commit = match (prev, outcome) {
        (TurnCommit::Visible, _) | (_, StepOutcome::Visible) => TurnCommit::Visible,
        _ => TurnCommit::Quiet,
    };
    if matches!(outcome, StepOutcome::Empty) || !has_more {
        *state = LaterTurn::Done {
            commit,
            end: TurnEnd::Drained,
        };
        LaterTurnEffect::Finish {
            commit,
            end: TurnEnd::Drained,
        }
    } else if over_budget || input_waiting {
        *state = LaterTurn::Done {
            commit,
            end: TurnEnd::Yielded,
        };
        LaterTurnEffect::Finish {
            commit,
            end: TurnEnd::Yielded,
        }
    } else {
        *state = LaterTurn::Running(commit);
        LaterTurnEffect::Continue
    }
}

/// Advances deferred post-first-frame boot by one piece: starts the front plugin's `app_half`
/// first when needed, otherwise pops and adopts the front plugin (putting newly-recorded bundled
/// built-ins straight to sleep and persisting partial records immediately on `wasm32`).
fn step_one_later(host: &mut dyn PluginBootHost, tx: &mut Tx) -> StepOutcome {
    let app_entry = {
        let ro: &dyn PluginBootHost = &*host;
        let Some(first) = ro.boot(ReadMode::Untracked).later().first() else {
            return StepOutcome::Empty;
        };
        first.manifest.app.as_deref().and_then(|entry| {
            let id = first.manifest.id.as_str();
            let saved = || {
                ro.text(TextQuery::TrustedHash { id, mode: ReadMode::Untracked })
                    .map(str::to_owned)
            };
            (first.error.is_none()
                && runs_here(ro, &first.manifest)
                && !ro.query(HostQuery::IsDisabled { id, mode: ReadMode::Untracked })
                && id != "opencode"
                && !(matches!(first.tier, Tier::User | Tier::Package)
                    && ro.query(HostQuery::IsBuiltinId(id)))
                && Trust::at_launch(
                    first.tier.needs_trust(),
                    first.hash.as_deref().unwrap_or_default(),
                    saved().as_ref(),
                )
                .allows()
                && !ro.query(HostQuery::AppHalfRuns(id))
                && ro.query(HostQuery::StoreAnswersFor(id))
                && (cfg!(not(all(target_arch = "wasm32", rune_wasm_split)))
                    || ro.query(HostQuery::EngineReady)))
            .then(|| (entry.to_owned(), first.manifest.id.clone()))
        })
    };
    if let Some((entry, id)) = app_entry {
        host.run(BootAction::MigratePairingKeepScreenActive(&id));
        let before = host.app_half_visible_stamp();
        host.run(BootAction::EnsureEngineReady(tx));
        let ro: &dyn PluginBootHost = &*host;
        if let Some(first) = ro.boot(ReadMode::Untracked).later().first() {
            ro.start_deferred_app_half(first, &entry);
        }
        return if host.app_half_visible_stamp() == before {
            StepOutcome::Quiet
        } else {
            StepOutcome::Visible
        };
    }
    let Some(found) = host.boot_mut().pop_front_later() else {
        return StepOutcome::Empty;
    };
    let (id, bundled) = (found.manifest.id.clone(), found.tier == Tier::Bundled);
    adopt(host, vec![found]);
    if bundled {
        #[cfg(target_arch = "wasm32")]
        {
            let loading = host
                .plugin_entry(&id, ReadMode::Untracked)
                .is_some_and(|e| e.kind == PluginLifeKind::Loading);
            if loading {
                let quiet = host.query(HostQuery::IsLoadingQuiet(&id));
                host.run(BootAction::InsertSleepAfterRecord(&id));
                return if quiet {
                    StepOutcome::Quiet
                } else {
                    StepOutcome::Visible
                };
            }
        }
        let slept = host.run_bool(BoolAction::SleepRecorded(&id));
        #[cfg(target_arch = "wasm32")]
        host.run(BootAction::SaveDormant);
        let hidden = slept
            || host
                .plugin_entry(&id, ReadMode::Untracked)
                .is_none_or(|e| !e.listed);
        if hidden && host.query(HostQuery::IsSleptQuiet(&id)) {
            return StepOutcome::Quiet;
        }
    }
    StepOutcome::Visible
}

/// Starts the next built-in the first screen didn't show, pacing one step per quiet timer turn on
/// `wasm32` through [`page_later::PageLater`] so browser input, paint, scrolling, and transcript
/// loads are never stalled behind back-to-back JS VM boots.
#[cfg(target_arch = "wasm32")]
pub(super) fn start_one_later(host: &mut dyn PluginBootHost, tx: &mut Tx, token: u64) {
    if host.query(HostQuery::EngineFailed) {
        let _ = host.step_page_later(page_later::PageLaterEvent::Drained);
        if !host.query(HostQuery::Headless) {
            tx.live_only();
        }
        return;
    }
    let has_more = !host.boot(ReadMode::Untracked).later().is_empty();
    let defer = if has_more {
        page_later::defer_reason(host, tx)
    } else {
        page_later::DeferReason::None
    };
    let effect = host.step_page_later(page_later::PageLaterEvent::TimerFired {
        token,
        has_more,
        defer,
    });
    match effect {
        page_later::PageLaterEffect::None => {
            if !host.query(HostQuery::Headless) {
                tx.live_only();
            }
        }
        page_later::PageLaterEffect::ArmTimer { token, after } => {
            host.spawn_page_later(token, after);
            if !host.query(HostQuery::Headless) {
                tx.live_only();
            }
        }
        page_later::PageLaterEffect::RunStep => {
            match step_one_later(host, tx) {
                StepOutcome::Visible => tx.instant(),
                StepOutcome::Quiet | StepOutcome::Empty if !host.query(HostQuery::Headless) => {
                    tx.live_only();
                }
                StepOutcome::Quiet | StepOutcome::Empty => {}
            }
            let has_more = !host.boot(ReadMode::Untracked).later().is_empty();
            if let page_later::PageLaterEffect::ArmTimer { token, after } =
                host.step_page_later(page_later::PageLaterEvent::StepFinished { has_more })
            {
                host.spawn_page_later(token, after);
            }
        }
    }
}

/// Runs deferred native plugin boot steps within [`LATER_TURN_BUDGET`] (yielding immediately when
/// user input is waiting), re-queuing [`start_one_later`] if plugins remain.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn run_later_slice(host: &mut dyn PluginBootHost, tx: &mut Tx) -> TurnCommit {
    if host.boot(ReadMode::Untracked).later().is_empty() {
        return TurnCommit::Quiet;
    }
    // The user's input waiting for this frame goes first: the start waits a turn, so the
    // input's frame comes without it.
    if tx.input_waiting() {
        host.run(BootAction::QueueLaterSlice);
        return TurnCommit::Quiet;
    }
    let started = rune::time::Instant::now();
    let mut state = LaterTurn::Running(TurnCommit::Quiet);
    loop {
        let outcome = step_one_later(host, tx);
        let has_more = !host.boot(ReadMode::Untracked).later().is_empty();
        match step_later_turn(
            &mut state,
            LaterTurnEvent::Step {
                outcome,
                has_more,
                over_budget: started.elapsed() >= LATER_TURN_BUDGET,
                input_waiting: tx.input_waiting(),
            },
        ) {
            LaterTurnEffect::Continue => {}
            LaterTurnEffect::Finish { commit, end } => {
                match end {
                    TurnEnd::Yielded => host.run(BootAction::QueueLaterSlice),
                    TurnEnd::Drained => host.run(BootAction::OnLaterDrained),
                }
                return commit;
            }
        }
    }
}

/// Starts deferred built-ins within [`LATER_TURN_BUDGET`] and queues the remainder for the next
/// turn. Marks `tx.live_only()` when every step stayed off-screen so silent turns skip redundant
/// root commits and redraws (`jobs::drain_window_jobs`).
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn start_one_later(host: &mut dyn PluginBootHost, tx: &mut Tx) {
    match run_later_slice(host, tx) {
        TurnCommit::Visible => tx.instant(),
        TurnCommit::Quiet if !host.query(HostQuery::Headless) => tx.live_only(),
        TurnCommit::Quiet => {}
    }
}

pub(super) fn spawn_read_folders(host: &dyn PluginBootHost) {
    host.spawn_folder_scan(FolderScan::Initial);
}

/// Applies the completed initial post-first-frame folder scan on the window thread.
pub(super) fn finish_read_folders(host: &mut dyn PluginBootHost, found: Vec<Found>, tx: &mut Tx) {
    let empty = found.is_empty();
    if !empty {
        adopt(host, found);
    }
    folders_read(host);
    host.boot_mut().step(BootEvent::FoldersLoaded);
    host.run(BootAction::MarkPollDirty);
    if empty && !host.query(HostQuery::Headless) {
        tx.live_only();
    } else {
        tx.instant();
    }
}
