//! Zero-sized `wasm32` no-op stubs: MCP Apps run on native desktop only.

use opencode_kernel::{Feature, KernelBuilder, Slot};

use crate::App;

#[derive(Default)]
pub struct McpApps;

pub static MCP_APPS: Slot<McpApps> = Slot::new();

pub struct McpAppsFeature;

impl Feature<App> for McpAppsFeature {
    fn id(&self) -> &'static str {
        "feature.mcp_apps"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&MCP_APPS);
    }
}

pub const PLUGIN: &str = "mcp-app";

pub fn has_pending_work(_app: &App) -> bool {
    false
}

pub fn panel_version(_app: &App) -> u64 {
    0
}

pub fn on_rest(_app: &mut App) {}

pub fn on_ime(_app: &mut App, _ime: &rune::Ime) -> bool {
    false
}