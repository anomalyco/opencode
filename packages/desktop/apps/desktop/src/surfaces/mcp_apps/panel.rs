//! Native transient `"mcp-app"` side-panel provider (parity with
//! `packages/gui-plugins/src/mcp-app/renderer.tsx` and `packages/session-ui/src/tools/mcp-app-panel.ts`).

use opencode_feature_panels::{
    CloseButtonMode, PanelRegistration, PanelSessionCtx, PanelTabDesc, PanelViewCtx, SessionPane,
};
use opencode_i18n::t;
use opencode_ui::palette::Pal;
use rune::{El, Tx, col};
use rune_theme_opencode::icons as ic;

use super::machine::Placement;
use super::view;
use super::{MCP_APPS, ViewKey, bump_panel_rev, bump_session_rev};
use crate::App;

/// Panel namespace for moved MCP App tabs (`mcp-app:<tab_id>`).
pub const PLUGIN: &str = "mcp-app";

pub fn panel_key(tab_id: &str) -> String {
    opencode_feature_panels::panel_key(PLUGIN, tab_id)
}

pub fn panel_registration() -> PanelRegistration {
    PanelRegistration::new(PLUGIN, 42, SessionPane::Side, true).with_default_width(520.0)
}

pub fn panel_version(app: &App) -> u64 {
    app.kernel
        .slots
        .try_untracked(&MCP_APPS)
        .map_or(0, |s| s.panel_rev)
}

pub fn panel_tab_on_active_server(app: &App, tab_id: &str) -> bool {
    let active = crate::servers::runtime::active(app);
    let Some(state) = app.kernel.slots.try_untracked(&MCP_APPS) else {
        return true;
    };
    let mut found_any = false;
    for (key, entry) in &state.entries {
        if key.tab_id == tab_id && entry.placement == Placement::SidePanel {
            found_any = true;
            if key.server == *active {
                return true;
            }
        }
    }
    !found_any
}

pub fn panel_list(app: &App, ctx: &PanelSessionCtx<'_>) -> Vec<PanelTabDesc> {
    let Some(state) = app.kernel.slots.try_untracked(&MCP_APPS) else {
        return Vec::new();
    };
    if state.entries.is_empty() {
        return Vec::new();
    }
    let active = crate::servers::runtime::active(app);
    let mut out = Vec::new();
    for id in ctx.open_ids {
        let key = ViewKey::new(active.clone(), ctx.session_id.to_owned(), id.clone());
        let Some(entry) = state.entries.get(&key) else {
            continue;
        };
        if entry.placement != Placement::SidePanel {
            continue;
        }
        let title = t!("rune.mcpApp.title", server = entry.call.server.as_str());
        let mut desc = PanelTabDesc::new(id.clone(), title).icon(&ic::LAYOUT_RIGHT);
        desc.closable = CloseButtonMode::Standard;
        out.push(desc);
    }
    out
}

pub fn panel_render(app: &App, p: &Pal, ctx: &PanelViewCtx<'_>) -> El {
    let active = crate::servers::runtime::active(app);
    let key = ViewKey::new(active.clone(), ctx.session_id.to_owned(), ctx.tab.id.clone());
    let content = app
        .kernel
        .slots
        .try_untracked(&MCP_APPS)
        .and_then(|state| {
            let entry = state.entries.get(&key)?;
            (entry.placement == Placement::SidePanel).then(|| view::render_card(app, p, &key, entry, true))
        });
    col()
        .key(["mcp-app-panel-", ctx.session_id, "-", ctx.tab.id.as_str()].concat())
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .w_full()
        .padding(8.0)
        .children(content)
}

/// Moves an MCP App view from the timeline into the side panel and selects its tab, remembering
/// whether this action opened the side region.
pub fn move_to_panel(app: &mut App, key: &ViewKey, tx: &mut Tx) {
    let was_open = opencode_feature_panels::side_open(app);
    let updated = {
        let state = app.kernel.slots.get_mut(&MCP_APPS);
        let Some(entry) = state.entries.get_mut(key) else {
            return;
        };
        let changed = entry.placement != Placement::SidePanel;
        entry.placement = Placement::SidePanel;
        entry.last_used = rune::time::Instant::now();
        state.mounted_inline.borrow_mut().remove(key);
        if !was_open {
            state
                .opened_side_sessions
                .insert((key.server.clone(), key.session.clone()));
        }
        changed
    };
    let pkey = panel_key(&key.tab_id);
    opencode_feature_panels::show_side_tab(app, &key.session, &pkey, Some(SessionPane::Side));
    if updated || !was_open {
        bump_session_rev(app, &key.server, &key.session);
        bump_panel_rev(app);
    }
    app.sync_visible_browser_tabs();
    tx.instant();
}

/// Reveals an MCP App tab already parked in the side panel.
pub fn show_in_panel(app: &mut App, key: &ViewKey, tx: &mut Tx) {
    let exists = app
        .kernel
        .slots
        .try_untracked(&MCP_APPS)
        .and_then(|s| s.entries.get(key))
        .is_some_and(|e| e.placement == Placement::SidePanel);
    if !exists {
        return;
    }
    if !opencode_feature_panels::side_open(app) {
        app.kernel
            .slots
            .get_mut(&MCP_APPS)
            .opened_side_sessions
            .insert((key.server.clone(), key.session.clone()));
    }
    let pkey = panel_key(&key.tab_id);
    opencode_feature_panels::show_side_tab(app, &key.session, &pkey, Some(SessionPane::Side));
    bump_panel_rev(app);
    app.sync_visible_browser_tabs();
    tx.instant();
}

/// Brings a view back from the side panel into the timeline, closing its tab and collapsing the
/// side region again if moving an MCP App opened it and no other MCP App tabs remain there.
pub fn return_to_timeline(app: &mut App, key: &ViewKey, tx: &mut Tx) {
    let (released, should_collapse) = release_entry(app, key);
    if !released {
        return;
    }
    let pkey = panel_key(&key.tab_id);
    opencode_feature_panels::close_side_tab_for_session(app, &key.session, &pkey, true, tx);
    if should_collapse && opencode_feature_panels::side_open(app) {
        opencode_feature_panels::toggle_side_region(app, tx);
    }
    app.sync_visible_browser_tabs();
    tx.instant();
}

/// Invoked when the user closes an `mcp-app:<tab_id>` tab from the panel strip: returns the view
/// to the timeline without collapsing the side region (matching `renderer.tsx::close`).
pub fn panel_closed(app: &mut App, session: &str, tab: &str, tx: &mut Tx) {
    let active = crate::servers::runtime::active(app).clone();
    let key = ViewKey::new(active, session.to_owned(), tab.to_owned());
    let (released, _) = release_entry(app, &key);
    if released {
        app.sync_visible_browser_tabs();
        tx.instant();
    }
}

fn release_entry(app: &mut App, key: &ViewKey) -> (bool, bool) {
    let (released, remaining, opened_by_us) = {
        let state = app.kernel.slots.get_mut(&MCP_APPS);
        let Some(entry) = state.entries.get_mut(key) else {
            return (false, false);
        };
        if entry.placement != Placement::SidePanel {
            return (false, false);
        }
        entry.placement = Placement::Inline;
        entry.last_used = rune::time::Instant::now();
        let remaining = state
            .entries
            .iter()
            .any(|(k, e)| k.server == key.server && k.session == key.session && e.placement == Placement::SidePanel);
        let opened_by_us = !remaining
            && state
                .opened_side_sessions
                .remove(&(key.server.clone(), key.session.clone()));
        (true, remaining, opened_by_us)
    };
    let _ = remaining;
    bump_session_rev(app, &key.server, &key.session);
    bump_panel_rev(app);
    (released, opened_by_us)
}