//! The model list's Favorites and Recent, each model's effort (`opencode_pickers::prefs`),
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

use std::sync::atomic::{AtomicU64, Ordering};

use opencode_kernel::Slot;
pub use opencode_pickers::{ModelPrefs, ModelPresetsStore};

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

/// Process-wide write generations for `opencode.global.dat`'s `model` and `model.presets` keys so
/// sibling windows reload changes instead of keeping or saving stale in-memory copies.
static MODEL_REV: AtomicU64 = AtomicU64::new(0);
static PRESETS_REV: AtomicU64 = AtomicU64::new(0);

fn write(body: String) {
    crate::storage::set(GLOBAL, "model", body);
    MODEL_REV.fetch_add(1, Ordering::Release);
}

fn write_presets(body: String) {
    crate::storage::set(GLOBAL, "model.presets", body);
    PRESETS_REV.fetch_add(1, Ordering::Release);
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
/// - `Pins` runs before `Sections` (`tabs::sections::restore` queries `tabs::pins::holds`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Store {
    BootPreviews = 0,
    ModelPrefs = 1,
    ModelPresets = 2,
    Pins = 3,
    Sections = 4,
    NavSubagents = 5,
    OpenIn = 6,
    WrapPrefs = 7,
    PanelSidebar = 8,
    PromptHistory = 9,
}

impl Store {
    const ALL: [Store; 10] = [
        Self::BootPreviews,
        Self::ModelPrefs,
        Self::ModelPresets,
        Self::Pins,
        Self::Sections,
        Self::NavSubagents,
        Self::OpenIn,
        Self::WrapPrefs,
        Self::PanelSidebar,
        Self::PromptHistory,
    ];

    const LAYOUT: [Store; 3] = [Self::Pins, Self::Sections, Self::NavSubagents];
}

struct LaunchHydration {
    states: [HydrationState; Store::ALL.len()],
    model_rev: u64,
    presets_rev: u64,
}

impl Default for LaunchHydration {
    fn default() -> Self {
        Self {
            states: [HydrationState::Loaded; Store::ALL.len()],
            model_rev: 0,
            presets_rev: 0,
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
        Route::Home | Route::Automations => false,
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
            let rev = MODEL_REV.load(Ordering::Acquire);
            s.composer_ext.pickers.prefs = load();
            s.composer_ext.pickers.clear_items_cache();
            s.kernel
                .slots
                .get_or_default_mut_untracked(&LAUNCH_HYDRATION)
                .model_rev = rev;
        }
        Store::ModelPresets => {
            let rev = PRESETS_REV.load(Ordering::Acquire);
            s.composer_ext.pickers.presets_store = load_presets();
            s.composer_ext.pickers.clear_items_cache();
            s.kernel
                .slots
                .get_or_default_mut_untracked(&LAUNCH_HYDRATION)
                .presets_rev = rev;
        }
        Store::Pins => crate::tabs::pins::restore(s),
        Store::Sections => crate::tabs::sections::restore(s),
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

    // Navigation stores: pins and side-tab sections show on Frame 0.
    let need_nav_subagents =
        !is_settings && (eager_layout || crate::shell::navigation::subagents::enabled(s));
    load_or_defer(s, Store::Pins, !is_settings);
    load_or_defer(s, Store::Sections, !is_settings);
    load_or_defer(s, Store::NavSubagents, need_nav_subagents);

}

/// Hydrates deferred `model` and `model.presets` stores on demand (e.g. when opening the Model
/// Picker before `on_ready`) and reloads them if another window wrote a newer copy.
pub(crate) fn ensure_loaded(s: &mut App) {
    for store in [Store::ModelPrefs, Store::ModelPresets] {
        if take_due(s, store) {
            hydrate_store(s, store);
        }
    }
    let _ = reload_if_stale(s);
}

/// Reloads already-hydrated `model` and `model.presets` stores when another window in this process
/// wrote a newer revision. Returns `true` when either store was refreshed.
pub(crate) fn reload_if_stale(s: &mut App) -> bool {
    if !s.persists() {
        return false;
    }
    let model_rev = MODEL_REV.load(Ordering::Acquire);
    let presets_rev = PRESETS_REV.load(Ordering::Acquire);
    let (need_model, need_presets) = match s.kernel.slots.try_untracked(&LAUNCH_HYDRATION) {
        Some(slot) => (
            slot.states[Store::ModelPrefs as usize] == HydrationState::Loaded
                && slot.model_rev != model_rev,
            slot.states[Store::ModelPresets as usize] == HydrationState::Loaded
                && slot.presets_rev != presets_rev,
        ),
        None => (model_rev != 0, presets_rev != 0),
    };
    if need_model {
        hydrate_store(s, Store::ModelPrefs);
    }
    if need_presets {
        hydrate_store(s, Store::ModelPresets);
    }
    need_model || need_presets
}

/// Marks `s` current after writing `model` and pushes a reload to every other open window.
pub(crate) fn notify_changed(s: &mut App) {
    s.kernel
        .slots
        .get_or_default_mut_untracked(&LAUNCH_HYDRATION)
        .model_rev = MODEL_REV.load(Ordering::Acquire);
    if !s.window.id.is_empty() {
        crate::windows::sync_model_prefs(&s.window.id);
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
