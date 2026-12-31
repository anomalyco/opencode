//! Desktop host adapter for `opencode-feature-mcp-apps` (`features/mcp-apps`).
//!
//! Wires `McpAppsHost`, `McpAppsFeature`, the transient `"mcp-app"` side-panel provider, and
//! concrete `App` forwarding entry points over the decoupled feature crate. On `wasm32`, re-exports
//! the zero-sized no-op stubs without pulling in native dependencies.

mod adapter;
#[cfg(not(target_arch = "wasm32"))]
mod context;

pub use adapter::{MCP_APPS, McpAppsFeature, has_pending_work, on_ime, on_rest, panel_version};
#[cfg(not(target_arch = "wasm32"))]
pub use context::{append_context_to_prompt, context_chips, context_stamp};
#[cfg(target_arch = "wasm32")]
pub use adapter::{append_context_to_prompt, context_chips, context_stamp};
pub use opencode_feature_mcp_apps::PLUGIN;

#[cfg(not(target_arch = "wasm32"))]
pub use adapter::{
    active_visible_tab_ids, close_all, forget_session_on, group_height, height, is_empty,
    is_mcp_app_tab, on_engine_tab_closed, on_flag_disabled, panel_closed, panel_list,
    panel_registration, panel_render, panel_tab_on_active_server, render, render_group, stamp,
};
