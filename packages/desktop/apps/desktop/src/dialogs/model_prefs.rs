//! The model list's Favorites and Recent, each model's effort (`session_view::pickers::prefs`),
//! and the explicit state machine coordinating deferred post-Frame-0 launch hydration.
//!
//! Model preferences live in Desktop's global `model` and `model.presets` keys
//! (`providers/models.tsx` `ModelState`). A run with no person at it (headless) reads them but
//! never writes them back, as it never writes tabs, drafts or settings; the harness standing in
//! for one (`--harness-writes`) saves them into its own root, as a window does.
//!
//! On deferred windowed launches (`launch::deferred()`), stores that Frame 0 does not render
//! (model presets, inactive tab/sidebar layout stores, file wrap preferences, prompt history,
//! unopened side-panel state, background-tab boot previews, and model prefs when Frame 0's
//! active session already carries an explicit model) stay [`HydrationState::Deferred`] until
//! either `on_ready` runs immediately after Frame 0 or a caller demands them earlier.

use opencode_kernel::Slot;
pub use session_view::pickers::{ModelPrefs, ModelPresetsStore};

use crate::pickers::Effort;
use crate::{App, Route};

/// Desktop's global store, which holds both keys.
const GLOBAL: &str = "opencode.global.dat";

pub fn load() -> ModelPrefs {
    let v = crate::storage::json(GLOBAL, "model").unwrap_or_default();
    ModelPrefs::from_json(&v, crate::attended().then_some(write as fn(String)))
}

pub fn load_presets() -> ModelPresetsStore {
    let v = crate::storage::json(GLOBAL, "model.presets").unwrap_or_default();
    ModelPresetsStore::from_json(&v, crate::attended().then_some(write_presets as fn(String)))
}

fn write(body: String) {
    crate::storage::set(GLOBAL, "model", body);
}

fn write_presets(body: String) {
    crate::storage::set(GLOBAL, "model.presets", body);
}

/// Explicit hydration state for one launch-restored store.
///
/// Defaults to [`HydrationState::Loaded`] so fixture runs, storybook worlds, and non-deferred
/// launches never trigger implicit storage reads on demand.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum HydrationState {
    #[default]
    Loaded,
    Deferred,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HydrationEvent {
    Defer,
    Hydrate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HydrationEffect {
    None,
    Load,
}

impl HydrationState {
    pub(crate) fn step(&mut self, event: HydrationEvent) -> HydrationEffect {
        match (*self, event) {
            (_, HydrationEvent::Defer) => {
                *self = Self::Deferred;
                HydrationEffect::None
            }
            (Self::Deferred, HydrationEvent::Hydrate) => {
                *self = Self::Loaded;
                HydrationEffect::Load
            }
            (Self::Loaded, HydrationEvent::Hydrate) => HydrationEffect::None,
        }
    }
}

/// Every launch store eligible for post-Frame-0 deferral, in hydration order.
///
/// Order invariants:
/// - `BootPreviews` runs first (before `storage::presented()` drops the boot packet).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Store {
    BootPreviews = 0,
    ModelPrefs = 1,
    ModelPresets = 2,
    Pins = 3,
    NavSections = 4,
    NavGroups = 5,
    NavSubagents = 6,
    OpenIn = 7,
    WrapPrefs = 8,
    PanelSidebar = 9,
    PromptHistory = 10,
}

impl Store {
    const ALL: [Store; 11] = [
        Self::BootPreviews,
        Self::ModelPrefs,
        Self::ModelPresets,
        Self::Pins,
        Self::NavSections,
        Self::NavGroups,
        Self::NavSubagents,
        Self::OpenIn,
        Self::WrapPrefs,
        Self::PanelSidebar,
        Self::PromptHistory,
    ];

    const LAYOUT: [Store; 4] = [Self::NavSections, Self::Pins, Self::NavGroups, Self::NavSubagents];
}

struct LaunchHydration {
    states: [HydrationState; Store::ALL.len()],
}

impl Default for LaunchHydration {
    fn default() -> Self {
        Self {
            states: [HydrationState::Loaded; Store::ALL.len()],
        }
    }
}

static LAUNCH_HYDRATION: Slot<LaunchHydration> = Slot::new_untracked_mut();

fn defer(s: &mut App, store: Store) {
    let slot = s
        .kernel
        .slots
        .get_or_default_mut_untracked(&LAUNCH_HYDRATION);
    let _ = slot.states[store as usize].step(HydrationEvent::Defer);
}

fn take_due(s: &mut App, store: Store) -> bool {
    let Some(slot) = s.kernel.slots.try_get_mut_untracked(&LAUNCH_HYDRATION) else {
        return false;
    };
    slot.states[store as usize].step(HydrationEvent::Hydrate) == HydrationEffect::Load
}

/// Whether Frame 0's composer chip or restored Settings screen reads `pickers.prefs`.
///
/// Home and Automations render no composer, and a restored session whose `SessionInfo.model`
/// already carries an explicit model (with no `Effort::Inherited` selection override) renders
/// directly from `saved_catalog` + `SessionInfo.model` without consulting `prefs.recent` or
/// `prefs.variant`.
fn needs_model_prefs_for_frame0(s: &App, is_settings: bool) -> bool {
    if is_settings || s.settings_open() {
        return true;
    }
    match &*s.route {
        Route::Landing | Route::Home | Route::Automations => false,
        Route::Draft(id) => s
            .composer_ext
            .pickers
            .selections
            .get(id)
            .is_none_or(|pick| pick.effort == Effort::Inherited),
        Route::Session { id, .. } => match s.composer_ext.pickers.selections.get(id) {
            Some(pick) => pick.effort == Effort::Inherited,
            None => s
                .session_untracked(id)
                .and_then(|info| info.model.as_deref())
                .is_none_or(|m| m.id.is_empty()),
        },
    }
}

fn hydrate_store(s: &mut App, store: Store) {
    match store {
        Store::BootPreviews => crate::restore::stash_background_boot_previews(s),
        Store::ModelPrefs => {
            s.composer_ext.pickers.prefs = load();
            s.composer_ext.pickers.clear_items_cache();
        }
        Store::ModelPresets => {
            s.composer_ext.pickers.presets_store = load_presets();
            s.composer_ext.pickers.clear_items_cache();
        }
        Store::Pins => crate::tabs::pins::restore(s),
        Store::NavSections => crate::shell::navigation::section_state::restore(s),
        Store::NavGroups => crate::shell::navigation::groups::restore(s),
        Store::NavSubagents => crate::shell::navigation::subagents::restore(s),
        Store::OpenIn => s.load_open_in(),
        Store::WrapPrefs => {
            if let Some(m) = crate::files::split::ready_module(s) { (m.reload_wrap_prefs)(s); }
        }
        Store::PanelSidebar => {
            *s.workspace_panes.panel_sidebar =
                crate::plugin_host::native::sidebar::PanelSidebar::load();
        }
        Store::PromptHistory => {
            let mut history = crate::prompt_history::PromptHistory::load(crate::attended());
            if history.needs_hydrate() {
                history.hydrate((*s.waker).clone());
            }
            *s.kernel.slots.get_mut(&crate::prompt_history::PROMPTS) = history;
        }
    }
}

fn load_or_defer(s: &mut App, store: Store, load_now: bool) {
    if load_now {
        hydrate_store(s, store);
    } else {
        defer(s, store);
    }
}

/// Restores every store needed for Frame 0 synchronously during [`App::load_live`] and defers
/// non-Frame-0 stores to post-Frame-0 `on_ready` (or first demand).
pub(crate) fn hydrate_or_defer_launch(
    s: &mut App,
    deferred: bool,
    is_settings: bool,
    boot_previews_deferred: bool,
) {
    if boot_previews_deferred {
        defer(s, Store::BootPreviews);
    }

    let attended = crate::attended();
    let eager_layout = !deferred || crate::arg("--tab-layout").is_some();
    // Both side-docked and bottom-docked Review/Files panels can paint on Frame 0
    // (`plugin_host/runtime/first_screen.rs`), so keep panel-rendered stores eager whenever
    // either pane is restored open.
    let any_panel_open = !is_settings && (s.side_open() || s.bottom_open());

    // Keep snoozed tabs eager: tiny JSON load that prevents early snooze overwrites and preserves
    // first-poll expired-tab restoration.
    crate::tabs::snooze::restore(s);

    // Model preferences: `model.presets` is never read on Frame 0; `model` (`prefs`) is only
    // needed on Frame 0 when the composer falls back to `prefs.recent` / `prefs.variant` or
    // Settings is open.
    load_or_defer(
        s,
        Store::ModelPrefs,
        !deferred || needs_model_prefs_for_frame0(s, is_settings),
    );
    load_or_defer(s, Store::ModelPresets, !deferred);

    // Side/bottom-panel and composer-auxiliary stores.
    load_or_defer(s, Store::OpenIn, !deferred || any_panel_open);
    if attended {
        load_or_defer(s, Store::WrapPrefs, !deferred || any_panel_open);
        load_or_defer(s, Store::PanelSidebar, !deferred || any_panel_open);
    }
    load_or_defer(s, Store::PromptHistory, !deferred);

    // Navigation stores: pins and groups show on Frame 0 in either layout.
    let need_nav_subagents =
        !is_settings && (eager_layout || crate::shell::navigation::subagents::enabled(s));
    // Section state loads before groups so group restore prunes orphaned group keys in it.
    load_or_defer(s, Store::Pins, !is_settings);
    load_or_defer(s, Store::NavSections, !is_settings);
    load_or_defer(s, Store::NavGroups, !is_settings);
    load_or_defer(s, Store::NavSubagents, need_nav_subagents);

}

/// Hydrates deferred `model` and `model.presets` stores on demand (e.g. when opening the Model
/// Picker before `on_ready`).
pub(crate) fn ensure_loaded(s: &mut App) {
    for store in [Store::ModelPrefs, Store::ModelPresets] {
        if take_due(s, store) {
            hydrate_store(s, store);
        }
    }
}

/// Hydrates deferred tab/sidebar layout stores on demand (e.g. when switching tab layout before
/// `on_ready`).
pub(crate) fn ensure_layout_stores(s: &mut App) {
    for store in Store::LAYOUT {
        if take_due(s, store) {
            hydrate_store(s, store);
        }
    }
}

/// Hydrates deferred prompt history on demand (e.g. if a prompt is recorded before `on_ready`).
pub(crate) fn ensure_prompt_history(s: &mut App) {
    if take_due(s, Store::PromptHistory) {
        hydrate_store(s, Store::PromptHistory);
    }
}

/// Hydrates every remaining deferred launch store in order (`BootPreviews` first while the boot
/// packet is still alive). Idempotent once all stores reach [`HydrationState::Loaded`].
pub(crate) fn hydrate_all(s: &mut App) {
    for store in Store::ALL {
        if take_due(s, store) {
            hydrate_store(s, store);
        }
    }
}
