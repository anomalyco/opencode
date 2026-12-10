//! Quiet 5-minute periodic maintenance for bounded, strictly non-disruptive `App::on_rest`
//! cleanups while the window stays continuously active.
//!
//! `App::on_rest` (`10 s` with zero redraws) is routinely starved during active multi-hour
//! sessions by streaming turns, animated spinners, and live diagnostic overlays. This module
//! steps an explicit [`MaintenanceState`] machine on the existing 30-second periodic sweep clock
//! (resetting whenever a full `App::on_rest` runs, deferring while `tx.input_waiting()` is true,
//! and adding zero extra wake timers).
//!
//! # Safety Matrix (`full_rest`-only targets)
//!
//! Included on the 5-minute quiet maintenance cadence (only when the owning UI surface is inactive):
//! 1. **`HistoryStore::evict_index()`** (`#[cfg(not(target_arch = "wasm32"))]`) — drops the lazy
//!    in-memory browser SQLite omnibox `PageIndex` (`~2 MiB` at `10,000` hot rows; `history.sqlite`
//!    is untouched and reloaded on demand). Guard: no visible browser tab (`visible_tabs().is_empty()`)
//!    and no focused browser plugin editor (covering blank new-tab address bars). Never detaches
//!    or alters live browser tabs/panes.
//! 2. **`office.rest` (no-open-docs GPU pool trim)** (`#[cfg(feature = "office")]`) — Guard:
//!    `!crate::office::is_open()` (`memory_bytes() == (0, 0)`). Sends `Request::TrimGpuPool` only
//!    if a sidecar GPU lane epoch is still active (`engine::send` never spawns the sidecar).
//!    Open Office documents keep their `+/- 1` scroll-prefetch pages untouched (`office::registry::poll`
//!    already evicts off-page bitmaps after 30 s idle).
//! 3. **`switcher.rest_search`** (active + parked servers, run in `sweep_current_server`) — Guard:
//!    `!crate::switcher::is_search_open(s)` plus `search_index::rest`'s own `IDLE` (`10 s`) gate,
//!    protecting active sibling windows sharing a `ServerPeer`. Reclaims parked servers that
//!    `switcher.poll` never visits; large (`>= 512`-row) indexes drop off the UI thread.
//! 4. **`composer_ext.attach.store` (`rest()` on parked servers; `trim_maintenance()` on the
//!    active server)** — `MediaStore` is separate from unsubmitted composer attachments
//!    (`AttachQueue` in `composer_ext.attach.state`), which are never touched. On parked servers
//!    (`!is_initial`), `rest()` invokes `rest_pixels()` to drop decoded CPU pixels while keeping
//!    encoded bytes warm (`REST_REF_BYTES_BUDGET`). On the active server (`is_initial`),
//!    `trim_maintenance(pinned, &active_refs)` dehydrates cold decoded pixels down to rest pixel
//!    budgets AND evicts off-tab encoded `ref_bytes` down to `REST_REF_BYTES_BUDGET` while
//!    pinning every `media:<hash>` on the active tab, sibling windows' visible tabs, open lightbox
//!    (`viewing`), composer `AttachQueue`, and offline fixtures (`can_refetch == false`), keeping
//!    Copy/Save/drag/lightbox 100% instant on every visible tab.
//! 5. **`review.prune_cache` + `review.trim_maintenance`** — Guard: runs after
//!    `collect_all_kept(s, &keys, true)` and checks `has_prunable_cache` / `has_prunable_maintenance`
//!    untracked first so clean windows avoid bumping `REVIEW`. Reclaims stale `cache` snapshots,
//!    `vcs_cache` entries, orphaned `waiting` keys, cold `full_texts`, and excess heavy diff data
//!    on inactive sessions (preserving lightweight navigation state for still-open tabs, and
//!    unconditionally pinning the active session's `full_texts` and cached snapshots).
//! 6. **`plugin_host` closed message-menu `reads`** (`CachePruneMode::QuietMaintenance`) — drops
//!    `slot:session.message.menu:` entries from `reads` when more than 256 menu entries exist and
//!    `!s.popup.is_open()`, preserving `failed` (suppresses failing renderers until reload) and
//!    `empty` (avoids bumping `half.epoch` and invalidating visible footer memos).
//! 7. **`plugin_host::services::store::rest_parsed_caches()`** — clears and shrinks per-store
//!    parsed JSON caches (`PARSED_CACHES`, reloaded lazily from SQLite/memory on next read) so
//!    active sessions that rarely hit `App::on_rest` do not retain stale decoded store values.
//! 8. **`PluginHostFeature::trim_images_maintenance()`** — dehydrates decoded pixels of unpinned
//!    source-keyed plugin images (`shared.images`) down to `16 MiB` (capping up to `48 MiB` burst
//!    retention above rest limits) and unpinned VM-scoped decoded entries idle `>= 5 min` above
//!    `2 MiB`/plugin (e.g. stale embed captures) into `Load::Dehydrated { bytes, size }`, keeping
//!    every live `ImageId` handle and dimension intact for transparent on-demand re-decode while
//!    pinning currently visible surfaces (active-session panels/slots, open aux windows, dialogs,
//!    popovers, flyouts, pill menus, active Settings page, and visible window-edge slots).
//! 9. **`plugin_host::runtime::precompile::evict_unused_ready`** — drops unused `State::Ready`
//!    precompiled bytecode bundles (retaining only `Wait::Next` on maintenance; all on `FullRest`).
//! 10. **Windows `optimize_windows_heaps_bg`** (`#[cfg(windows)]`) — schedules
//!     `HeapSetInformation(NULL, HeapOptimizeResources, ...)` (without `HeapCompact`) off the UI
//!     thread under one process-wide cooldown (~90 s cadence across both active and maintenance
//!     sweeps) when `!input_waiting`.
//!
//! Intentionally kept strictly `full_rest`-only:
//! - Active-server `MdStore` encoded-byte eviction (`md_bytes`): spinner redraws bump `frame`
//!   past static memoized rows' `last_frame`, so `md_bytes` stays `full_rest`-only (while
//!   `MediaStore` `ref_bytes` evicts off-tab entries safely via explicit visible-tab hash pins).
//! - Open-document `office::on_rest()`: strips adjacent `+/- 1` scroll-prefetch neighbor pages on
//!   actively scrolled documents.
//! - Unpinned `plugins.shared.images.rest()`: full rest drops source-keyed images down to `16 MiB`
//!   without visibility pins once the window is completely idle (`10 s` zero redraws).
//! - `slot:session.message.footer:` `> 256` wipe: visible timeline rows render footers; wiping
//!   `empty` bumps `half.epoch`, invalidating every memoized surface of that plugin.
//! - `session_sweep.clear()` (keeps `Vec` capacity and rebuilds immediately on next poll),
//!   `dormant::sleep_unused()` (handled incrementally by `poll_active_sleep`), and
//!   `memory::collect_garbage()` (stop-the-world all-VM GC; replaced by `step_active_gc`).
//! - `diagram.rest()` / `MATH.rest()`: stays gated on empty tabs during `full_rest`.

use std::collections::HashSet;

use rune::Tracked;

use crate::{App, Route};

/// Interval (in `App::clock` seconds) between quiet maintenance runs when `App::on_rest` has
/// not fired (`5 minutes`).
const MAINTENANCE_INTERVAL_SECS: f64 = 300.0;

/// Intensity of a single `sweep_all` pass (mutually exclusive so illegal flag pairs cannot exist).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SweepMode {
    /// Standard 30-second active sweep (or 5-second Linux fast-drop sweep).
    Active,
    /// 5-minute active quiet maintenance pass when `App::on_rest` has been starved.
    Maintenance,
    /// Full `App::on_rest` idle pass (`10 s` zero redraws).
    FullRest,
}

/// Explicit state machine scheduling the 5-minute quiet maintenance cadence across active sweeps.
///
/// Preserved across `active == false` 30-second sweep disarms so intermittent activity without a
/// true 10-second `App::on_rest` still reaches maintenance on time; reset only on `FullRest`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum MaintenanceState {
    /// Fresh window or full `App::on_rest` completed; waiting for activity to start the clock.
    #[default]
    Rested,
    /// Window active without a `full_rest`; maintenance becomes due at `due` (`App::clock` s).
    Armed { due: f64 },
    /// Due threshold elapsed while `tx.input_waiting()` was true; run on the next quiet sweep.
    Deferred,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum MaintenanceEvent {
    /// The 30-second periodic sweep transitioned from `Rested` to `Scheduled`.
    Activity { now: f64 },
    /// A periodic 30-second active sweep is running (never emitted for 5-second fast-drop sweeps).
    PeriodicSweep { now: f64, input_waiting: bool },
    /// A poll ran while `MemorySweep` was `Rested` (`!changed && running.is_empty()`, e.g. under
    /// visual-only redraws starving `App::on_rest`); never arms from `Rested`.
    RestedPoll { now: f64, input_waiting: bool },
    /// A full `App::on_rest` pass started; resets the 5-minute window.
    FullRest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MaintenanceEffect {
    None,
    Run,
}

pub(super) fn step_maintenance(
    state: &mut MaintenanceState,
    event: MaintenanceEvent,
) -> MaintenanceEffect {
    match (*state, event) {
        (_, MaintenanceEvent::FullRest) => {
            *state = MaintenanceState::Rested;
            MaintenanceEffect::None
        }
        (MaintenanceState::Rested, MaintenanceEvent::Activity { now })
        | (MaintenanceState::Rested, MaintenanceEvent::PeriodicSweep { now, .. }) => {
            *state = MaintenanceState::Armed { due: now + MAINTENANCE_INTERVAL_SECS };
            MaintenanceEffect::None
        }
        (MaintenanceState::Rested, MaintenanceEvent::RestedPoll { .. })
        | (MaintenanceState::Armed { .. } | MaintenanceState::Deferred, MaintenanceEvent::Activity { .. }) => {
            MaintenanceEffect::None
        }
        (
            MaintenanceState::Armed { due },
            MaintenanceEvent::PeriodicSweep { now, input_waiting }
            | MaintenanceEvent::RestedPoll { now, input_waiting },
        ) if now + 1e-6 >= due => {
            if input_waiting {
                *state = MaintenanceState::Deferred;
                MaintenanceEffect::None
            } else {
                *state = MaintenanceState::Armed { due: now + MAINTENANCE_INTERVAL_SECS };
                MaintenanceEffect::Run
            }
        }
        (
            MaintenanceState::Armed { .. },
            MaintenanceEvent::PeriodicSweep { .. } | MaintenanceEvent::RestedPoll { .. },
        ) => MaintenanceEffect::None,
        (
            MaintenanceState::Deferred,
            MaintenanceEvent::PeriodicSweep { now, input_waiting: false }
            | MaintenanceEvent::RestedPoll { now, input_waiting: false },
        ) => {
            *state = MaintenanceState::Armed { due: now + MAINTENANCE_INTERVAL_SECS };
            MaintenanceEffect::Run
        }
        (
            MaintenanceState::Deferred,
            MaintenanceEvent::PeriodicSweep { input_waiting: true, .. }
            | MaintenanceEvent::RestedPoll { input_waiting: true, .. },
        ) => MaintenanceEffect::None,
    }
}

/// Removes evicted review sessions and runs `review.prune_cache` + `review.trim_maintenance` on
/// `FullRest`, when any session became stale (`!review_gone.is_empty()`), or on `Maintenance` when
/// prunable state exists (checked untracked first so clean windows do not bump the `REVIEW` slot).
pub(super) fn prune_review(
    s: &mut App,
    review_gone: &[String],
    kept_ids: &HashSet<String>,
    keep_dirs: &HashSet<String>,
    mode: SweepMode,
) {
    let force = mode == SweepMode::FullRest || !review_gone.is_empty();
    if !force && mode != SweepMode::Maintenance {
        return;
    }
    let active_session = match Tracked::untracked(&s.route) {
        Route::Session { id, .. } => Some(id.clone()),
        _ => None,
    };
    let active_dir = active_session.as_deref().and_then(|sid| {
        Tracked::untracked(&s.sessions)
            .iter()
            .find(|sess| sess.id == sid && !sess.directory.is_empty())
            .map(|sess| sess.directory.clone())
            .or_else(|| {
                Tracked::untracked(&s.tabs)
                    .iter()
                    .find(|t| !t.is_draft() && t.id == sid && !t.directory.is_empty())
                    .map(|t| t.directory.clone())
            })
    });
    let review_shown = s.review_shown();
    let trim_inactive = matches!(mode, SweepMode::Maintenance | SweepMode::FullRest);
    let shown_refs: HashSet<&str> = kept_ids.iter().map(String::as_str).collect();
    if !force
        && !s.kernel.slots.try_untracked(&crate::review::REVIEW).is_some_and(|r| {
            r.has_prunable_cache(&shown_refs, keep_dirs)
                || (trim_inactive
                    && r.has_prunable_maintenance(
                        &shown_refs,
                        active_session.as_deref(),
                        active_dir.as_deref(),
                        review_shown,
                    ))
        })
    {
        return;
    }
    let review = s.kernel.slots.get_mut(&crate::review::REVIEW);
    for id in review_gone {
        review.remove_session(id);
    }
    review.prune_cache(&shown_refs, keep_dirs);
    if trim_inactive {
        review.trim_maintenance(&shown_refs, active_session.as_deref(), active_dir.as_deref(), review_shown);
    }
}

/// Updates the `SWEEP` phase when it changed, arming the 5-minute maintenance clock on the
/// `Rested -> Scheduled` edge (leaving any existing `Armed`/`Deferred` deadline untouched across
/// `active == false` sweep disarms).
pub(super) fn commit_phase(
    s: &mut App,
    prev: super::MemorySweep,
    next: super::MemorySweep,
    now: f64,
) {
    let slot = s.kernel.slots.get_or_default(&super::SWEEP);
    slot.phase = next;
    if matches!(prev, super::MemorySweep::Rested) && next.is_scheduled() {
        let _ = step_maintenance(&mut slot.maintenance, MaintenanceEvent::Activity { now });
    }
}

/// Disarms `MemorySweep` and resets `MaintenanceState` back to `Rested` on full `App::on_rest`.
pub(super) fn reset_on_rest(s: &mut App) {
    let Some((prev_p, prev_m)) = s
        .kernel
        .slots
        .try_untracked(&super::SWEEP)
        .map(|sl| (sl.phase, sl.maintenance))
    else {
        return;
    };
    let (mut next_p, mut next_m) = (prev_p, prev_m);
    let _ = super::step_sweep(&mut next_p, super::SweepEvent::Rested);
    let _ = step_maintenance(&mut next_m, MaintenanceEvent::FullRest);
    if next_p != prev_p || next_m != prev_m {
        let slot = s.kernel.slots.get_or_default(&super::SWEEP);
        (slot.phase, slot.maintenance) = (next_p, next_m);
    }
}

/// Advances the per-window maintenance machine on a periodic 30-second sweep and returns the
/// resulting [`SweepMode`] without dirtying `SWEEP` when the state does not change.
pub(super) fn take_periodic_mode(s: &mut App, now: f64, input_waiting: bool) -> SweepMode {
    let prev = s
        .kernel
        .slots
        .try_untracked(&super::SWEEP)
        .map_or(MaintenanceState::Rested, |sl| sl.maintenance);
    let mut next = prev;
    let eff = step_maintenance(&mut next, MaintenanceEvent::PeriodicSweep { now, input_waiting });
    if next != prev {
        s.kernel.slots.get_or_default(&super::SWEEP).maintenance = next;
    }
    match eff {
        MaintenanceEffect::Run => SweepMode::Maintenance,
        MaintenanceEffect::None => SweepMode::Active,
    }
}

/// Checks an already-armed or deferred maintenance deadline while `MemorySweep` is `Rested`
/// (`!changed && running.is_empty()`, e.g. visual-only redraws starving `App::on_rest`) without
/// arming any extra timer. Fast-paths to `false` with one untracked read when not due.
pub(super) fn take_rested_due(s: &mut App, now: f64, tx: &rune::Tx) -> bool {
    let Some(prev) = s.kernel.slots.try_untracked(&super::SWEEP).map(|sl| sl.maintenance) else {
        return false;
    };
    let due_now = match prev {
        MaintenanceState::Rested => false,
        MaintenanceState::Armed { due } => now + 1e-6 >= due,
        MaintenanceState::Deferred => true,
    };
    if !due_now {
        return false;
    }
    let input_waiting = tx.input_waiting();
    let mut next = prev;
    let eff = step_maintenance(&mut next, MaintenanceEvent::RestedPoll { now, input_waiting });
    if next != prev {
        s.kernel.slots.get_or_default(&super::SWEEP).maintenance = next;
    }
    eff == MaintenanceEffect::Run
}

/// Runs post-server rest/maintenance/active hooks: browser history index eviction, inactive Office
/// sidecar GPU pool trim, registered `full_rest` hooks, plugin cache pruning, and incremental GC.
pub(super) fn run_tail_hooks(
    s: &mut App,
    mode: SweepMode,
    kept_ids: &HashSet<String>,
    input_waiting: bool,
) {
    match mode {
        SweepMode::FullRest => {
            trim_session_view_tls(s, true);
            let _ = crate::plugin_host::runtime::precompile::evict_unused_ready(s, true);
            #[cfg(not(target_arch = "wasm32"))]
            if let Ok(mut h) = Tracked::untracked(&s.workspace_panes.browser).history.try_borrow_mut()
                && let Some(store) = h.as_mut()
            {
                store.evict_index();
            }
            let scheduler = s.kernel.scheduler.clone();
            if scheduler.rest_names().next().is_some() {
                scheduler.run_rest(s, &|id| kept_ids.contains(id));
            }
        }
        SweepMode::Maintenance => {
            trim_session_view_tls(s, false);
            run_quiet_cleanups(s);
            let _ = crate::plugin_host::PluginHostFeature::prune_caches_maintenance(
                s,
                &|id| kept_ids.contains(id),
            );
            let _ = crate::plugin_host::PluginHostFeature::step_active_gc(s, input_waiting);
            #[cfg(windows)]
            win_optimize::on_sweep(true, input_waiting);
        }
        SweepMode::Active => {
            let _ = crate::plugin_host::PluginHostFeature::trim_source_images_active(s);
            let _ = crate::plugin_host::PluginHostFeature::prune_caches(
                s,
                &|id| kept_ids.contains(id),
                false,
            );
            let _ = crate::plugin_host::PluginHostFeature::step_active_gc(s, input_waiting);
            #[cfg(windows)]
            win_optimize::on_sweep(false, input_waiting);
        }
    }
}

/// Runs window-level, strictly non-disruptive cleanups whose owning UI surface is closed/inactive.
fn run_quiet_cleanups(s: &mut App) {
    let _ = s;
    #[cfg(not(target_arch = "wasm32"))]
    {
        let browser = Tracked::untracked(&s.workspace_panes.browser);
        if browser.host.visible_tabs().is_empty()
            && !crate::plugin_host::ui::editors::plugin_focused(s, crate::browser::PLUGIN)
            && let Ok(mut h) = browser.history.try_borrow_mut()
            && let Some(store) = h.as_mut()
            && store.index_bytes() > 0
        {
            store.evict_index();
        }
    }
    #[cfg(feature = "office")]
    if !crate::office::is_open() {
        let _ = crate::office::on_rest();
    }
    crate::view::tab_preview::trim_idle(s);
    crate::plugin_host::services::store::rest_parsed_caches();
    let _ = crate::plugin_host::runtime::precompile::evict_unused_ready(s, false);
    let _ = crate::plugin_host::PluginHostFeature::trim_images_maintenance(s);
}

#[cfg(windows)]
pub(super) fn on_windows_full_rest() {
    win_optimize::on_full_rest();
}

/// Process-wide (UI-thread) explicit state machine pacing off-UI Windows `HeapOptimizeResources`
/// passes (without `HeapCompact`) under one shared cooldown across all open windows and both
/// active and maintenance sweeps.
#[cfg(windows)]
mod win_optimize {
    use std::cell::Cell;
    use std::time::Duration;

    use rune::time::Instant;

    /// Initial delay after the first active 30 s sweep (55 s -> fires cleanly on the ~90 s sweep).
    const FIRST_DELAY: Duration = Duration::from_secs(55);
    /// Shared cooldown between active and maintenance `HeapOptimizeResources` passes (85 s).
    const COOLDOWN: Duration = Duration::from_secs(85);

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    enum State {
        #[default]
        Idle,
        Armed { due: Instant },
        Deferred,
    }

    #[derive(Clone, Copy, Debug)]
    enum Event {
        ActiveSweep { now: Instant, input_waiting: bool },
        Maintenance { now: Instant, input_waiting: bool },
        FullRest,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum OptimizeEffect {
        None,
        Optimize,
    }

    fn step(state: &mut State, event: Event) -> OptimizeEffect {
        match (*state, event) {
            (_, Event::FullRest) => {
                *state = State::Idle;
                OptimizeEffect::None
            }
            (State::Idle, Event::ActiveSweep { now, .. }) => {
                *state = State::Armed { due: now + FIRST_DELAY };
                OptimizeEffect::None
            }
            (State::Idle, Event::Maintenance { input_waiting: true, .. }) => {
                *state = State::Deferred;
                OptimizeEffect::None
            }
            (State::Idle, Event::Maintenance { now, input_waiting: false }) => {
                *state = State::Armed { due: now + COOLDOWN };
                OptimizeEffect::Optimize
            }
            (
                State::Armed { due },
                Event::ActiveSweep { now, input_waiting }
                | Event::Maintenance { now, input_waiting },
            ) if now >= due => {
                if input_waiting {
                    *state = State::Deferred;
                    OptimizeEffect::None
                } else {
                    *state = State::Armed { due: now + COOLDOWN };
                    OptimizeEffect::Optimize
                }
            }
            (State::Armed { .. }, Event::ActiveSweep { .. } | Event::Maintenance { .. }) => {
                OptimizeEffect::None
            }
            (
                State::Deferred,
                Event::ActiveSweep { now, input_waiting: false }
                | Event::Maintenance { now, input_waiting: false },
            ) => {
                *state = State::Armed { due: now + COOLDOWN };
                OptimizeEffect::Optimize
            }
            (
                State::Deferred,
                Event::ActiveSweep { input_waiting: true, .. }
                | Event::Maintenance { input_waiting: true, .. },
            ) => OptimizeEffect::None,
        }
    }

    thread_local! {
        static GATE: Cell<State> = const { Cell::new(State::Idle) };
    }

    pub(super) fn on_sweep(maintenance: bool, input_waiting: bool) {
        let now = rune::time::now();
        let ev = if maintenance {
            Event::Maintenance { now, input_waiting }
        } else {
            Event::ActiveSweep { now, input_waiting }
        };
        let effect = GATE.with(|c| {
            let mut s = c.get();
            let effect = step(&mut s, ev);
            c.set(s);
            effect
        });
        if effect == OptimizeEffect::Optimize {
            crate::optimize_windows_heaps_bg();
        }
    }

    pub(super) fn on_full_rest() {
        GATE.with(|c| {
            let mut s = c.get();
            let _ = step(&mut s, Event::FullRest);
            c.set(s);
        });
    }
}

/// Trims UI-thread `session-view` timeline and tool TLS caches to the active session(s) shown in
/// this window (and any live sibling windows across all servers) so cold tabs drop out while active
/// sessions stay 100% warm. When another live window is open, downgrades `full_rest` to bounded
/// maintenance trimming so shared tool/estimate caches are never cleared under an active sibling.
fn trim_session_view_tls(s: &App, full_rest: bool) {
    let win_id = &Tracked::untracked(&s.window).id;
    if crate::windows::any_other_window_unreported(win_id) {
        return;
    }
    let full_rest = full_rest && !crate::windows::any_other_live_window(win_id);
    let mut active: Vec<String> = Vec::new();
    if let Route::Session { id, .. } = Tracked::untracked(&s.route) {
        active.push(id.clone());
    }
    active.extend(crate::windows::other_windows_all_shown(win_id));
    active.sort_unstable();
    active.dedup();
    let refs: Vec<&str> = active.iter().map(String::as_str).collect();
    session_view::trim_caches_at_rest(Some(&refs), full_rest);
}

/// Trims `MediaStore` after `on_tab_closed` forgets the closed tab's pages and transcripts so
/// `prune_orphan_inline` reclaims its inline images immediately without evicting a sibling tab
/// freshly prepared by `select_tab`.
pub(super) fn trim_media_after_tab_close(s: &mut App, was_shown: bool, dropped_any: bool) {
    if was_shown && matches!(&*s.route, Route::Home) {
        if Tracked::untracked(&s.composer_ext.attach.store).viewing.is_some() {
            s.composer_ext.attach.store.clear_viewing();
        }
        s.composer_ext.attach.store.rest();
    } else if dropped_any || was_shown {
        s.composer_ext.attach.store.trim_active();
    }
}

fn strip_shared_tool_files(
    parts: &mut opencode_kit::model::Parts,
    bg_files: &mut Vec<opencode_kit::model::Attachment>,
) {
    use opencode_kit::model::Part;
    parts.update_each(|_, part| {
        let Part::Tool(tool) = part else { return false };
        if tool.files().is_empty() { return false; }
        // Drop shared (`strong_count > 1`) clones synchronously (refcount decrement only, 0 B freed)
        // so `prune_orphan_inline` sees `strong_count <= own` and offloads the `InlineEntry`
        // (pixels + final `Arc<[u8]>`). Sole-owner (`strong_count == 1`) blobs move to `bg-drop`.
        for f in tool.files() {
            if f.media.is_none() && !f.bytes.is_empty() && std::sync::Arc::strong_count(&f.bytes) == 1 {
                bg_files.push(f.clone());
            }
        }
        tool.set_files(Vec::new());
        true
    });
}

/// Clears cold chunks via `PackEvent::Clear` (unregistering `LIVE_COLD_USERS` before
/// `retain_global_user_messages` runs), drops shared tool-part `Arc` clones so `prune_orphan_inline`
/// immediately reclaims closed-tab inline pixels, and offloads heavy `Transcript` + sole-owner
/// attachment buffers onto the shared `bg-drop` worker.
pub(super) fn drop_transcripts_off_ui(mut transcripts: Vec<opencode_kit::model::Transcript>) {
    let mut bg_files = Vec::new();
    for t in &mut transcripts {
        t.clear_cold();
        for msg in &mut t.messages {
            match msg {
                opencode_kit::model::Message::Assistant(a) => strip_shared_tool_files(&mut a.parts, &mut bg_files),
                opencode_kit::model::Message::Note { step, .. } => strip_shared_tool_files(&mut step.parts, &mut bg_files),
                _ => {}
            }
        }
    }
    transcripts.retain(|t| !t.messages.is_empty());
    if !transcripts.is_empty() || !bg_files.is_empty() {
        opencode_ui::drop_off_ui((transcripts, bg_files));
    }
}

fn record_attachments(
    files: &[opencode_kit::model::Attachment],
    ref_hashes: &mut HashSet<String>,
    inline_keys: &mut Option<&mut HashSet<(usize, usize)>>,
) {
    for f in files {
        if let Some(hash) = &f.media {
            ref_hashes.insert(hash.clone());
        } else if !f.bytes.is_empty()
            && let Some(keys) = inline_keys.as_mut()
        {
            keys.insert((f.bytes.as_ptr() as usize, f.bytes.len()));
        }
    }
}

fn collect_transcript_media(
    t: &opencode_kit::model::Transcript,
    ref_hashes: &mut HashSet<String>,
    mut inline_keys: Option<&mut HashSet<(usize, usize)>>,
) {
    use opencode_kit::model::{Message, Part, has_user_files, user_files};
    let check_user_files = has_user_files();
    for msg in &t.messages {
        match msg {
            Message::User { id, .. } if check_user_files => record_attachments(&user_files(id), ref_hashes, &mut inline_keys),
            Message::Assistant(a) => {
                for p in &a.parts {
                    if let Part::Tool(tool) = p { record_attachments(tool.files(), ref_hashes, &mut inline_keys); }
                }
            }
            Message::Note { step, .. } => {
                for p in &step.parts {
                    if let Part::Tool(tool) = p { record_attachments(tool.files(), ref_hashes, &mut inline_keys); }
                }
            }
            _ => {}
        }
    }
    if check_user_files {
        for chunk in t.cold.chunks() {
            for uid in chunk.user_ids() {
                record_attachments(&user_files(uid.as_ref()), ref_hashes, &mut inline_keys);
            }
        }
    }
}

fn collect_inbox_media(
    inbox: &opencode_kit::model::Inbox,
    ref_hashes: &mut HashSet<String>,
    mut inline_keys: Option<&mut HashSet<(usize, usize)>>,
) {
    for item in &inbox.items {
        record_attachments(&item.files, ref_hashes, &mut inline_keys);
    }
}

/// Immediate cleanup when switching tabs: closes any open lightbox, drains parked peer pixels,
/// and dehydrates departing-tab pixels down to `TAB_SWITCH_PIXEL_BUDGET` while pinning the
/// incoming tab's warm images, inbox items, and composer queue attachments. Skips the O(N)
/// transcript walk whenever the store is already under budget and has no `Fetched::Ready` blobs.
pub(super) fn on_tab_switched(s: &mut App, incoming_session: Option<&str>) {
    if Tracked::untracked(&s.composer_ext.attach.store).viewing.is_some() {
        s.composer_ext.attach.store.clear_viewing();
    }
    let store = Tracked::untracked(&s.composer_ext.attach.store);
    let pinned = &Tracked::untracked(s.composer_ext.attach.queue_tracked()).files;
    if let Some(sid) = incoming_session && store.needs_tab_switch_pins() {
        let mut ref_hashes = HashSet::new();
        let mut inline_keys = HashSet::new();
        if let Some(t) = Tracked::untracked(&s.transcripts).get(sid) {
            collect_transcript_media(t, &mut ref_hashes, Some(&mut inline_keys));
        }
        if let Some(inbox) = Tracked::untracked(&s.inboxes).get(sid) {
            collect_inbox_media(inbox, &mut ref_hashes, Some(&mut inline_keys));
        }
        store.trim_on_tab_switch(
            pinned,
            (!ref_hashes.is_empty()).then_some(&ref_hashes),
            (!inline_keys.is_empty()).then_some(&inline_keys),
        );
        return;
    }
    store.trim_on_tab_switch(pinned, None, None);
}

fn collect_visible_ref_hashes(s: &App, other_shown: &[String]) -> HashSet<String> {
    let mut out = HashSet::new();
    let active_server = crate::servers::runtime::active(s);
    let transcripts = Tracked::untracked(&s.transcripts);
    let inboxes = Tracked::untracked(&s.inboxes);
    let mut add = |sid: &str| {
        if let Some(t) = transcripts.get(sid) { collect_transcript_media(t, &mut out, None); }
        if let Some(inbox) = inboxes.get(sid) { collect_inbox_media(inbox, &mut out, None); }
    };
    if let Route::Session { server, id } = Tracked::untracked(&s.route) && server == active_server {
        add(id);
    }
    if let Some(o) = Tracked::untracked(&s.opening) {
        add(&o.id);
        if let Route::Session { server, id } = &o.from && server == active_server {
            add(id);
        }
    }
    for sid in other_shown {
        add(sid);
    }
    out
}

/// Applies the appropriate `MediaStore` trim policy for one server during `sweep_current_server`.
pub(super) fn sweep_media_store(
    s: &mut App,
    mode: SweepMode,
    is_initial: bool,
    has_surface: bool,
    other_shown: &[String],
) {
    if !has_surface {
        s.composer_ext.attach.store.rest_pixels();
    } else if mode == SweepMode::FullRest || (mode == SweepMode::Maintenance && !is_initial) {
        s.composer_ext.attach.store.rest();
    } else if mode == SweepMode::Maintenance {
        let active_refs = collect_visible_ref_hashes(s, other_shown);
        let pinned = &Tracked::untracked(s.composer_ext.attach.queue_tracked()).files;
        s.composer_ext.attach.store.trim_maintenance(pinned, &active_refs);
    } else {
        s.composer_ext.attach.store.trim_active();
    }
}
