//! The model list's Favorites and Recent, and each model's effort
//! (`session_view::pickers::prefs`), kept in Desktop's global `model` key
//! (`providers/models.tsx` `ModelState`). A run with no person at it (headless) reads them but
//! never writes them back, as it never writes tabs, drafts or settings; the harness standing in
//! for one (`--harness-writes`) saves them into its own root, as a window does.

pub use session_view::pickers::{ModelPrefs, ModelPresetsStore};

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
