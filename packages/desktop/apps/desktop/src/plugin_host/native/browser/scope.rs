//! Per-session `BrowserTab` ownership enforcement for the plugin `Browser` service and
//! `BrowserTab` methods (`notes/review-browser-policy.md` §4, `notes/for-dax.md` §0).
//!
//! - Inside any MCP tool coroutine (`current_tool_scope` reports `Some(caller)`), every read,
//!   mutation, lookup (`Browser:Get`/`Tabs`/`Active`/`Selected`), URL normalization, and tab open
//!   is confined strictly to `caller`.
//! - Outside MCP tool coroutines, third-party plugins (`!is_builtin_browser`) are confined to the
//!   tabs of the side panel on the page and blocked whenever an in-flight MCP tool belongs to
//!   another session (preventing `task.spawn` escapes).
//! - The built-in `browser` plugin's UI outside tool coroutines may read background tabs (for
//!   `Browser.Changed` epochs/history) and mutate tabs of the side panel on the page.
//! - The side panel on the page is the routed session's family's (`App::panel_shows`): a subagent
//!   draws on its root's strip, so the person acts there on the root's tabs and its subagents'.

use opencode_plugin_runtime::js::HostCtx;

use super::super::super::commands::{
    CallerTarget, ToolScope, current_tool_scope_snapshot, in_flight_caller_target,
};
use super::super::vmx_of;
use crate::App;

#[derive(Clone, Debug)]
pub(super) struct TabScope {
    pub is_builtin_browser: bool,
    pub builtin_ui: bool,
    pub plugin_id: Option<Box<str>>,
    pub tool_sid: Option<Option<String>>,
    pub in_flight: Vec<ToolScope>,
    pub tool_caller: Option<Option<String>>,
}

impl TabScope {
    pub(super) fn capture(ctx: &HostCtx<'_>) -> Self {
        let (is_builtin_browser, plugin_id) = vmx_of(ctx)
            .map(|vmx| {
                let is_builtin = vmx.half.is_builtin("browser");
                (is_builtin, (!is_builtin).then(|| Box::<str>::from(&*vmx.half.id)))
            })
            .unwrap_or_default();
        let snap = current_tool_scope_snapshot(ctx);
        let builtin_ui = builtin_ui_allowed(
            is_builtin_browser,
            snap.target.is_some(),
            snap.in_flight.is_empty(),
            super::devtools::in_builtin_ui_context,
        );
        Self {
            is_builtin_browser,
            builtin_ui,
            plugin_id,
            tool_sid: snap.target,
            in_flight: snap.in_flight,
            tool_caller: snap.caller,
        }
    }

    /// Returns the controlling driver when this caller is an MCP tool (`Agent`) or a third-party
    /// plugin (`Plugin(display_name)`), or `None` for the bundled built-in browser chrome UI.
    pub(super) fn driver(&self, app: &App) -> Option<browser_pane::TabDriver> {
        if self.tool_sid.is_some() {
            return Some(browser_pane::TabDriver::Agent);
        }
        if !self.is_builtin_browser {
            let plugin_id = self.plugin_id.as_deref().unwrap_or("");
            let name = app
                .plugins
                .list
                .iter()
                .find(|p| &*p.half.id == plugin_id)
                .map(|p| p.manifest.name.as_str())
                .filter(|n| !n.trim().is_empty())
                .unwrap_or(plugin_id);
            return Some(browser_pane::TabDriver::plugin(name));
        }
        None
    }

    /// Marks `tab_id` controlled when driven by an MCP tool or third-party plugin.
    pub(super) fn mark_tab_driven(&self, app: &mut App, tab_id: u64) {
        if let Some(driver) = self.driver(app) {
            app.workspace_panes.browser.host.set_tab_driver(tab_id, driver);
        }
    }

    pub(super) fn marks_tab_driven(what: &str) -> bool {
        !matches!(
            what,
            "BrowserTab:Close"
                | "BrowserTab:Show"
                | "BrowserTab:SetZoom"
                | "BrowserTab:Find"
                | "BrowserTab:StopFinding"
                | "BrowserTab:Focus"
                | "BrowserTab:SetViewport"
        )
    }

    /// Whether this caller is the bundled `browser` plugin's own UI (a render it owns or
    /// host-invoked UI work) outside any MCP tool coroutine, captured when the scope was taken.
    /// Deferred work started from UI keeps this status; an MCP tool call in flight does not turn a
    /// concurrent UI callback into part of that tool.
    pub(super) fn is_builtin_ui(&self) -> bool {
        self.builtin_ui
    }

    /// Whether this caller is an active or in-flight built-in `browser` MCP tool call (including
    /// after its first `await`, when `tool_sid` clears while `in_flight` stays populated), rather
    /// than the plugin's own UI callback.
    pub(super) fn is_builtin_mcp(&self) -> bool {
        self.is_builtin_browser && !self.builtin_ui
    }

    /// Central enforcement for plugin access to `Browser.*` / `BrowserTab.*`:
    /// - Built-in `browser` plugin UI callbacks outside MCP tool calls (`!self.is_builtin_mcp()`)
    ///   are permitted so the browser pane chrome stays functional.
    /// - Every third-party plugin (`!self.is_builtin_browser`) — regardless of whether invoked
    ///   inside an MCP tool, via `task.delay`/`task.defer`/event handler, via another plugin's
    ///   `Contracts`, or outside MCP — AND every built-in MCP tool call is unconditionally gated
    ///   on remote-server refusal and `experimental.browser` suppression.
    pub(super) fn check_local_mcp_allowed(&self, app: &App) -> Result<(), String> {
        if self.is_builtin_ui() {
            return Ok(());
        }
        let server_key = crate::servers::runtime::active(app);
        let same_machine = server_key.is_sidecar()
            && match &*app.source {
                crate::Source::Live { server, .. } => server.is_local(),
                crate::Source::Fixture => true,
            };
        if !same_machine {
            return Err(crate::rune_mcp::REMOTE_BROWSER_MCP_ERROR.to_owned());
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let suppressed = match &self.tool_caller {
                Some(caller_opt) => crate::surfaces::browser::rpc::is_mcp_browser_suppressed(
                    app,
                    server_key,
                    caller_opt.as_deref(),
                ),
                // Built-in browser MCP handlers drop `state.active` on first `await` while
                // retaining `state.in_flight`; check in-flight callers (failing closed on `None`)
                // instead of the active parent session. Suppressed parent MCP calls are already
                // rejected at `rune_mcp.rs:328` before `mcp_call`.
                None if self.is_builtin_browser => self.in_flight.iter().any(|e| {
                    crate::surfaces::browser::rpc::is_mcp_browser_suppressed(
                        app,
                        server_key,
                        e.caller.as_deref(),
                    )
                }),
                None => {
                    crate::surfaces::browser::rpc::is_mcp_browser_suppressed(
                        app,
                        server_key,
                        app.active_session_id(),
                    ) || self.in_flight.iter().filter_map(|e| e.caller.as_deref()).any(|sid| {
                        crate::surfaces::browser::rpc::is_mcp_browser_suppressed(
                            app,
                            server_key,
                            Some(sid),
                        )
                    })
                }
            };
            if suppressed {
                return Err(crate::rune_mcp::RPC_ATTACHED_BROWSER_MCP_ERROR.to_owned());
            }
        }
        Ok(())
    }

    /// Whether the caller may access tab `id` (`mutate = true` for actions/CDP/cookies/viewport/
    /// downloads/navigation/close; `false` for passive metadata reads).
    pub(super) fn check_tab(&self, app: &App, id: u64, mutate: bool) -> Result<(), String> {
        if super::super::embeds::is_embed_tab(app, id) {
            return Err(tab_refusal(id, "is not accessible via the Browser service."));
        }
        if !mutate && self.is_builtin_ui() {
            return Ok(());
        }
        self.check_local_mcp_allowed(app)?;
        // Third-party plugins may NEVER script, navigate, or attach DevTools to preview/artifact tabs
        // (`notes/review-rd281.md` PR 2 Blocker #1).
        if mutate
            && !self.is_builtin_browser
            && app.workspace_panes.browser.host.tab(id).is_some_and(|t| t.preview.is_some())
        {
            return Err("Third-party plugins cannot control or attach DevTools to preview tabs.".into());
        }
        let Some((owner_srv, owner)) = app.browser_tab_owner(id) else {
            if self.is_builtin_ui() {
                return Ok(());
            }
            return Err(tab_refusal(id, "does not belong to an open session."));
        };
        let active_srv = crate::servers::runtime::active(app);
        let allowed = match &self.tool_sid {
            Some(target) => {
                owner_srv == active_srv
                    && (target.as_deref() == Some(owner)
                        || self.tool_caller.as_ref().and_then(Option::as_deref) == Some(owner))
            }
            None => {
                if !mutate && self.is_builtin_browser {
                    true
                } else {
                    app.browser_panel_shows(owner_srv, owner)
                        && (self.is_builtin_browser
                            || self.resolve_in_flight(owner).is_some_and(|target| {
                                (target == owner || app.browser_panel_shows(owner_srv, target))
                                    && self.in_flight.iter().all(|entry| {
                                        entry.target.as_deref() == Some(target)
                                            && (target == owner
                                                || entry.caller.as_deref() == Some(owner))
                                    })
                            }))
                }
            }
        };
        if !allowed {
            return Err(tab_refusal(id, "belongs to another session."));
        }
        Ok(())
    }

    /// Maps `sid` to its unique live in-flight routed target when it matches an in-flight caller;
    /// returns `Some(sid)` when unmatched and `None` when matching entries lack a target or disagree.
    pub(super) fn resolve_in_flight<'a>(&'a self, sid: &'a str) -> Option<&'a str> {
        match in_flight_caller_target(&self.in_flight, sid) {
            CallerTarget::Unique(target) => Some(target),
            CallerTarget::NoMatch => Some(sid),
            CallerTarget::Conflict => None,
        }
    }

    /// Resolves which session ID a caller may target for `Browser:Tabs`, `Active`, `Selected`,
    /// `NormalizeUrl`, `OpenAsync`, or `BrowserTab:Show`. Returns `None` when a
    /// scoped caller tries to cross into another session or an in-flight caller is ambiguous.
    pub(super) fn target_session(&self, app: &App, requested: Option<&str>) -> Option<String> {
        if self.check_local_mcp_allowed(app).is_err() {
            return None;
        }
        match &self.tool_sid {
            Some(Some(target)) => {
                let caller = self.tool_caller.as_ref().and_then(Option::as_deref);
                match requested {
                    None => Some(target.clone()),
                    Some(req) if req == target.as_str() || Some(req) == caller => Some(target.clone()),
                    Some(_) => None,
                }
            }
            Some(None) => None,
            None if self.is_builtin_browser => match requested {
                Some(req) if self.is_builtin_ui() => Some(req.to_owned()),
                Some(req) => self.resolve_in_flight(req).map(str::to_owned),
                None => app.active_session_id().map(str::to_owned),
            },
            None => {
                let active = app.active_session_id()?;
                let effective = match requested {
                    Some(req) => Some(self.resolve_in_flight(req)?),
                    None => None,
                };
                if effective.is_some_and(|req| req != active) {
                    return None;
                }
                if !self.in_flight.iter().all(|entry| entry.target.as_deref() == Some(active)) {
                    return None;
                }
                Some(active.to_owned())
            }
        }
    }
}

/// Pure rule for `Browser`'s chrome-only APIs: only the bundled `browser` plugin, never inside an
/// active MCP tool call, and only while no MCP tool is in flight or while running its own UI.
pub(super) fn builtin_ui_allowed(
    is_builtin_browser: bool,
    tool_sid_active: bool,
    in_flight_empty: bool,
    ui_context: impl FnOnce() -> bool,
) -> bool {
    is_builtin_browser && !tool_sid_active && (in_flight_empty || ui_context())
}

/// `Browser tab {id} {why}`: the refusal text, formatted only off the allowed hot path.
#[cold]
#[inline(never)]
fn tab_refusal(id: u64, why: &str) -> String {
    format!("Browser tab {id} {why}")
}

/// Whether a third-party plugin may hear passive signals (`Browser.Changed` / `Browser.Picked`)
/// about `tab_id`: strictly limited to non-isolated tabs of the side panel on the page.
pub(super) fn tab_visible_to_third_party(app: &App, tab_id: u64) -> bool {
    app.browser_tab_owner(tab_id).is_some_and(|(srv, owner)| app.browser_panel_shows(srv, owner))
        && app.workspace_panes.browser.host.tab(tab_id).is_some_and(|t| !t.context.is_isolated())
}
