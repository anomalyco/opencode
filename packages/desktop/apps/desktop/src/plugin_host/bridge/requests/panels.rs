use rune::Tx;

use crate::App;
use crate::plugin_host::services::ui::resolve_tab_key;

pub(super) fn finish_instant(app: &mut App, tx: &mut Tx, instant: bool) {
    if instant {
        crate::panels::state::flight::cancel(app);
        tx.instant();
    }
}

pub(super) fn show_pane_action(app: &mut App, tx: &mut Tx, instant: bool, f: impl FnOnce(&mut App)) {
    if instant {
        f(app);
        finish_instant(app, tx, true);
    } else {
        app.show_pane_tab(tx, f);
    }
}

pub(super) fn resolved_session_pane(pane: opencode_plugin_spec::ResolvedPanelPane) -> crate::panels::SessionPane {
    match pane {
        opencode_plugin_spec::ResolvedPanelPane::Side => crate::panels::SessionPane::Side,
        opencode_plugin_spec::ResolvedPanelPane::Split => crate::panels::SessionPane::Split,
        opencode_plugin_spec::ResolvedPanelPane::Bottom => crate::panels::SessionPane::Bottom,
    }
}

/// Resolves `panel` (own id or `"<pluginId>:<panelId>"`) and validates that the target plugin
/// actually registers a panel provider (waking dormant built-ins when needed) so arbitrary
/// unregistered strings cannot pollute persisted session tab state.
pub(super) fn validated_panel_key(app: &mut App, own_plugin: &str, panel: &str, instance: Option<&str>) -> Option<String> {
    let key = resolve_tab_key(own_plugin, panel, instance);
    let (target_plugin, target_tab) = crate::panels::split_panel_key(&key)?;
    if target_plugin.is_empty() || target_tab.is_empty() {
        return None;
    }
    if target_plugin != own_plugin && !app.plugins.plugin_available(target_plugin) {
        return None;
    }
    crate::panels::PanelsHost::ensure_panel_plugin(app, target_plugin);
    crate::panels::find_panel(app, target_plugin)?;
    Some(key)
}

/// Adds `key` to `sid`'s strip in `target_pane` (or its default pane) without selecting it or
/// switching the active tab (used when `OpenPanelOptions.background = true`).
pub(super) fn append_panel_in_background(
    app: &mut App,
    sid: &str,
    key: &str,
    target_pane: Option<crate::panels::SessionPane>,
    preview: bool,
) {
    let root = app.panel_root(sid).to_owned();
    let default_pane = target_pane.or_else(|| {
        crate::panels::split_panel_key(key)
            .and_then(|(pl, _)| crate::panels::all_panels(app).into_iter().find(|p| p.plugin == pl))
            .map(|p| p.home_pane(app))
    });
    let st = crate::panels::session_side_mut(app, &root);
    let mut next = st.tab_state.tabs.clone();
    if !next.all.iter().any(|k| k == key) {
        if preview
            && let Some(prev_key) = st.tab_state.preview.as_deref()
            && let Some(pos) = next.all.iter().position(|k| k == prev_key)
        {
            next.all[pos] = key.to_owned();
            st.tab_state.preview = Some(key.to_owned());
        } else {
            next.all.push(key.to_owned());
            if preview {
                st.tab_state.preview = Some(key.to_owned());
            }
        }
    }
    st.tab_state.tabs = crate::panels::tabs::place_session_tabs(&st.tab_state.tabs, next, default_pane);
}
