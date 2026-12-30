//! Untracked structural visibility stamp for `poll_files` and non-file active tab fast paths.

use crate::App;

#[derive(Clone, Copy, Hash)]
enum VisibilitySurfaces {
    /// Visibility outcome is completely determined by host state (`SIDE`, `FILES`, `plugins`,
    /// `contrib::epoch()`, etc.) without consulting `plugin_host::surfaces_version`.
    None,
    /// Outcome is determined by host state plus `workspace_panes.browser` and `mcp_calls`
    /// (built-in `browser:<id>` active tab).
    #[cfg(not(target_arch = "wasm32"))]
    BrowserOnly,
    /// Outcome falls back to `resolve_side_region()` or `side_wide()`, so `surfaces_version`
    /// must be hashed.
    Full,
    /// Active non-`file:` tab belongs to a plugin with dynamic `enabled` or `list` panels while
    /// a `file:` tab could take over; bypass the stamp so `poll_files` checks `active_file_tab()`.
    Bypass,
}

fn classify_visibility_surfaces(app: &App) -> VisibilitySurfaces {
    use rune::Tracked;

    if !(app.side_open() || Tracked::untracked(&app.fixture_run.stage).is_some()) {
        return VisibilitySurfaces::None;
    }
    let Some(view_sid) = app.active_session_id() else {
        return VisibilitySurfaces::None;
    };
    let plugins = Tracked::untracked(&app.plugins);
    let Some((_, fp)) = plugins.running().find(|(_, p)| p.manifest.id == "file") else {
        return VisibilitySurfaces::None;
    };
    let (no_panels, all_list, builtin_main_list) = {
        let c = fp.half.contribs.borrow();
        let all_list = c.panels.iter().all(|p| p.f("list").is_some());
        let builtin_main = fp.half.is_builtin("file")
            && c.panels.len() == 1
            && c.panels[0].spec.id == "main"
            && c.panels[0].f("list").is_some()
            && c.panels[0].f("enabled").is_none()
            && c.panels[0].spec.enabled != Some(false);
        (c.panels.is_empty(), all_list, builtin_main)
    };
    if no_panels || (all_list && fp.adopted_script().is_none()) {
        return VisibilitySurfaces::None;
    }
    let side = app.kernel.slots.try_untracked(&crate::panels::SIDE);
    let stored = side
        .and_then(|s| s.sessions.get(app.panel_root(view_sid)))
        .map(|st| &st.tab_state.tabs);
    let has_file_tabs = stored.is_some_and(|s| s.all.iter().any(|k| k.starts_with("file:")));
    if all_list && !has_file_tabs {
        return VisibilitySurfaces::None;
    }
    let Some(stored) = stored else {
        return VisibilitySurfaces::Full;
    };
    let Some(act) = stored
        .active
        .as_deref()
        .filter(|a| stored.all.iter().any(|k| k == a))
    else {
        return VisibilitySurfaces::Full;
    };
    if let Some(id) = act.strip_prefix("file:") {
        if !builtin_main_list {
            return VisibilitySurfaces::Full;
        }
        if id == crate::files::data::OPEN_TAB_ID {
            return VisibilitySurfaces::None;
        }
        // `files_tree_shown_session` calls `current_panel_width`, which falls back to
        // `app.side_width` (`side_wide` -> plugin `wide` answers) only before any
        // `panelSidebar` width has been measured.
        if crate::files::data::file_tab_path(id).is_some()
            && (plugins.panel_width.get() > 0.0 || plugins.last_sidebar_panel_w.get() > 0.0)
        {
            return VisibilitySurfaces::None;
        }
        return VisibilitySurfaces::Full;
    }
    let Some((plugin, tab_id)) = act.split_once(':') else {
        return VisibilitySurfaces::Full;
    };
    let Some((_, other)) = plugins.running().find(|(_, p)| p.manifest.id == plugin) else {
        return VisibilitySurfaces::Full;
    };
    #[cfg(not(target_arch = "wasm32"))]
    if other.half.is_builtin(crate::surfaces::browser::PLUGIN)
        && plugins.mcp_calls.borrow().is_empty()
        && other.adopted_script().is_some()
        && let Ok(id) = tab_id.parse::<u64>()
        && Tracked::untracked(&app.workspace_panes.browser)
            .host
            .tab(id)
            .is_some()
        && !crate::plugin_host::native::embeds::is_embed_tab(app, id)
    {
        return VisibilitySurfaces::BrowserOnly;
    }
    let c = other.half.contribs.borrow();
    if c.panels.iter().any(|p| {
        p.spec.id == tab_id
            && p.f("list").is_none()
            && p.f("enabled").is_none()
            && p.spec.enabled != Some(false)
    }) {
        return VisibilitySurfaces::None;
    }
    if c.panels
        .iter()
        .any(|p| p.f("enabled").is_some() || p.f("list").is_some())
    {
        return VisibilitySurfaces::Bypass;
    }
    VisibilitySurfaces::Full
}

/// Lightweight untracked structural stamp covering every host input read by `poll_files`
/// visibility checks (`active_session_id`, `side_open`, `active_file_tab`,
/// `files_tree_shown_session`, `visible_file_tabs`, `live_server`, `session_directory`).
///
/// Skips `plugin_host::surfaces_version` whenever visibility is determined purely by host state
/// (side closed, `file` plugin dormant, zero stored `file:` tabs, active built-in `file:` tab
/// with measured width, or active static/built-in-browser non-`file:` tab), and returns `None`
/// when a dynamic non-`file:` plugin panel could hide and expose a stored `file:` tab.
pub(crate) fn visibility_stamp(app: &App) -> Option<u64> {
    use rune::Tracked;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let plugin_tree = super::super::plugin_files_tree_stamp(app);
    let mode = match classify_visibility_surfaces(app) {
        VisibilitySurfaces::Bypass => VisibilitySurfaces::Bypass,
        _ if plugin_tree.is_some() => VisibilitySurfaces::Full,
        other => other,
    };
    let plugins = Tracked::untracked(&app.plugins);
    let (browser_ver, mcp_len, surfaces_ver) = match mode {
        VisibilitySurfaces::Bypass => return None,
        VisibilitySurfaces::None => ((0, 0), 0usize, 0u64),
        #[cfg(not(target_arch = "wasm32"))]
        VisibilitySurfaces::BrowserOnly => (
            (
                Tracked::id(&app.workspace_panes.browser),
                Tracked::version(&app.workspace_panes.browser),
            ),
            plugins.mcp_calls.borrow().len(),
            0u64,
        ),
        VisibilitySurfaces::Full => (
            (
                Tracked::id(&app.workspace_panes.browser),
                Tracked::version(&app.workspace_panes.browser),
            ),
            plugins.mcp_calls.borrow().len(),
            crate::plugin_host::surfaces_version(app),
        ),
    };
    let slots = &app.kernel.slots;
    let side_ver = slots
        .try_tracked(&crate::panels::SIDE)
        .map_or((0, 0), |t| (Tracked::id(t), Tracked::version(t)));
    let files_ver = slots
        .try_tracked(&super::super::FILES)
        .map_or((0, 0), |t| (Tracked::id(t), Tracked::version(t)));
    let sess_ver = crate::session_cost::sessions_structural_version(app);
    let mut h = DefaultHasher::new();
    mode.hash(&mut h);
    [
        (Tracked::id(&app.route), Tracked::version(&app.route)),
        (Tracked::id(&app.tabs), Tracked::version(&app.tabs)),
        side_ver,
        files_ver,
        (
            Tracked::id(&app.workspace_panes.panel_sidebar),
            Tracked::version(&app.workspace_panes.panel_sidebar),
        ),
        browser_ver,
        (
            Tracked::id(&app.gestures.sidebar_drag),
            Tracked::version(&app.gestures.sidebar_drag),
        ),
        (Tracked::id(&app.layout), Tracked::version(&app.layout)),
        (Tracked::id(&app.plugins), Tracked::version(&app.plugins)),
        (
            crate::plugin_host::epoch(),
            crate::plugin_host::contrib::epoch(),
        ),
        (Tracked::id(&app.source), Tracked::version(&app.source)),
        sess_ver,
    ]
    .hash(&mut h);
    (
        (Tracked::id(&app.settings), Tracked::version(&app.settings)),
        app.checkout.version(),
        surfaces_ver,
        mcp_len,
        opencode_i18n::I18N.locale_untracked(),
        app.narrow(),
        app.narrow_view(),
        Tracked::untracked(&app.fixture_run.stage).is_some(),
        !Tracked::untracked(&app.fixture_run.fixture).is_null(),
        plugins.panel_width.get().to_bits(),
        plugins.last_sidebar_panel_w.get().to_bits(),
        slots
            .try_untracked(&crate::panels::SIDE)
            .map_or(0, |s| s.laid_w.get().to_bits()),
    )
        .hash(&mut h);
    plugin_tree
        .map(|stamp| {
            (
                stamp,
                super::super::sidebar_slots_visible(app),
                super::super::settings_open_untracked(app),
                slots
                    .try_tracked(&crate::settings::SETTINGS_PAGES)
                    .map_or((0, 0), |t| (Tracked::id(t), Tracked::version(t))),
                (Tracked::id(&app.popup), Tracked::version(&app.popup)),
            )
        })
        .hash(&mut h);
    Some(h.finish())
}

/// `true` when non-`file:` tab `plugin:tab_id` (present in `stored.all`) is guaranteed to appear
/// in `resolve_side_region().strip`, skipping `surfaces_version()`.
pub(in super::super) fn active_non_file_tab_listed(
    app: &App, plugins: &crate::plugin_host::PluginHost, other: &crate::plugin_host::Plugin,
    plugin: &str, tab_id: &str, view_sid: &str, stored: &crate::panels::SessionTabs,
) -> bool {
    use std::hash::{Hash, Hasher};
    use crate::plugin_host::ui::{panel_cache::{ListedKeyRef, deps_may_reenter}, surfaces::stamp_surface_deps};
    #[cfg(not(target_arch = "wasm32"))]
    if other.half.is_builtin(crate::surfaces::browser::PLUGIN) && plugins.mcp_calls.borrow().is_empty()
        && other.adopted_script().is_some()
        && let Ok(id) = tab_id.parse::<u64>()
        && rune::Tracked::untracked(&app.workspace_panes.browser).host.tab(id).is_some()
        && !crate::plugin_host::native::embeds::is_embed_tab(app, id)
    { return true; }
    let (mut list_panels, mut list_len, mut open_buf, mut open_len) = ([([0u8; 64], 0usize); 4], 0usize, [""; 32], 0usize);
    {
        let c = other.half.contribs.borrow();
        if c.panels.iter().any(|p| p.spec.id == tab_id && p.f("list").is_none() && p.f("enabled").is_none() && p.spec.enabled != Some(false)) { return true; }
        if c.panels.iter().any(|p| p.f("list").is_none() && p.spec.id == tab_id) { return false; }
        for q in c.panels.iter().filter(|q| q.f("list").is_some() && q.f("enabled").is_none() && q.spec.enabled != Some(false)) {
            let b = q.spec.id.as_bytes();
            if list_len == list_panels.len() || b.len() > 64 { return false; }
            list_panels[list_len].0[..b.len()].copy_from_slice(b);
            list_panels[list_len].1 = b.len();
            list_len += 1;
        }
        if list_len == 0 { return false; }
        for k in &stored.all {
            let Some(kid) = k.strip_prefix(plugin).and_then(|r| r.strip_prefix(':')) else { continue };
            if c.panels.iter().any(|q| q.f("list").is_none() && q.spec.id == kid) { continue; }
            if open_len == open_buf.len() { return false; }
            open_buf[open_len] = kid;
            open_len += 1;
        }
    }
    let Some(script) = other.adopted_script() else { return false };
    let mut h = std::hash::DefaultHasher::new();
    (other.half.surface_version(Some(script)), &open_buf[..open_len]).hash(&mut h);
    let (asked, map) = (h.finish(), plugins.panel_listed.borrow());
    list_panels[..list_len].iter().any(|(buf, len)| {
        std::str::from_utf8(&buf[..*len]).ok().and_then(|pid| map.get(&(plugin, pid, view_sid) as &dyn ListedKeyRef)).is_some_and(|e| {
            e.asked == asked && !deps_may_reenter(&e.reads) && stamp_surface_deps(app, plugins, &e.reads) == e.read
                && e.tabs.iter().any(|t| t.instance == tab_id)
        })
    })
}
