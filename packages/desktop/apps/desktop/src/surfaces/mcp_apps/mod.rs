//! Desktop host adapter for `opencode-feature-mcp-apps` (`features/mcp-apps`).
//!
//! Wires `McpAppsHost`, `McpAppsFeature`, the transient `"mcp-app"` side-panel provider, and
//! concrete `App` forwarding entry points over the decoupled feature crate. On `wasm32`, re-exports
//! the zero-sized no-op stubs without pulling in native dependencies.

mod adapter;

pub use adapter::{
    MCP_APPS, McpAppsFeature, asking_message, context_stamp, composer_chips, focus_message_dock, message_dock, message_docked,
    has_pending_work, on_ime, on_rest, panel_version, restore_for_prompt, take_for_prompt,
};
pub use opencode_feature_mcp_apps::PLUGIN;

#[cfg(all(not(target_arch = "wasm32"), feature = "perf-monitor"))]
pub use adapter::MCP_APP_CHAT;
#[cfg(not(target_arch = "wasm32"))]
pub use adapter::{
    active_visible_tab_ids, close_all, forget_session_on, group_height, height,
    is_empty,
    is_mcp_app_tab, on_engine_tab_closed, on_flag_disabled, panel_closed, panel_list,
    panel_registration, panel_render, panel_tab_on_active_server, render, render_group, stamp,
};
