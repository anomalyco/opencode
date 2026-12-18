//! Post-first-frame deferred plugin startup (`start_one_later`, `run_later_slice`, and
//! `spawn_read_folders`).
//!
//! On native targets, consecutive deferred steps are coalesced inside [`LATER_TURN_BUDGET`] (driven
//! by the explicit [`LaterTurn`] state machine) while yielding immediately whenever user input is
//! waiting. Steps whose changes stay off-screen (background `app_half` starts, bundled plugins that
//! immediately sleep via `dormant_sweep::sleep_recorded` with no static visible contribution,
//! OS-filtered/disabled built-ins, and empty folder scans) mark `tx.live_only()` so
//! `jobs::drain_window_jobs` skips redundant root commits and redraws.

use rune::Tx;

use crate::App;
#[cfg(target_arch = "wasm32")]
use crate::plugin_host::Life;
use crate::plugin_host::{
    SurfaceScope, Tier, Trust, contrib, scope_epoch, stores, tasks, window_slots_epoch,
};

#[cfg(target_arch = "wasm32")]
use super::super::dormant;
use super::super::{app_half, dormant_sweep, engine, first_screen, poll_state, sources};
use super::{BootEvent, adopt, folders_read, runs_here, start_deferred_app_half};
#[cfg(target_arch = "wasm32")]
use super::{page_later, spawn_page_later};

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
    /// Remaining plugins wait for the next turn via `app.later`.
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

/// Snapshot of window-visible plugin surfaces across `start_deferred_app_half` (which has no
/// `sleep_recorded` check). App halves only register `MenubarItem`, `McpTool`, or `ServerSource`;
/// `titlebar` catches `Contribution::Refresh` (`bump_all_scopes`), `window_slots` catches window
/// overlays, and `server_contrib` tracks `contrib::epoch` while server-selection UI is shown.
#[derive(PartialEq, Eq)]
struct AppHalfStamp {
    window_slots: u64,
    titlebar: u64,
    server_contrib: u64,
    pending_requests: usize,
    dialog_open: bool,
    overlay_open: bool,
    asked: bool,
}

fn app_half_visible_stamp(app: &App) -> AppHalfStamp {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let server_ui_open = app.settings_open()
        || crate::servers::dialog::is_open(app)
        || !matches!(
            rune::Tracked::untracked(&app.route),
            crate::Route::Session { .. }
        );
    AppHalfStamp {
        window_slots: window_slots_epoch(),
        titlebar: scope_epoch(SurfaceScope::Titlebar),
        server_contrib: if server_ui_open { contrib::epoch() } else { 0 },
        pending_requests: plugins.pending_requests.borrow().len(),
        dialog_open: plugins.dialog_open(),
        overlay_open: plugins.overlay.is_open(),
        asked: plugins.asked.get(),
    }
}

/// Whether a bundled plugin that just went straight back to sleep (or was not listed, such as an
/// OS-filtered or disabled built-in) left every currently visible window surface untouched.
///
/// We intentionally do not compare `scope_epoch(Composer)` / `scope_epoch(Header)` here because
/// `bump_contribution(Command, _)` bumps both for every plugin registering a command-palette
/// entry; `dormant_sweep::sleep_recorded` already verified via `shown_in_window` and `busy` that
/// the plugin is not drawn on the active route and that Switcher, Suggest, and pickers are closed.
fn slept_plugin_is_quiet(app: &App, id: &str) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    if app.settings_open()
        || plugins.asked.get()
        || plugins.dialog_open()
        || plugins.overlay.is_open()
        || !plugins.pending_requests.borrow().is_empty()
    {
        return false;
    }
    let Some(i) = plugins.find(id) else {
        return true;
    };
    let c = plugins.list[i].half.contribs.borrow();
    let server_ui_open = crate::servers::dialog::is_open(app)
        || !matches!(
            rune::Tracked::untracked(&app.route),
            crate::Route::Session { .. }
        );
    c.code_block_actions.is_empty() && (c.server_sources.is_empty() || !server_ui_open)
}

/// Whether a `wasm32` plugin that just entered `Life::Loading` (before `sleep_recorded` can
/// inspect it) left every visible surface untouched. Loading plugins expose recorded commands via
/// `pending_wakes` (read by Switcher/Suggest) and a loading status in Settings and the inspector.
#[cfg(target_arch = "wasm32")]
fn loading_plugin_is_quiet(app: &App, id: &str) -> bool {
    let slots = &app.kernel.slots;
    if crate::flag("--plugins-eager")
        || crate::headless()
        || super::background(id)
        || !rune::Tracked::untracked(&app.plugins)
            .events
            .borrow()
            .is_empty()
        || slots
            .try_untracked(&crate::switcher::SWITCHER)
            .is_some_and(|s| s.is_open())
        || slots
            .try_untracked(&crate::suggestions::SUGGEST)
            .is_some_and(|s| s.state.is_open())
        || slots
            .try_untracked(&crate::plugin_host::ui::inspector::PLUGIN_INSPECTOR)
            .is_some_and(|s| {
                matches!(
                    s.state,
                    crate::plugin_host::ui::inspector::InspectorState::Open(_)
                )
            })
        || app.composer_ext.pickers.open().is_some()
    {
        return false;
    }
    slept_plugin_is_quiet(app, id)
}

/// Advances deferred post-first-frame boot by one piece: starts the front plugin's `app_half`
/// first when needed, otherwise pops and adopts the front plugin (putting newly-recorded bundled
/// built-ins straight to sleep and persisting partial records immediately on `wasm32`).
fn step_one_later(app: &mut App, tx: &mut Tx) -> StepOutcome {
    let app_entry = {
        let plugins = rune::Tracked::untracked(&app.plugins);
        let Some(first) = plugins.boot.later().first() else {
            return StepOutcome::Empty;
        };
        first.manifest.app.as_deref().and_then(|entry| {
            (first.error.is_none()
                && runs_here(&first.manifest)
                && !plugins.disabled.contains(&first.manifest.id)
                && first.manifest.id != "opencode"
                && !(matches!(first.tier, Tier::User | Tier::Package)
                    && sources::builtin_ids().any(|b| b == first.manifest.id.as_str()))
                && Trust::at_launch(
                    first.tier.needs_trust(),
                    first.hash.as_deref().unwrap_or_default(),
                    plugins.trusted.get(&first.manifest.id),
                )
                .allows()
                && !app_half::runs(&first.manifest.id)
                && stores::answers_for(&first.manifest.id)
                && (cfg!(not(all(target_arch = "wasm32", rune_wasm_split)))
                    || engine::ready(app).is_some()))
            .then(|| (entry.to_owned(), first.manifest.id.clone()))
        })
    };
    if let Some((entry, id)) = app_entry {
        first_screen::migrate_pairing_keep_screen_active(app, &id);
        let before = app_half_visible_stamp(app);
        let _ = engine::ensure_ready(app, Some(tx));
        if let Some(first) = rune::Tracked::untracked(&app.plugins).boot.later().first() {
            start_deferred_app_half(app, first, &entry);
        }
        return if app_half_visible_stamp(app) == before {
            StepOutcome::Quiet
        } else {
            StepOutcome::Visible
        };
    }
    let Some(found) = app.plugins.boot.pop_front_later() else {
        return StepOutcome::Empty;
    };
    let (id, bundled) = (
        found.manifest.id.clone(),
        sources::supports_dormancy(found.tier),
    );
    adopt(app, vec![found]);
    if bundled {
        #[cfg(target_arch = "wasm32")]
        {
            let loading = {
                let plugins = rune::Tracked::untracked(&app.plugins);
                plugins
                    .find(&id)
                    .is_some_and(|i| matches!(plugins.list[i].life, Life::Loading))
            };
            if loading {
                let quiet = loading_plugin_is_quiet(app, &id);
                app.plugins.sleep_after_record.insert(id);
                return if quiet {
                    StepOutcome::Quiet
                } else {
                    StepOutcome::Visible
                };
            }
        }
        let slept = dormant_sweep::sleep_recorded(app, &id);
        #[cfg(target_arch = "wasm32")]
        dormant::save(app);
        let plugins = rune::Tracked::untracked(&app.plugins);
        let hidden = slept
            || plugins
                .find(&id)
                .is_none_or(|i| !plugins.list[i].life.listed());
        if hidden && slept_plugin_is_quiet(app, &id) {
            return StepOutcome::Quiet;
        }
    }
    StepOutcome::Visible
}

/// Starts the next built-in the first screen didn't show, pacing one step per quiet timer turn on
/// `wasm32` through [`page_later::PageLater`] so browser input, paint, scrolling, and transcript
/// loads are never stalled behind back-to-back JS VM boots.
#[cfg(target_arch = "wasm32")]
pub(super) fn start_one_later(app: &mut App, tx: &mut Tx, token: u64) {
    if engine::is_failed(app) {
        let _ = rune::Tracked::untracked(&app.plugins)
            .page_later
            .step(page_later::PageLaterEvent::Drained);
        if !crate::headless() {
            tx.live_only();
        }
        return;
    }
    let has_more = !rune::Tracked::untracked(&app.plugins)
        .boot
        .later()
        .is_empty();
    let defer = if has_more {
        page_later::defer_reason(app, tx)
    } else {
        page_later::DeferReason::None
    };
    let effect = rune::Tracked::untracked(&app.plugins).page_later.step(
        page_later::PageLaterEvent::TimerFired {
            token,
            has_more,
            defer,
        },
    );
    match effect {
        page_later::PageLaterEffect::None => {
            if !crate::headless() {
                tx.live_only();
            }
        }
        page_later::PageLaterEffect::ArmTimer { token, after } => {
            spawn_page_later(app, token, after);
            if !crate::headless() {
                tx.live_only();
            }
        }
        page_later::PageLaterEffect::RunStep => {
            match step_one_later(app, tx) {
                StepOutcome::Visible => tx.instant(),
                StepOutcome::Quiet | StepOutcome::Empty if !crate::headless() => tx.live_only(),
                StepOutcome::Quiet | StepOutcome::Empty => {}
            }
            let has_more = !rune::Tracked::untracked(&app.plugins)
                .boot
                .later()
                .is_empty();
            if let page_later::PageLaterEffect::ArmTimer { token, after } =
                rune::Tracked::untracked(&app.plugins)
                    .page_later
                    .step(page_later::PageLaterEvent::StepFinished { has_more })
            {
                spawn_page_later(app, token, after);
            }
        }
    }
}

/// Runs deferred native plugin boot steps within [`LATER_TURN_BUDGET`] (yielding immediately when
/// user input is waiting), re-queuing [`start_one_later`] if plugins remain.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn run_later_slice(app: &mut App, tx: &mut Tx) -> TurnCommit {
    if rune::Tracked::untracked(&app.plugins)
        .boot
        .later()
        .is_empty()
    {
        return TurnCommit::Quiet;
    }
    // The user's input waiting for this frame goes first: the start waits a turn, so the
    // input's frame comes without it.
    if tx.input_waiting() {
        app.later(Box::new(start_one_later));
        return TurnCommit::Quiet;
    }
    let started = rune::time::Instant::now();
    let mut state = LaterTurn::Running(TurnCommit::Quiet);
    loop {
        let outcome = step_one_later(app, tx);
        let has_more = !rune::Tracked::untracked(&app.plugins)
            .boot
            .later()
            .is_empty();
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
                    TurnEnd::Yielded => app.later(Box::new(start_one_later)),
                    TurnEnd::Drained => {
                        poll_state::mark_dirty(app);
                        crate::purge_free_pages_soft();
                    }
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
fn start_one_later(app: &mut App, tx: &mut Tx) {
    match run_later_slice(app, tx) {
        TurnCommit::Visible => tx.instant(),
        TurnCommit::Quiet if !crate::headless() => tx.live_only(),
        TurnCommit::Quiet => {}
    }
}

pub(super) fn spawn_read_folders(app: &mut App) {
    let deliver = app.deliverer();
    tasks::run(move || {
        let found = sources::folders();
        deliver(Box::new(move |app: &mut App, tx: &mut Tx| {
            let empty = found.is_empty();
            if !empty {
                adopt(app, found);
            }
            folders_read(app);
            app.plugins.boot.step(BootEvent::FoldersLoaded);
            poll_state::mark_dirty(app);
            if empty && !crate::headless() {
                tx.live_only();
            } else {
                tx.instant();
            }
        }));
    });
}
