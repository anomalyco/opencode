//! Experimental MCP Apps (`io.modelcontextprotocol/ui`) desktop host.
//!
//! Renders interactive views attached to completed MCP tool calls (and completed Code Mode
//! `execute` inner calls) inside isolated `ContextKind::Private` `browser-pane` tabs backed by a
//! static loopback wrapper page (`server`) with an opaque-origin sandboxed `srcdoc` iframe and a
//! JSON-RPC 2.0 bridge (`protocol`, `bridge`). Views can move to a native transient `"mcp-app"`
//! side-panel tab (`panel`) while staying live. On `wasm32`, `web` exposes zero-sized no-op stubs.

#[cfg(target_arch = "wasm32")]
mod web;

#[cfg(not(target_arch = "wasm32"))]
mod bridge;
#[cfg(not(target_arch = "wasm32"))]
pub mod host;
#[cfg(not(target_arch = "wasm32"))]
mod lifecycle;
#[cfg(not(target_arch = "wasm32"))]
mod machine;
#[cfg(not(target_arch = "wasm32"))]
mod panel;
#[cfg(not(target_arch = "wasm32"))]
mod poll;
#[cfg(not(target_arch = "wasm32"))]
mod protocol;
#[cfg(not(target_arch = "wasm32"))]
mod server;
#[cfg(not(target_arch = "wasm32"))]
mod state;
#[cfg(not(target_arch = "wasm32"))]
mod view;

mod adapter;

#[cfg(target_arch = "wasm32")]
pub use adapter::{MCP_APPS, McpAppsFeature, has_pending_work, on_ime, on_rest, panel_version};
#[cfg(target_arch = "wasm32")]
pub use web::{McpApps, PLUGIN};

#[cfg(not(target_arch = "wasm32"))]
pub use adapter::{
    MCP_APPS, McpAppsFeature, active_visible_tab_ids, close_all, forget_session_on,
    has_pending_work, height, is_empty, is_mcp_app_tab, on_engine_tab_closed, on_flag_disabled,
    on_ime, on_rest, panel_closed, panel_list, panel_registration, panel_render,
    panel_tab_on_active_server, panel_version, render, stamp,
};
#[cfg(not(target_arch = "wasm32"))]
pub use host::{CellStamp, EngineProgressKeys, McpAppsHost, QuietHostCells};
#[cfg(not(target_arch = "wasm32"))]
pub use panel::{PLUGIN, PanelTab};
#[cfg(not(target_arch = "wasm32"))]
pub use state::{McpApps, ViewKey};
