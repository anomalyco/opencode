//! The `rune` client MCP tools (`tools.rune.*` in Code Mode): the plugins' own. The browser
//! plugin brings `browser_*`, the file plugin `open_file`, the terminal plugin `open_terminal`
//! and the review plugin `open_diff` (`plugin_host::mcp_tools`).

use std::sync::{Arc, OnceLock};

use opencode_kit::client_mcp::{McpCall, McpResult, McpTool};
use rune::Tx;

use super::RuneMcpHost;

/// Process-wide plugin MCP tool catalog callbacks registered once at startup by the host binary.
#[derive(Clone, Copy)]
pub struct ToolsProvider {
    pub catalog: fn() -> Arc<[McpTool]>,
    pub generation: fn() -> u64,
}

fn empty_catalog() -> Arc<[McpTool]> {
    static EMPTY: OnceLock<Arc<[McpTool]>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::<[McpTool]>::from([])))
}

fn zero_generation() -> u64 {
    0
}

const DEFAULT_PROVIDER: ToolsProvider = ToolsProvider {
    catalog: empty_catalog,
    generation: zero_generation,
};

static PROVIDER: OnceLock<ToolsProvider> = OnceLock::new();

/// Registers the host's process-wide MCP tool catalog and generation counter.
/// Call once at startup before any [`super::RuneMcpHub`] connections open.
pub fn configure(provider: ToolsProvider) {
    PROVIDER.set(provider).ok();
}

pub fn catalog() -> Arc<[McpTool]> {
    (PROVIDER.get().map_or(DEFAULT_PROVIDER, |p| *p).catalog)()
}

pub fn generation() -> u64 {
    (PROVIDER.get().map_or(DEFAULT_PROVIDER, |p| *p).generation)()
}

/// Cache key pairing whether a host [`ToolsProvider`] is configured with its generation counter,
/// so `DEFAULT_PROVIDER`'s generation `0` never collides with a host provider configured after
/// the first reconcile.
pub(super) fn catalog_key() -> (bool, u64) {
    match PROVIDER.get() {
        Some(p) => (true, (p.generation)()),
        None => (false, (DEFAULT_PROVIDER.generation)()),
    }
}

/// Lazily loads `catalog()` and its remote-filtered variant at most once per reconcile, avoiding
/// both allocations on no-op reconciles and sharing `Arc<[McpTool]>` across connections.
#[derive(Default)]
pub(super) struct LazyCatalog {
    all: Option<Arc<[McpTool]>>,
    filtered: Option<Arc<[McpTool]>>,
}

impl LazyCatalog {
    pub(super) fn get(&mut self, suppress_local_only: bool) -> Arc<[McpTool]> {
        let all = self.all.get_or_insert_with(catalog);
        if suppress_local_only {
            Arc::clone(self.filtered.get_or_insert_with(|| {
                all.iter()
                    .filter(|t| !super::is_local_only_tool(&t.name))
                    .cloned()
                    .collect::<Vec<_>>()
                    .into()
            }))
        } else {
            Arc::clone(all)
        }
    }
}

/// Routes `call` to the host or plugin whose tool it names, in this window.
pub(super) fn execute(host: &mut dyn RuneMcpHost, sid: &str, call: McpCall, tx: &mut Tx) {
    let name = call.name.clone();
    let caller = call.session_id.as_deref().filter(|s| !s.is_empty()).unwrap_or(sid);
    if super::is_browser_tool(&name)
        && let Some(reason) = host.browser_mcp_refusal(caller)
    {
        call.respond(McpResult::error(reason));
        return;
    }
    if super::is_host_control_tool(&name)
        && let Some(reason) = host.host_control_mcp_refusal()
    {
        call.respond(McpResult::error(reason));
        return;
    }
    if let Some(call) = host.dispatch_mcp_call(sid, call, tx) {
        call.respond(McpResult::error(format!("Unknown tool: {name}")));
    }
}
