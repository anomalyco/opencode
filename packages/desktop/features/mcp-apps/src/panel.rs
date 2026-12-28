//! Native transient `"mcp-app"` side-panel provider (parity with
//! `packages/gui-plugins/src/mcp-app/renderer.tsx` and `packages/session-ui/src/tools/mcp-app-panel.ts`).

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use opencode_i18n::t;
use opencode_ui::palette::Pal;
use rune::{El, Tx, col};

use super::host::McpAppsHost;
use super::machine::Placement;
use super::state::{ViewKey, bump_panel_rev, bump_session_rev, focused_ime_stamp};
use super::view;

/// Panel namespace for moved MCP App tabs (`mcp-app:<tab_id>`).
pub const PLUGIN: &str = "mcp-app";
/// Display order tie-breaker for the transient MCP App panel provider.
pub const PANEL_ORDER: i32 = 42;
/// Preferred default side-panel width in points for moved MCP App views.
pub const PANEL_DEFAULT_WIDTH: f32 = 520.0;

/// Pure-data descriptor of one moved MCP App tab offered in a session's side-panel strip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelTab {
    pub id: String,
    pub title: String,
}

pub fn panel_key(tab_id: &str) -> String {
    format!("{PLUGIN}:{tab_id}")
}

pub fn panel_version(host: &dyn McpAppsHost) -> u64 {
    let Some(state) = host.try_mcp_apps_untracked() else {
        return 0;
    };
    let Some(ime) = focused_ime_stamp(host, state, Placement::SidePanel, None) else {
        return state.panel_rev;
    };
    let mut h = DefaultHasher::new();
    (state.panel_rev, ime).hash(&mut h);
    h.finish().max(1)
}

pub fn panel_tab_on_active_server(host: &dyn McpAppsHost, tab_id: &str) -> bool {
    let active = host.active_server();
    let Some(state) = host.try_mcp_apps_untracked() else {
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

pub fn list_panel_tabs(
    host: &dyn McpAppsHost,
    session_id: &str,
    open_ids: &[String],
) -> Vec<PanelTab> {
    let Some(state) = host.try_mcp_apps_untracked() else {
        return Vec::new();
    };
    if state.entries.is_empty() {
        return Vec::new();
    }
    let active = host.active_server();
    let mut out = Vec::new();
    for id in open_ids {
        let key = ViewKey::new(active.clone(), session_id.to_owned(), id.clone());
        let Some(entry) = state.entries.get(&key) else {
            continue;
        };
        if entry.placement != Placement::SidePanel {
            continue;
        }
        let title = t!("rune.mcpApp.title", server = entry.call.server.as_str());
        out.push(PanelTab {
            id: id.clone(),
            title,
        });
    }
    out
}

pub fn render_panel<H: McpAppsHost + 'static>(
    host: &H,
    p: &Pal,
    session_id: &str,
    tab_id: &str,
) -> El {
    let active = host.active_server();
    let key = ViewKey::new(active.clone(), session_id.to_owned(), tab_id.to_owned());
    let content = host.try_mcp_apps_untracked().and_then(|state| {
        let entry = state.entries.get(&key)?;
        (entry.placement == Placement::SidePanel)
            .then(|| view::render_card(host, p, &key, entry, true))
    });
    col()
        .key(["mcp-app-panel-", session_id, "-", tab_id].concat())
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .w_full()
        .padding(8.0)
        .children(content)
}

/// Moves an MCP App view from the timeline into the side panel and selects its tab, remembering
/// whether this action opened the side region.
pub fn move_to_panel(host: &mut dyn McpAppsHost, key: &ViewKey, tx: &mut Tx) {
    let was_open = host.side_panel_open();
    let updated = {
        let state = host.mcp_apps_mut();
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
    host.show_side_tab(&key.session, &pkey);
    if updated || !was_open {
        bump_session_rev(host, &key.server, &key.session);
        bump_panel_rev(host);
    }
    host.sync_visible_browser_tabs();
    tx.instant();
}

/// Reveals an MCP App tab already parked in the side panel.
pub fn show_in_panel(host: &mut dyn McpAppsHost, key: &ViewKey, tx: &mut Tx) {
    let exists = host
        .try_mcp_apps_untracked()
        .and_then(|s| s.entries.get(key))
        .is_some_and(|e| e.placement == Placement::SidePanel);
    if !exists {
        return;
    }
    if !host.side_panel_open() {
        host.mcp_apps_mut()
            .opened_side_sessions
            .insert((key.server.clone(), key.session.clone()));
    }
    let pkey = panel_key(&key.tab_id);
    host.show_side_tab(&key.session, &pkey);
    bump_panel_rev(host);
    host.sync_visible_browser_tabs();
    tx.instant();
}

/// Brings a view back from the side panel into the timeline, closing its tab and collapsing the
/// side region again if moving an MCP App opened it and no other MCP App tabs remain there.
pub fn return_to_timeline(host: &mut dyn McpAppsHost, key: &ViewKey, tx: &mut Tx) {
    let (released, should_collapse) = release_entry(host, key);
    if !released {
        return;
    }
    let pkey = panel_key(&key.tab_id);
    host.close_side_tab(&key.session, &pkey, tx);
    if should_collapse && host.side_panel_open() {
        host.toggle_side_panel(tx);
    }
    host.sync_visible_browser_tabs();
    tx.instant();
}

/// Invoked when the user closes an `mcp-app:<tab_id>` tab from the panel strip: returns the view
/// to the timeline without collapsing the side region (matching `renderer.tsx::close`).
pub fn panel_closed(host: &mut dyn McpAppsHost, session: &str, tab: &str, tx: &mut Tx) {
    let active = host.active_server().clone();
    let key = ViewKey::new(active, session.to_owned(), tab.to_owned());
    let (released, _) = release_entry(host, &key);
    if released {
        host.sync_visible_browser_tabs();
        tx.instant();
    }
}

fn release_entry(host: &mut dyn McpAppsHost, key: &ViewKey) -> (bool, bool) {
    let (released, remaining, opened_by_us) = {
        let state = host.mcp_apps_mut();
        let Some(entry) = state.entries.get_mut(key) else {
            return (false, false);
        };
        if entry.placement != Placement::SidePanel {
            return (false, false);
        }
        entry.placement = Placement::Inline;
        entry.last_used = rune::time::Instant::now();
        let remaining = state.entries.iter().any(|(k, e)| {
            k.server == key.server
                && k.session == key.session
                && e.placement == Placement::SidePanel
        });
        let opened_by_us = !remaining
            && state
                .opened_side_sessions
                .remove(&(key.server.clone(), key.session.clone()));
        (true, remaining, opened_by_us)
    };
    let _ = remaining;
    bump_session_rev(host, &key.server, &key.session);
    bump_panel_rev(host);
    (released, opened_by_us)
}
