//! Desktop facade re-exporting `opencode_feature_plugin_dormancy::poll_state` alongside the
//! desktop-owned [`PLUGIN_POLL_STATE`] slot and [`poll_media`] helper.

#![forbid(unsafe_code)]

pub use opencode_feature_plugin_dormancy::poll_state::DormantReadiness;
pub(crate) use opencode_feature_plugin_dormancy::poll_state::{
    DormantWake, PluginPollSlot, PollSnap, check_quiescent, check_zero_vm_quiescent,
    is_plugins_quiescent, mark_dirty, plugin_quiescent_clean_due, settle,
};

pub(crate) use super::dormant::PLUGIN_POLL_STATE;
pub(super) use super::dormant::poll_media;
