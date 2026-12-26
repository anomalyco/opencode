//! Zero-sized `wasm32` no-op stubs: MCP Apps run on native desktop only.

/// Zero-sized `wasm32` placeholder for the MCP Apps state slot.
#[derive(Default)]
pub struct McpApps;

/// Panel namespace for moved MCP App tabs (`mcp-app:<tab_id>`).
pub const PLUGIN: &str = "mcp-app";

pub fn has_pending_work() -> bool {
    false
}

pub fn panel_version() -> u64 {
    0
}

pub fn on_rest() {}

pub fn on_ime() -> bool {
    false
}
