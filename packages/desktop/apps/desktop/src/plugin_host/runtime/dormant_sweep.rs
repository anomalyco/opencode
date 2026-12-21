//! Desktop facade re-exporting `opencode_feature_plugin_dormancy::dormant_sweep`.

#![forbid(unsafe_code)]

pub(super) use opencode_feature_plugin_dormancy::dormant_sweep::{
    note_in_use, poll_active_sleep, record_matches_active_settings_page,
    route_on_non_ready_server_cover, sleep_recorded, sleep_unused, wake_settings,
};
