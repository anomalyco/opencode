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
//! 5. **`review.prune_cache` + `review.trim_maintenance`** (in `trim`) — Guard: runs after
//!    `collect_all_kept(s, &keys, true)` and checks `has_prunable_cache` / `has_prunable_maintenance`
//!    untracked first so clean windows avoid bumping `REVIEW`. Reclaims stale `cache` snapshots,
//!    `vcs_cache` entries, orphaned `waiting` keys, cold `full_texts`, and heavy diff data on
//!    inactive sessions — and on the active session too when Review, narrow Changes, and any
//!    visible `ui.diffView` are closed (immediately on `Maintenance` / `FullRest`, or after a 30 s
//!    cooling window on `Active` sweeps), preserving `active_path`, `mode`, collapsed `tree`
//!    folders, and at most one compact `CachedReview <= 512 KiB` for instant reopen.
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
//! 10. **Oversized (`> 2 MiB`) PsychoScript VM full-GC escape hatch** (`collect_garbage_maintenance`)
//!     — permits at most one settled (or `>= MAX_DIRTY_DEFER_SWEEPS`) oversized `Dirty` VM per
//!     5-minute maintenance pass (while `!input_waiting`) to run `Script::collect_garbage()`
//!     (`GcShrinkMode::Full`), preventing multi-hour `8k–64k`-slot arena bloat when `App::on_rest`
//!     is starved.
//! 11. **Safe `FullRest` cold cleanups & single-window `retain_global_user_messages`** — prunes
//!     inactive theme/palette tables (`opencode_ui::themes::prune_inactive_on_rest`, while Settings is
//!     closed across all open windows), trims unmounted virtual Markdown plans (`files::markdown::rest_trim_cache`), and
//!     runs full `retain_global_user_messages` (in `keep::run_user_retain`) when single-window,
//!     `!input_waiting`, and zero `session_pages` workers are in flight.
//! 12. **Windows `win_optimize`** (`#[cfg(target_os = "windows")]`) — paces off-UI
//!     `HeapSetInformation(NULL, HeapOptimizeResources, ...)` plus gated
//!     `HeapCompact(GetProcessHeap(), 0)` under a shared 90 s process-wide compaction cooldown
//!     (coordinated with `App::on_rest`) when user input has been quiet for `>= 2.0 s` and
//!     either `Maintenance` excess `(anon - live)` `>= 8 MiB` / excess `(private_commit - live)`
//!     `>= 48 MiB` / live drop `>= 4 MiB` or `Active` sharp live drop `>= 16 MiB` / excess
//!     `(anon - live)` `> 24 MiB` / excess `(private_commit - live)` `>= 48 MiB`.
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

// `deny` instead of `forbid`: `split` expands `#[rune::split]` with `#[allow(unsafe_code)]`
// under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

mod media;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) mod split;
#[cfg(target_os = "windows")]
mod win_optimize;

use std::collections::HashSet;

use rune::Tracked;

use crate::{App, Route};

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
pub(super) use media::drop_transcripts_now;
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(super) use media::{
    drop_transcripts_off_ui, on_tab_switched, sweep_media_store, trim_media_after_tab_close,
};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use split::{
    drop_transcripts_now, drop_transcripts_off_ui, on_tab_switched, sweep_media_store,
    trim_media_after_tab_close,
};

/// Interval (in `App::clock` seconds) between quiet maintenance runs when `App::on_rest` has
/// not fired (`5 minutes`).
const MAINTENANCE_INTERVAL_SECS: f64 = 300.0;

/// Intensity of a single `sweep_all` pass (mutually exclusive so illegal flag pairs cannot exist).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SweepMode {
    /// Standard 30-second active sweep (or 5-second Linux fast-drop sweep).
    Active,
    /// 5-minute active quiet maintenance pass when `App::on_rest` has been starved.
    Maintenance,
    /// Full `App::on_rest` idle pass (`10 s` zero redraws).
    FullRest,
    /// `wasm32` tab-hide / screen-lock rest pass: `0 B` decoded thumbnail pixels, `1 MiB`
    /// active-session `ref_bytes` cap, and synchronous heap release before browser suspension.
    #[cfg(target_arch = "wasm32")]
    HiddenRest,
}

impl SweepMode {
    pub(super) fn is_full_rest(self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            matches!(self, Self::FullRest | Self::HiddenRest)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self == Self::FullRest
        }
    }

    pub(super) fn is_rest_or_maintenance(self) -> bool {
        self != Self::Active
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn is_hidden_rest(self) -> bool {
        self == Self::HiddenRest
    }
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
        (
            MaintenanceState::Rested,
            MaintenanceEvent::Activity { now } | MaintenanceEvent::PeriodicSweep { now, .. },
        ) => {
            *state = MaintenanceState::Armed { due: now + MAINTENANCE_INTERVAL_SECS };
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
            MaintenanceState::Deferred,
            MaintenanceEvent::PeriodicSweep { now, input_waiting: false }
            | MaintenanceEvent::RestedPoll { now, input_waiting: false },
        ) => {
            *state = MaintenanceState::Armed { due: now + MAINTENANCE_INTERVAL_SECS };
            MaintenanceEffect::Run
        }
        _ => MaintenanceEffect::None,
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
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    split::sync_visibility(s);
    let slot = s.kernel.slots.get_or_default(&super::SWEEP);
    slot.phase = next;
    if matches!(prev, super::MemorySweep::Rested) && next.is_scheduled() {
        let _ = step_maintenance(&mut slot.maintenance, MaintenanceEvent::Activity { now });
    }
}

/// Disarms `MemorySweep` and resets `MaintenanceState` back to `Rested` on full `App::on_rest`.
pub(super) fn reset_on_rest(s: &mut App) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    split::sync_visibility(s);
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

fn step_maintenance_slot(
    s: &mut App,
    prev: MaintenanceState,
    event: MaintenanceEvent,
) -> MaintenanceEffect {
    let mut next = prev;
    let eff = step_maintenance(&mut next, event);
    if next != prev {
        s.kernel.slots.get_or_default(&super::SWEEP).maintenance = next;
    }
    eff
}

/// Advances the per-window maintenance machine on a periodic 30-second sweep and returns the
/// resulting [`SweepMode`] without dirtying `SWEEP` when the state does not change.
pub(super) fn take_periodic_mode(s: &mut App, now: f64, input_waiting: bool) -> SweepMode {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    split::sync_visibility(s);
    let prev = s
        .kernel
        .slots
        .try_untracked(&super::SWEEP)
        .map_or(MaintenanceState::Rested, |sl| sl.maintenance);
    match step_maintenance_slot(s, prev, MaintenanceEvent::PeriodicSweep { now, input_waiting }) {
        MaintenanceEffect::Run => SweepMode::Maintenance,
        MaintenanceEffect::None => SweepMode::Active,
    }
}

/// Checks an already-armed or deferred maintenance deadline while `MemorySweep` is `Rested`
/// (`!changed && running.is_empty()`, e.g. visual-only redraws starving `App::on_rest`) without
/// arming any extra timer. Fast-paths to `false` with one untracked read when not due.
pub(super) fn take_rested_due(s: &mut App, now: f64, tx: &rune::Tx) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    split::sync_visibility(s);
    let Some(prev) = s.kernel.slots.try_untracked(&super::SWEEP).map(|sl| sl.maintenance) else {
        return false;
    };
    let due_now = match prev {
        MaintenanceState::Rested => false,
        MaintenanceState::Armed { due } => now + 1e-6 >= due,
        MaintenanceState::Deferred => true,
    };
    due_now
        && step_maintenance_slot(s, prev, MaintenanceEvent::RestedPoll { now, input_waiting: tx.input_waiting() })
            == MaintenanceEffect::Run
}

/// Runs post-server rest/maintenance/active hooks: browser history index eviction, inactive Office
/// sidecar GPU pool trim, registered `full_rest` hooks, plugin cache pruning, and incremental GC.
pub(super) fn run_tail_hooks(
    s: &mut App,
    mode: SweepMode,
    kept_ids: &HashSet<String>,
    now: f64,
    input_waiting: bool,
) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { run_tail_hooks_impl(s, mode, kept_ids, now, input_waiting); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split::run_tail_hooks(s, mode, kept_ids, now, input_waiting); }
}

#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn run_tail_hooks_impl(
    s: &mut App,
    mode: SweepMode,
    kept_ids: &HashSet<String>,
    now: f64,
    input_waiting: bool,
) {
    super::trim::trim_caches_post_sweep(s, mode);
    crate::panels::trim_panel_root_cache(s, !matches!(mode, SweepMode::Active));
    if mode.is_rest_or_maintenance() {
        Tracked::untracked(&s.appearance_state.icons).trim_unused();
    }
    #[cfg(not(target_arch = "wasm32"))]
    crate::surfaces::browser::rpc::trim_reconcile_scratch(s);
    match mode {
        SweepMode::FullRest => {
            crate::plugin_host::dormant::sleep_unused(s);
            storage_cold_trim::mark_trimmed();
            trim_session_view_tls(s, true);
            rune_kit::markdown::trim_unused();
            rune_kit::syntax::trim_unused();
            let _ = crate::plugin_host::runtime::precompile::evict_unused_ready(s, true);
            #[cfg(not(target_arch = "wasm32"))]
            {
                if let Ok(mut h) = Tracked::untracked(&s.workspace_panes.browser).history.try_borrow_mut()
                    && let Some(store) = h.as_mut()
                {
                    store.evict_index();
                    store.checkpoint_idle();
                }
                crate::surfaces::browser::rpc::trim_cold_captures(s);
                Tracked::untracked(&s.workspace_panes.browser).host.trim_idle_cpu_pools();
            }
            let scheduler = s.kernel.scheduler.clone();
            if scheduler.rest_names().next().is_some() {
                scheduler.run_rest(s, &|id| kept_ids.contains(id));
            }
        }
        #[cfg(target_arch = "wasm32")]
        SweepMode::HiddenRest => {
            crate::plugin_host::dormant::sleep_unused(s);
            storage_cold_trim::mark_trimmed();
            trim_session_view_tls(s, true);
            rune_kit::markdown::trim_unused();
            rune_kit::syntax::trim_unused();
            let _ = crate::plugin_host::runtime::precompile::evict_unused_ready(s, true);
            let scheduler = s.kernel.scheduler.clone();
            if scheduler.rest_names().next().is_some() {
                scheduler.run_rest(s, &|id| kept_ids.contains(id));
            }
        }
        SweepMode::Maintenance => {
            run_quiet_tail_body(s);
            let _ = crate::plugin_host::PluginHostFeature::prune_caches_maintenance(
                s,
                &|id| kept_ids.contains(id),
            );
            run_maintenance_gc_and_heap_impl(s, now, input_waiting);
        }
        SweepMode::Active => {
            run_active_tail_body(s, kept_ids, now);
            run_active_gc_and_heap_impl(s, now, input_waiting);
        }
    }
}

fn run_quiet_tail_body(s: &mut App) {
    trim_session_view_tls(s, false);
    crate::todos::rest(s, &|_| true);
    rune_kit::markdown::trim_unused();
    rune_kit::syntax::trim_unused();
    run_quiet_cleanups(s);
}

/// Runs the `QuietTailCleanups` slice of a 5-minute maintenance pass: post-sweep cache trims,
/// TLS/markdown/syntax trims, inactive surface cleanups, off-UI storage cold-cache trimming, and a
/// cold `region_with` / `rune::memo` tree trim.
pub(super) fn run_maintenance_quiet_tail(s: &mut App, tx: &mut rune::Tx) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { run_maintenance_quiet_tail_impl(s, tx); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split::run_maintenance_quiet_tail(s, tx); }
}

#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn run_maintenance_quiet_tail_impl(s: &mut App, tx: &mut rune::Tx) {
    super::trim::trim_caches_post_sweep(s, SweepMode::Maintenance);
    crate::panels::trim_panel_root_cache(s, true);
    Tracked::untracked(&s.appearance_state.icons).trim_unused();
    #[cfg(not(target_arch = "wasm32"))]
    crate::surfaces::browser::rpc::trim_reconcile_scratch(s);
    run_quiet_tail_body(s);
    tx.request_cold_trim();
}

fn run_active_tail_body(s: &mut App, kept_ids: &HashSet<String>, now: f64) {
    super::trim::trim_session_view_tls_active(s, kept_ids);
    rune_kit::markdown::trim_unused();
    rune_kit::syntax::trim_unused();
    storage_cold_trim::on_active_sweep(now);
    let _ = crate::plugin_host::PluginHostFeature::trim_source_images_active(s);
    let _ = crate::plugin_host::PluginHostFeature::prune_caches(
        s,
        &|id| kept_ids.contains(id),
        false,
    );
}

/// Runs the `ActiveTailHooks` slice of a 30-second active sweep (post-sweep cache trims,
/// TLS/markdown/syntax trims, one-shot off-UI storage cold trim, and lightweight plugin cache
/// pruning), leaving PsychoScript GC and heap optimization to `PluginGcAndHeap`.
pub(super) fn run_active_tail_hooks(s: &mut App, kept_ids: &HashSet<String>, now: f64) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { run_active_tail_hooks_impl(s, kept_ids, now); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split::run_active_tail_hooks(s, kept_ids, now); }
}

#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn run_active_tail_hooks_impl(s: &mut App, kept_ids: &HashSet<String>, now: f64) {
    super::trim::trim_caches_post_sweep(s, SweepMode::Active);
    crate::panels::trim_panel_root_cache(s, false);
    #[cfg(not(target_arch = "wasm32"))]
    crate::surfaces::browser::rpc::trim_reconcile_scratch(s);
    run_active_tail_body(s, kept_ids, now);
}

/// Runs the `PluginGcAndHeap` slice of a 30-second active sweep: bounded PsychoScript GC and
/// guarded Windows `SegmentHeap` optimization.
pub(super) fn run_active_gc_and_heap(s: &mut App, now: f64, input_waiting: bool) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { run_active_gc_and_heap_impl(s, now, input_waiting); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split::run_active_gc_and_heap(s, now, input_waiting); }
}

#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn run_active_gc_and_heap_impl(s: &mut App, now: f64, input_waiting: bool) {
    #[cfg(not(target_os = "windows"))]
    let _ = now;
    let _ = crate::plugin_host::PluginHostFeature::step_active_gc(s, input_waiting);
    #[cfg(target_os = "windows")]
    win_optimize::on_sweep(
        win_optimize::SweepKind::Active,
        windows_input_quiet(s, now, input_waiting),
    );
}

/// Runs the `PluginGcAndHeap` slice of a 5-minute maintenance pass: bounded PsychoScript GC and
/// guarded Windows `SegmentHeap` optimization.
pub(super) fn run_maintenance_gc_and_heap(s: &mut App, now: f64, input_waiting: bool) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { run_maintenance_gc_and_heap_impl(s, now, input_waiting); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { split::run_maintenance_gc_and_heap(s, now, input_waiting); }
}

#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
fn run_maintenance_gc_and_heap_impl(s: &mut App, now: f64, input_waiting: bool) {
    #[cfg(not(target_os = "windows"))]
    let _ = now;
    let _ = crate::plugin_host::memory::collect_garbage_maintenance(s, input_waiting);
    #[cfg(target_os = "windows")]
    win_optimize::on_sweep(
        win_optimize::SweepKind::Maintenance,
        windows_input_quiet(s, now, input_waiting),
    );
}

/// Dispatches `opencode_storage::trim_cold()` on a background worker on native targets (coalesced
/// via a single-flight `AtomicBool` so back-to-back sweeps never stack), and runs it inline on
/// `wasm32` where storage lives on the single browser thread.
pub(super) fn dispatch_storage_trim_cold() {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::sync::atomic::{AtomicBool, Ordering};
        static IN_FLIGHT: AtomicBool = AtomicBool::new(false);
        if IN_FLIGHT.swap(true, Ordering::AcqRel) {
            return;
        }
        if rune::task::spawn_background("storage-trim-cold", || {
            struct Reset;
            impl Drop for Reset {
                fn drop(&mut self) {
                    IN_FLIGHT.store(false, Ordering::Release);
                }
            }
            let _reset = Reset;
            opencode_storage::trim_cold();
        })
        .is_err()
        {
            IN_FLIGHT.store(false, Ordering::Release);
            opencode_storage::trim_cold();
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        opencode_storage::trim_cold();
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
        {
            if store.index_bytes() > 0 {
                store.evict_index();
            }
            store.checkpoint_idle();
        }
        crate::surfaces::browser::rpc::trim_cold_captures(s);
    }
    #[cfg(feature = "office")]
    if !crate::office::is_open() {
        let _ = crate::office::on_rest();
    }
    crate::view::tab_preview::trim_idle(s);
    super::trim_view_tls_and_web_fetch(s);
    if !crate::windows::any_window_settings_open(s) {
        opencode_ui::themes::prune_inactive_on_rest();
    }
    if let Some(m) = crate::files::split::ready_module(s) { (m.mr_trim_markdown)(); }
    dispatch_storage_trim_cold();
    storage_cold_trim::mark_trimmed();
    crate::plugin_host::services::store::rest_parsed_caches();
    crate::plugin_host::runtime::sidecar::trim_rest();
    let _ = crate::plugin_host::runtime::precompile::evict_unused_ready(s, false);
    let _ = crate::plugin_host::PluginHostFeature::trim_images_maintenance(s);
}

/// Brackets a 5-minute `SweepMode::Maintenance` pass in the shared perf process feed (zero-cost
/// single atomic load when no Perf Panel holds an active sampling lease).
pub(super) fn begin_maintenance_reclaim() {
    crate::shell::perf::process::note_maintenance_begin(
        rune::time::now(),
        crate::shell::perf::process::MaintenanceReclaimKind::MaintenanceSweep,
    );
}

/// Completes the UI-thread portion of a bracketed `SweepMode::Maintenance` pass (deferring the
/// post-reclaim OS sample on Windows if an off-UI `SegmentHeap` compaction worker is in flight).
pub(super) fn end_maintenance_reclaim() {
    crate::shell::perf::process::note_maintenance_end(rune::time::now());
}

/// UI-thread (`thread_local`) one-shot state machine triggering `opencode_storage::trim_cold()`
/// once on `SweepMode::Active` after 60 s uptime so boot-hydrated clean documents reclaim without
/// waiting for `App::on_rest`.
mod storage_cold_trim {
    use std::cell::Cell;

    const ACTIVE_TRIM_AFTER_SECS: f64 = 60.0;

    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    enum State { #[default] Pending, Done }
    enum Event { ActiveSweep { uptime: f64 }, Trimmed }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Effect { None, Trim }

    fn step(state: &mut State, event: Event) -> Effect {
        match (*state, event) {
            (State::Pending, Event::ActiveSweep { uptime }) if uptime >= ACTIVE_TRIM_AFTER_SECS => { *state = State::Done; Effect::Trim }
            (_, Event::Trimmed) => { *state = State::Done; Effect::None }
            _ => Effect::None,
        }
    }

    thread_local! { static GATE: Cell<State> = const { Cell::new(State::Pending) }; }

    pub(super) fn on_active_sweep(uptime: f64) {
        let eff = GATE.with(|c| { let mut s = c.get(); let e = step(&mut s, Event::ActiveSweep { uptime }); c.set(s); e });
        if eff == Effect::Trim { super::dispatch_storage_trim_cold(); }
    }

    pub(super) fn mark_trimmed() {
        GATE.with(|c| { let mut s = c.get(); let _ = step(&mut s, Event::Trimmed); c.set(s); });
    }
}

#[cfg(target_os = "windows")]
fn windows_input_quiet(s: &App, now: f64, input_waiting: bool) -> bool {
    !input_waiting
        && s.kernel
            .slots
            .try_untracked(&super::SWEEP)
            .is_none_or(|sl| sl.last_input.get().is_quiet_for(now, win_optimize::INPUT_QUIET_SECS))
}

#[cfg(target_os = "windows")]
pub(super) fn note_windows_input_activity() {
    win_optimize::note_input_activity();
}

#[cfg(target_os = "windows")]
pub(super) fn can_windows_rest_compact() -> bool {
    win_optimize::can_rest_compact()
}

#[cfg(target_os = "windows")]
pub(super) fn poll_windows_post_boot(s: &App, now: f64, input_waiting: bool) {
    let launch_ready = matches!(s.checkout.boot, crate::servers::runtime::Boot::Ready);
    win_optimize::poll_post_boot(launch_ready, windows_input_quiet(s, now, input_waiting));
}

#[cfg(target_os = "windows")]
pub(super) fn on_windows_view_closed() {
    win_optimize::on_view_closed();
}

#[cfg(target_os = "windows")]
pub(super) fn on_windows_full_rest() {
    win_optimize::on_full_rest();
}

/// Trims UI-thread `session-view` timeline and tool TLS caches to the active session(s) shown in
/// this window, any live sibling windows across all servers, and (on native desktop) every open
/// non-draft session tab across active and parked servers so open tabs stay warm across `FullRest`
/// and 5-minute `Maintenance` sweeps. When another live window is open, downgrades `full_rest` to
/// bounded maintenance trimming so shared tool/estimate caches are never cleared under an active sibling.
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
    #[cfg(not(target_arch = "wasm32"))]
    {
        // INVARIANT (Desktop open-tab residency): Retain every open non-draft session tab across
        // both active and parked servers in `session-view` TLS caches (`Projection`, `stamp_cache`,
        // `group_hash`, `VIEWABLE`) through `FullRest` and 5-minute `Maintenance` sweeps so
        // returning to any open tab never triggers a cold rebuild. `wasm32` keeps only active and
        // sibling-shown sessions so mobile Safari continues reclaiming aggressively.
        for tab in Tracked::untracked(&s.tabs) {
            if !tab.is_draft() {
                active.push(tab.id.clone());
            }
        }
    }
    active.extend(crate::windows::other_windows_all_shown(win_id));
    active.sort_unstable();
    active.dedup();
    let refs: Vec<&str> = active.iter().map(String::as_str).collect();
    session_view::trim_caches_at_rest(Some(&refs), full_rest);
}
