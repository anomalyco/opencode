//! The scroll containers whose content overflowed when the app last ran, so a launch gives each
//! its scroll bar's gutter in the first frame. A container learns whether it overflows from its
//! first layout (`opencode_ui::scroller`), and takes the gutter the frame after: in the Inbox
//! layout every row of the sidebar's list narrowed by 8 pt in the launch's second frame, the one
//! the server's answer usually draws.
//!
//! Kept in the app's saved state (the boot record) with the saved session list (`saved_list`).

#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Mutex, PoisonError};

use opencode_kit::json::lenient::{LenientString, seq_visitor, strict_drain_seq};
use serde_json::json;

use crate::App;

/// Desktop's global storage name: what every window shares, all of it in the boot record.
const GLOBAL: &str = "opencode.global.dat";
const KEY: &str = "rune.launch.gutters";
/// More containers than a window shows at once; one keyed by a session (a timeline's own) is
/// left out, so the list doesn't grow with the sessions opened.
const MOST: usize = 32;

/// Pure-`Send` pre-decoded `rune.launch.gutters` keys staged by `PrewarmedWindowBoot`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct PrewarmedGutters(Vec<String>);

#[cfg(not(target_arch = "wasm32"))]
static PREWARMED_GUTTERS: Mutex<Option<PrewarmedGutters>> = Mutex::new(None);

/// Pure-`Send` decode of `rune.launch.gutters` ahead of `App::new_window` with zero global or
/// thread-local scroller side effects until [`restore`] runs on the UI thread.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn prewarm() -> Option<PrewarmedGutters> {
    decode_gutters().map(PrewarmedGutters)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn stage_prewarmed(gutters: PrewarmedGutters) {
    let mut guard = PREWARMED_GUTTERS.lock().unwrap_or_else(PoisonError::into_inner);
    *guard = Some(gutters);
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn clear_prewarmed() {
    let mut guard = PREWARMED_GUTTERS.lock().unwrap_or_else(PoisonError::into_inner);
    *guard = None;
}

#[cfg(not(target_arch = "wasm32"))]
fn take_prewarmed() -> Option<Vec<String>> {
    let mut guard = PREWARMED_GUTTERS.lock().unwrap_or_else(PoisonError::into_inner);
    guard.take().map(|p| p.0)
}

fn decode_gutters() -> Option<Vec<String>> {
    let raw = crate::storage::text(GLOBAL, KEY)?;
    let SavedGutters(keys) = serde_json::from_str::<SavedGutters>(&raw).ok()?;
    Some(keys)
}

/// Streams up to [`MOST`] string keys from the persisted `rune.launch.gutters` JSON array
/// without building an intermediate `serde_json::Value` DOM, draining any remaining entries.
struct SavedGutters(Vec<String>);

seq_visitor!('de, SavedGutters, SavedGutters(Vec::new()), |seq| {
    let mut keys = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(MOST));
    while keys.len() < MOST {
        let Some(LenientString(key)) = seq.next_element::<LenientString>()? else {
            return Ok(SavedGutters(keys));
        };
        if let Some(key) = key {
            keys.push(key);
        }
    }
    strict_drain_seq(seq)?;
    Ok(SavedGutters(keys))
});

/// Before the first frame: the containers that overflowed start with their gutter.
pub(crate) fn restore(s: &App) {
    if !s.persists() {
        #[cfg(not(target_arch = "wasm32"))]
        clear_prewarmed();
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    let keys = take_prewarmed().or_else(decode_gutters);
    #[cfg(target_arch = "wasm32")]
    let keys = decode_gutters();
    let Some(keys) = keys else { return };
    if !keys.is_empty() {
        session_view::scroller::expect_overflow(keys);
    }
}

/// Keeps which containers overflow now, for the next launch.
pub(crate) fn save(s: &App) {
    if !s.persists() {
        return;
    }
    let keys: Vec<String> = session_view::scroller::overflowing_keys().into_iter().filter(|key| !key.contains("ses_")).take(MOST).collect();
    // An unchanged list writes nothing (`storage::set`).
    crate::storage::set_json(GLOBAL, KEY, &json!(keys));
}

/// Evicts the consumed `rune.launch.gutters` boot row from storage RAM once post-boot reads
/// complete, keeping its persisted SQLite/`localStorage` copy intact for the next launch.
pub(crate) fn evict() {
    crate::storage::with_storage(|st| {
        let _ = st.evict_cold_state(GLOBAL, KEY);
    });
}
