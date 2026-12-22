//! Desktop facade re-exporting `opencode_feature_plugin_dormancy::dormant_sweep`.
//!
//! Under `all(target_arch = "wasm32", rune_wasm_split)`, calls dispatch through
//! `super::dormant::split` so `app_bg.wasm` holds zero direct references to
//! `opencode_feature_plugin_dormancy::dormant_sweep`.

#![forbid(unsafe_code)]

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(super) use opencode_feature_plugin_dormancy::dormant_sweep::{
    note_in_use, poll_active_sleep, record_matches_active_settings_page,
    route_on_non_ready_server_cover, sleep_recorded, sleep_unused, wake_settings,
};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use super::dormant::split::{
    note_in_use, poll_active_sleep, record_matches_active_settings_page,
    route_on_non_ready_server_cover, sleep_recorded, sleep_unused, wake_settings,
};
