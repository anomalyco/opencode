//! Panel provider dispatch combining Psychoscript plugin panels with native Rust panel providers
//! (`"mcp-app"` and the pre-boot `"browser"` fallback on desktop).

use opencode_feature_panels::{
    ClosedTabInfo, PanelLauncherDesc, PanelRegistration, PanelSessionCtx, PanelTabDesc,
    PanelViewCtx, SessionPane,
};
use rune::{El, Tx};
use session_view::palette::Pal;

use crate::App;

pub(super) fn providers(app: &App) -> Vec<PanelRegistration> {
    #[allow(unused_mut)]
    let mut out = crate::plugin_host::panels::providers(app);
    #[cfg(not(target_arch = "wasm32"))]
    {
        if app.browser_panel_fallback_active()
            && !out.iter().any(|r| r.plugin == crate::surfaces::browser::PLUGIN)
        {
            out.push(PanelRegistration::new(
                crate::surfaces::browser::PLUGIN,
                40,
                SessionPane::Side,
                false,
            ));
        }
        out.push(crate::surfaces::mcp_apps::panel_registration());
    }
    out
}

pub(super) fn list(app: &App, ctx: &PanelSessionCtx<'_>) -> Vec<PanelTabDesc> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if ctx.plugin == crate::surfaces::mcp_apps::PLUGIN {
            return crate::surfaces::mcp_apps::panel_list(app, ctx);
        }
        if ctx.plugin == crate::surfaces::browser::PLUGIN && app.browser_panel_fallback_active() {
            return app.browser_fallback_panel_list(ctx);
        }
    }
    crate::plugin_host::panels::list(app, ctx)
}

pub(super) fn render(app: &App, p: &Pal, ctx: &PanelViewCtx<'_>) -> El {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if ctx.plugin == crate::surfaces::mcp_apps::PLUGIN {
            return crate::surfaces::mcp_apps::panel_render(app, p, ctx);
        }
        if ctx.plugin == crate::surfaces::browser::PLUGIN && app.browser_panel_fallback_active() {
            return app.browser_fallback_panel_render(p, ctx);
        }
    }
    crate::plugin_host::panels::render(app, p, ctx)
}

pub(super) fn wide(app: &App, plugin: &str) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if plugin == crate::surfaces::mcp_apps::PLUGIN {
            return true;
        }
        if plugin == crate::surfaces::browser::PLUGIN && app.browser_panel_fallback_active() {
            return false;
        }
    }
    crate::plugin_host::panels::wide(app, plugin)
}

pub(super) fn launchers(app: &App, ctx: &PanelSessionCtx<'_>) -> Vec<PanelLauncherDesc> {
    #[cfg(not(target_arch = "wasm32"))]
    if ctx.plugin == crate::surfaces::mcp_apps::PLUGIN {
        return Vec::new();
    }
    crate::plugin_host::panels::launchers(app, ctx)
}

pub(super) fn closed(app: &mut App, plugin: &str, session: &str, tab: &str, tx: &mut Tx) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if plugin == crate::surfaces::mcp_apps::PLUGIN {
            crate::surfaces::mcp_apps::panel_closed(app, session, tab, tx);
            return;
        }
        if plugin == crate::surfaces::browser::PLUGIN && app.browser_panel_fallback_active() {
            if crate::plugin_host::ensure_plugin_running(app, crate::surfaces::browser::PLUGIN) {
                crate::plugin_host::panels::closed(app, plugin, session, tab, tx);
            } else if let Ok(id) = tab.parse::<u64>() {
                app.forget_browser_tab(id);
            }
            return;
        }
    }
    crate::plugin_host::panels::closed(app, plugin, session, tab, tx);
}

pub(super) fn closed_info(app: &App, plugin: &str, session: &str, tab: &PanelTabDesc) -> ClosedTabInfo {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if plugin == crate::surfaces::mcp_apps::PLUGIN {
            return ClosedTabInfo::Deny;
        }
        if plugin == crate::surfaces::browser::PLUGIN && app.browser_panel_fallback_active() {
            return ClosedTabInfo::Deny;
        }
    }
    crate::plugin_host::panels::closed_info(app, plugin, session, tab)
}

pub(super) fn restore(
    app: &mut App,
    plugin: &str,
    session: &str,
    tab: &str,
    data: Option<&str>,
    tx: &mut Tx,
) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    if plugin == crate::surfaces::mcp_apps::PLUGIN {
        return false;
    }
    crate::plugin_host::panels::restore(app, plugin, session, tab, data, tx)
}

pub(super) fn home_pane(app: &App, plugin: &str) -> Option<SessionPane> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if plugin == crate::surfaces::mcp_apps::PLUGIN {
            return Some(SessionPane::Side);
        }
        if plugin == crate::surfaces::browser::PLUGIN && app.browser_panel_fallback_active() {
            return Some(SessionPane::Side);
        }
    }
    crate::plugin_host::panels::home_pane(app, plugin)
}