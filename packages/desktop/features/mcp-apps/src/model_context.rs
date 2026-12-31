//! Per-view `ui/update-model-context` storage, dismissal, and prompt formatting (SEP-1865).

use opencode_kit::servers::ServerKey;

use super::host::McpAppsHost;
pub use super::protocol::ModelContextUpdate;
use super::state::{McpApps, ViewKey, bump_session_rev};

/// Snapshot of an active MCP App view's latest `ui/update-model-context` entry for a session.
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveModelContext {
    pub view_key: ViewKey,
    pub server_name: String,
    pub update: ModelContextUpdate,
}

impl McpApps {
    fn update_model_context(&mut self, key: &ViewKey, context: Option<ModelContextUpdate>) -> bool {
        let Some(entry) = self.entries.get_mut(key) else {
            return false;
        };
        if entry.model_context == context {
            return false;
        }
        entry.model_context = context;
        self.bump_model_context_revision();
        true
    }

    pub(super) fn bump_model_context_revision(&mut self) {
        self.model_context_rev = self.model_context_rev.wrapping_add(1).max(1);
    }
}

/// Stores or clears a view's model context using SEP-1865 latest-wins semantics.
pub(super) fn set_model_context(
    host: &mut dyn McpAppsHost,
    key: &ViewKey,
    update: ModelContextUpdate,
) -> bool {
    let next_context = (!update.is_empty()).then_some(update);
    host.mcp_apps_mut().update_model_context(key, next_context)
}

/// Clears a view's active model context when the user dismisses its composer chip.
pub fn clear_model_context(host: &mut dyn McpAppsHost, key: &ViewKey) -> bool {
    let cleared = host.mcp_apps_mut().update_model_context(key, None);
    if cleared {
        bump_session_rev(host, &key.server, &key.session);
    }
    cleared
}

/// Returns all active model context entries/// Returns all active model context entries for `(server, session)` in deterministic tab order.
pub fn active_model_contexts(
    host: &dyn McpAppsHost,
    server: &ServerKey,
    session: &str,
) -> Vec<ActiveModelContext> {
    let Some(state) = host.try_mcp_apps_untracked() else {
        return Vec::new();
    };
    let mut contexts: Vec<ActiveModelContext> = state
        .entries
        .iter()
        .filter(|(key, _)| key.server == *server && key.session == session)
        .filter_map(|(key, entry)| {
            let update = entry.model_context.as_ref()?.clone();
            Some(ActiveModelContext {
                view_key: key.clone(),
                server_name: entry.call.server.clone(),
                update,
            })
        })
        .collect();
    contexts.sort_unstable_by(|left, right| left.view_key.tab_id.cmp(&right.view_key.tab_id));
    contexts
}

/// Returns whether `(server, session)` currently has at least one active MCP App model context.
pub fn has_active_model_contexts(
    host: &dyn McpAppsHost,
    server: &ServerKey,
    session: &str,
) -> bool {
    let Some(state) = host.try_mcp_apps_untracked() else {
        return false;
    };
    state.entries.iter().any(|(key, entry)| {
        key.server == *server && key.session == session && entry.model_context.is_some()
    })
}

/// Monotonic revision bumped whenever any view's `model_context` is set, cleared, or dropped.
pub fn model_context_version(host: &dyn McpAppsHost) -> u64 {
    host.try_mcp_apps_untracked()
        .map_or(0, |state| state.model_context_rev)
}

/// Formats all active MCP App model contexts for `(server, session)` for prompt attachment.
pub fn format_active_model_contexts_for_prompt(
    host: &dyn McpAppsHost,
    server: &ServerKey,
    session: &str,
) -> Option<String> {
    let contexts = active_model_contexts(host, server, session);
    if contexts.is_empty() {
        return None;
    }
    let formatted = contexts
        .iter()
        .map(|entry| entry.update.render_for_prompt(&entry.server_name))
        .collect::<Vec<_>>()
        .join("\n\n");
    Some(formatted)
}
