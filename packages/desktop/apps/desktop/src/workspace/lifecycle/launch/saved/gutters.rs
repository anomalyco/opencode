//! The scroll containers whose content overflowed when the app last ran, so a launch gives each
//! its scroll bar's gutter in the first frame. A container learns whether it overflows from its
//! first layout (`opencode_ui::scroller`), and takes the gutter the frame after: in the Inbox
//! layout every row of the sidebar's list narrowed by 8 pt in the launch's second frame, the one
//! the server's answer usually draws.
//!
//! Kept in the app's saved state (the boot record) with the saved session list (`saved_list`).

use opencode_kit::json::lenient::{LenientString, lenient_arms, seq_visitor};
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::json;

use crate::App;

/// Desktop's global storage name: what every window shares, all of it in the boot record.
const GLOBAL: &str = "opencode.global.dat";
const KEY: &str = "rune.launch.gutters";
/// More containers than a window shows at once; one keyed by a session (a timeline's own) is
/// left out, so the list doesn't grow with the sessions opened.
const MOST: usize = 32;

/// Zero-allocation strict JSON drain: uses `deserialize_any` so trailing elements reject lone
/// surrogates and out-of-range numbers (`1e999`) identically to `serde_json::Value`.
struct StrictIgnored;

impl<'de> Deserialize<'de> for StrictIgnored {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(StrictIgnored, StrictIgnored);
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<StrictIgnored>()?.is_some() {}
                Ok(StrictIgnored)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<StrictIgnored, StrictIgnored>()?.is_some() {}
                Ok(StrictIgnored)
            }
        }
        d.deserialize_any(V)
    }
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
    while seq.next_element::<StrictIgnored>()?.is_some() {}
    Ok(SavedGutters(keys))
});

/// Before the first frame: the containers that overflowed start with their gutter.
pub(crate) fn restore(s: &App) {
    if !s.persists() {
        return;
    }
    let Some(raw) = crate::storage::text(GLOBAL, KEY) else { return };
    let Ok(SavedGutters(keys)) = serde_json::from_str(&raw) else { return };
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
