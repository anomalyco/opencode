//! Desktop host adapter for `opencode-feature-automations` (`features/automations`).
//!
//! Lightweight constants (`CLOCK`, `DELETE_OVERLAY_ID`) and `format::pending_trigger_label` (used synchronously by the
//! permission approval dock) stay in `main.wasm`; the screen, dialogs, polling source, and `State`
//! slot sit behind `#[rune::split("automations")]` in [`split`].

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

mod adapter;
pub(crate) mod split;
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(super) mod story;

use rune::Tx;

use crate::App;

#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub(crate) use adapter::AUTOMATIONS;
pub use adapter::AutomationsFeature;
pub use opencode_feature_automations::{CLOCK, DELETE_OVERLAY_ID};
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
use opencode_feature_automations::{ask_delete, detail, edit, fold, parts, samples};

/// Split-aware Automations screen view facade.
pub mod view {
    use rune::El;
    use session_view::palette::Pal;

    use crate::App;

    /// Renders the Automations screen directly on native/unsplit web, or via a lazy view on split web.
    pub fn page(s: &App, p: &Pal, panel_sz: [f32; 2]) -> El {
        super::split::render_page(s, p, panel_sz)
    }
}

/// Trigger schedule formatter retained in `main.wasm` for synchronous permission approval docks.
pub mod format {
    pub use opencode_feature_automations::format::pending_trigger_label;
}

/// Split-aware Automations data-source hooks (no-ops until the split chunk initializes `AUTOMATIONS`).
pub mod source {
    use opencode_kit::servers::ServerKey;

    use crate::App;

    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    pub(super) use opencode_feature_automations::source::{entries, entry_key, seed_fixture};

    /// Drops cached automations and open dialogs for `server` when the Automations chunk is loaded.
    pub fn forget_server(s: &mut App, server: &ServerKey, permanent: bool) {
        super::split::forget_server(s, server, permanent);
    }

    /// Invalidates cached `/automation` command availability for `server` when the chunk is loaded.
    pub fn invalidate_commands(
        s: &mut App,
        server: &ServerKey,
        directory: Option<&str>,
        refresh_list: bool,
    ) {
        super::split::invalidate_commands(s, server, directory, refresh_list);
    }
}

/// Navigates to `/automations` (loading the split chunk on demand) or back to the prior tab / Home.
pub fn toggle(s: &mut App, tx: &mut Tx) {
    split::toggle(s, tx);
}

/// Opens `/automations` directly, loading the split chunk on demand on split web builds.
pub fn open(s: &mut App, tx: &mut Tx) {
    split::open(s, tx);
}

/// Opens `/automations` focused on automation `id`, preserving the selection across lazy chunk load.
pub fn open_by_id(s: &mut App, id: &str, tx: &mut Tx) {
    split::open_by_id(s, id, tx);
}

/// Returns `true` when the delete-automation confirmation modal is open.
pub fn delete_modal_open(s: &App) -> bool {
    split::delete_modal_open(s)
}

/// Returns `true` when the edit-automation modal is open.
pub fn edit_modal_open(s: &App) -> bool {
    split::edit_modal_open(s)
}
