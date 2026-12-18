//! Experimental sidebar multi-select with bulk actions
//! (`packages/app/src/shell/titlebar/sidebar-selection.tsx`, `opencode#69476`).
//!
//! Gated on the server `sidebar_multi_select` UI flag at each listed server's default location.
//! Shift-click selects a range (Cmd/Ctrl+Shift-click adds a range), Cmd/Ctrl-click toggles one
//! row, plain click or Escape clears, right-clicking a selected row when 2+ items are selected
//! opens the bulk context menu, and `SidebarSelectionBar` sits at the bottom of the sidebar list.

mod actions;
mod machine;
mod model;
mod view;

use opencode_kernel::{EscapeLayer, Feature, KernelBuilder, OverlayRegistration, Slot};
use opencode_kit::servers::ServerKey;
use rune::{El, PointerPress, Tx};
use rustc_hash::FxHashSet;
use session_view::palette::Pal;

use crate::App;
use crate::shell::navigation::{self, NavCacheStamp};
use crate::tabs::actions::NavSurface;

use machine::{SidebarSelectionEvent, SidebarSelectionState};
use model::SelectionSummary;

pub(crate) const BULK_DELETE_OVERLAY_ID: &str = "dialog.sidebar_bulk_delete";

type CellVer = (u64, u64);

#[inline]
fn cell_ver<T>(t: &rune::Tracked<T>) -> CellVer {
    (rune::Tracked::id(t), rune::Tracked::version(t))
}

#[inline]
fn slot_ver<T: 'static>(s: &App, slot: &'static Slot<T>) -> CellVer {
    (s.kernel.slots.cell_id(slot), s.kernel.slots.version(slot))
}

#[derive(PartialEq, Eq)]
struct TabsPruneStamp {
    source: CellVer,
    tabs: CellVer,
    pins: CellVer,
    checkout: CellVer,
    route: CellVer,
    settings_open: bool,
    servers_ver: u64,
    sidecar_stamp: u64,
    plugin_servers_ver: u64,
    home_store_ver: u64,
    owners_ver: u64,
    strip_motion: CellVer,
    sessions_lineage: CellVer,
    session_states: CellVer,
    local_server_disabled: bool,
}

/// Version stamp of every input that can change the key set returned by `model::collect_items` for
/// the active `NavSurface` (`NavSurface::Narrow` is rejected by `enabled` before stamping).
/// `Sessions` reuses `shell::navigation::NavCacheStamp` directly so it stays in lockstep with
/// `cached_view`. Both variants are boxed to keep `SidebarSelectionStore` compact while idle and
/// prevent enum-variant size skew; cache hits compare against stack values without allocating.
enum PruneStamp {
    Tabs(Box<TabsPruneStamp>),
    Sessions(Box<NavCacheStamp>),
}

#[derive(Default)]
pub(crate) struct SidebarSelectionStore {
    pub(crate) state: SidebarSelectionState,
    pub(crate) last_mode: Option<NavSurface>,
    pub(crate) confirm_delete: Option<Vec<(ServerKey, String)>>,
    pub(crate) mod_held: bool,
    prune_stamp: Option<PruneStamp>,
}

pub(crate) static SIDEBAR_SELECTION: Slot<SidebarSelectionStore> = Slot::new();

pub(crate) struct SidebarSelectionFeature;

impl Feature<App> for SidebarSelectionFeature {
    fn id(&self) -> &'static str {
        "feature.sidebar-selection"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&SIDEBAR_SELECTION);
        builder.schedule(crate::tick::stage::REACT_SHELL, "sidebar-selection.poll", poll);
        builder.register_overlay(
            OverlayRegistration::<App>::new(BULK_DELETE_OVERLAY_ID)
                .with_render(crate::overlays::layer::ACTION_DIALOG, view::delete_dialog)
                .with_dismiss(actions::cancel_delete),
        );
        builder.register_escape_layer(EscapeLayer::<App>::new(
            "escape.sidebar_selection",
            crate::overlays::escape_band::FALLBACK,
            is_active,
            |s, _, tx| clear(s, tx),
        ));
    }
}

/// Whether sidebar multi-select is enabled for the active sidebar surface. Side tabs have their
/// own (`tabs::sections`).
pub(crate) fn enabled(s: &App) -> bool {
    s.shows_sidebar()
        && s.nav_surface() != NavSurface::Narrow
        && !crate::tabs::sections::on(s)
        && crate::session::meta::flags::any_server_flag(s, "sidebar_multi_select")
}

/// Whether a sidebar multi-selection is currently non-empty.
pub(crate) fn is_active(s: &App) -> bool {
    enabled(s) && s.kernel.slots.get(&SIDEBAR_SELECTION).state.is_active()
}

/// Whether the bulk delete confirmation modal is open.
pub(crate) fn confirming_delete(s: &App) -> bool {
    s.kernel.slots.get(&SIDEBAR_SELECTION).confirm_delete.is_some()
}

/// Whether `key` is currently multi-selected.
pub(crate) fn is_selected(s: &App, key: &str) -> bool {
    enabled(s) && s.kernel.slots.get(&SIDEBAR_SELECTION).state.is_selected(key)
}

/// Deduplicated item count of the current multi-selection (`0` when idle or disabled).
pub(crate) fn count(s: &App) -> usize {
    if !is_active(s) {
        return 0;
    }
    summary(s).count
}

/// Whether Shift or Cmd/Ctrl is held while sidebar multi-select is active (used to suppress
/// vertical `TabStrip` drag activation on modifier-clicks).
pub(crate) fn mod_held(s: &App) -> bool {
    enabled(s) && s.kernel.slots.get(&SIDEBAR_SELECTION).mod_held
}

/// Tracks modifier state for drag prevention on vertical `TabStrip` without rebuilding when the
/// flag is off. Returns `true` when `mod_held` changed.
pub(crate) fn on_modifiers(s: &mut App, mods: rune::Mods) -> bool {
    let next = enabled(s) && machine::is_modifier(mods);
    if s.kernel.slots.untracked(&SIDEBAR_SELECTION).mod_held == next {
        return false;
    }
    s.kernel.slots.get_mut(&SIDEBAR_SELECTION).mod_held = next;
    true
}

/// Clears the current selection.
pub(crate) fn clear(s: &mut App, tx: &mut Tx) {
    if !s.kernel.slots.untracked(&SIDEBAR_SELECTION).state.is_active() {
        return;
    }
    let store = s.kernel.slots.get_mut(&SIDEBAR_SELECTION);
    store.prune_stamp = None;
    if store.state.step(SidebarSelectionEvent::Clear) {
        tx.instant();
    }
}

/// Computes the bulk-action summary for the current selection.
pub(crate) fn summary(s: &App) -> SelectionSummary {
    let keys = s.kernel.slots.get(&SIDEBAR_SELECTION).state.keys();
    if keys.is_empty() {
        return SelectionSummary::default();
    }
    let items = model::collect_items(s);
    model::summarize(s, keys, &items)
}

/// Handles a primary press on selectable row `key`.
/// Returns `true` when a selection modifier handled the click (caller skips navigation).
pub(crate) fn handle_press(s: &mut App, key: &str, tx: &mut Tx) -> bool {
    if !enabled(s) {
        return false;
    }
    let mods = tx.mods();
    if !machine::is_modifier(mods) {
        clear(s, tx);
        return false;
    }
    let items = model::collect_items(s);
    let ordered_keys: Vec<String> = items.iter().map(|i| i.key.clone()).collect();
    let active_key = items.iter().find(|i| i.active).map(|i| i.key.as_str());
    let event = if mods.shift {
        SidebarSelectionEvent::Range {
            key,
            ordered_keys: &ordered_keys,
            active_key,
            additive: machine::is_mod(mods),
        }
    } else {
        SidebarSelectionEvent::Toggle { key, ordered_keys: &ordered_keys }
    };
    let mode = s.nav_surface();
    let store = s.kernel.slots.get_mut(&SIDEBAR_SELECTION);
    store.last_mode = Some(mode);
    store.prune_stamp = None;
    if store.state.step(event) {
        tx.instant();
    }
    if !mods.shift {
        crate::tab_hints::picked(s, tx);
    }
    true
}

/// Handles a secondary press (context menu) on selectable row `key`.
/// Clears the selection if `key` is not selected; opens the bulk menu and returns `true` when
/// `key` is selected and 2+ items are selected.
pub(crate) fn handle_context_menu(s: &mut App, key: &str, press: PointerPress, tx: &mut Tx) -> bool {
    if !enabled(s) {
        return false;
    }
    let selected = s.kernel.slots.untracked(&SIDEBAR_SELECTION).state.is_selected(key);
    if !selected {
        clear(s, tx);
        return false;
    }
    if summary(s).count > 1 {
        view::open_bulk_menu(s, press.into(), false, tx);
        return true;
    }
    false
}

/// Renders the selection bar at the bottom of the sidebar list when items are selected.
pub(crate) fn bar(s: &App, p: &Pal) -> Option<El> {
    view::bar(s, p)
}

fn tabs_prune_stamp(s: &App) -> TabsPruneStamp {
    TabsPruneStamp {
        source: cell_ver(&s.source),
        tabs: cell_ver(&s.tabs),
        pins: slot_ver(s, &crate::tabs::pins::PINS),
        checkout: cell_ver(s.checkout.tracked()),
        route: cell_ver(&s.route),
        settings_open: s.settings_open(),
        servers_ver: crate::servers::version(),
        sidecar_stamp: crate::servers::runtime::sidecar_stamp(),
        plugin_servers_ver: crate::plugin_host::server_sources::version(),
        home_store_ver: crate::projects::home::store_version(),
        owners_ver: crate::plugin_host::services::session::owners::version(s),
        strip_motion: slot_ver(s, &crate::tabs::strip_motion::STRIP_MOTION),
        sessions_lineage: crate::session_cost::sessions_lineage_version(s),
        session_states: cell_ver(&s.services.session_states),
        local_server_disabled: crate::servers::local_server_disabled(),
    }
}

fn prune_now(
    s: &mut App,
    mode: NavSurface,
    next_stamp: impl FnOnce(Option<PruneStamp>) -> PruneStamp,
) -> bool {
    let available: FxHashSet<String> = model::collect_items(s).into_iter().map(|i| i.key).collect();
    let store = s.kernel.slots.get_mut(&SIDEBAR_SELECTION);
    store.last_mode = Some(mode);
    let changed = store.state.step(SidebarSelectionEvent::Prune { available: &available });
    let prev = store.prune_stamp.take();
    store.prune_stamp = store.state.is_active().then(|| next_stamp(prev));
    changed
}

/// Clears selection on mode switch or flag disable, and prunes rows that left the list.
fn poll(s: &mut App, _now: f64, _tx: &mut Tx) -> bool {
    if !s.kernel.slots.untracked(&SIDEBAR_SELECTION).state.is_active() {
        return false;
    }
    let mode = s.nav_surface();
    if !enabled(s) {
        let store = s.kernel.slots.get_mut(&SIDEBAR_SELECTION);
        store.last_mode = Some(mode);
        store.mod_held = false;
        store.prune_stamp = None;
        return store.state.step(SidebarSelectionEvent::Clear);
    }
    if s.kernel.slots.untracked(&SIDEBAR_SELECTION).last_mode.is_some_and(|prev| prev != mode) {
        let store = s.kernel.slots.get_mut(&SIDEBAR_SELECTION);
        store.last_mode = Some(mode);
        store.prune_stamp = None;
        return store.state.step(SidebarSelectionEvent::Clear);
    }
    match mode {
        NavSurface::Narrow => false,
        NavSurface::Tabs => {
            let stamp = tabs_prune_stamp(s);
            let store = s.kernel.slots.untracked(&SIDEBAR_SELECTION);
            if store.last_mode == Some(mode)
                && matches!(store.prune_stamp.as_ref(), Some(PruneStamp::Tabs(prev)) if **prev == stamp)
            {
                return false;
            }
            prune_now(s, mode, |prev| match prev {
                Some(PruneStamp::Tabs(mut boxed)) => {
                    *boxed = stamp;
                    PruneStamp::Tabs(boxed)
                }
                _ => PruneStamp::Tabs(Box::new(stamp)),
            })
        }
        NavSurface::Sessions => {
            let stamp = navigation::read_cache_stamp(s);
            let store = s.kernel.slots.untracked(&SIDEBAR_SELECTION);
            if store.last_mode == Some(mode)
                && matches!(store.prune_stamp.as_ref(), Some(PruneStamp::Sessions(prev)) if **prev == stamp)
            {
                return false;
            }
            prune_now(s, mode, |prev| match prev {
                Some(PruneStamp::Sessions(mut boxed)) => {
                    *boxed = stamp;
                    PruneStamp::Sessions(boxed)
                }
                _ => PruneStamp::Sessions(Box::new(stamp)),
            })
        }
    }
}