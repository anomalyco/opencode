//! Side-strip tab opening, silent closure, and Files-viewer preview helpers backing
//! [`super::BrowserRpcHost`].

use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::App;
use crate::panels::tabs::{close_session_tab, session_tab_pane};
use crate::panels::{NewTabEntry, SIDE, SessionPane, SessionSideState, panel_key};

use super::super::PLUGIN;
use super::super::host::AgentTabTarget;

struct StripClose<'a> {
    shared: bool,
    active_panel: Option<&'a str>,
    key: &'a str,
}

fn remove_tab_from_strip(
    strip_sid: &str,
    st: &mut SessionSideState,
    adding: &[NewTabEntry],
    shared_open: &mut Option<bool>,
    ctx: &StripClose<'_>,
) -> bool {
    if !st.tab_state.tabs.all.iter().any(|k| k == ctx.key) {
        return false;
    }
    let was_pane = session_tab_pane(&st.tab_state.tabs, ctx.key);
    st.tab_state = close_session_tab(&st.tab_state, ctx.key);
    if was_pane == SessionPane::Bottom
        && st
            .tab_state
            .tabs
            .all
            .iter()
            .all(|k| session_tab_pane(&st.tab_state.tabs, k) != SessionPane::Bottom)
    {
        st.bottom_open = false;
    }
    if st.tab_state.tabs.all.is_empty() {
        let side_new =
            adding.iter().any(|n| n.session_id == strip_sid && n.pane != SessionPane::Bottom);
        if !side_new {
            if ctx.shared && ctx.active_panel == Some(strip_sid) {
                *shared_open = Some(false);
            } else {
                st.visibility.step(false);
            }
        }
    }
    true
}

/// Opens `path` directly in the Files viewer with `background: true` semantics (keeping keyboard
/// focus and narrow-screen view) and refreshes any already-loaded copy so agent edits are not stale.
pub(super) fn open_non_html_preview_in_files(app: &mut App, sid: &str, path: &str, tx: &mut Tx) {
    // Note: the Office plugin (`plugins/microsoft-office/init.js`) caches opened
    // `.docx`/`.xlsx`/`.pptx` documents by `(path, kind, directory)` independently of `ws.docs`.
    let force_refresh = crate::files::prepare_preview_reload(app, sid, path);
    app.keeping_keyboard(|s| {
        s.open_workspace_file_viewer(sid, path, false, None, false, tx);
    });
    if force_refresh {
        crate::files::read_file(app, sid, path, true);
    }
}

/// Opens an agent web or preview tab; when `background` is true, preserves the session strip's
/// open state, active tab, and focused page (`agentTabShow`, `policy.ts:146-150`).
pub(super) fn open_agent_tab(
    app: &mut App,
    server: &ServerKey,
    sid: &str,
    target: AgentTabTarget,
    focus: bool,
    background: bool,
    keep_keyboard: bool,
) -> Option<u64> {
    let open = move |app: &mut App| match target {
        AgentTabTarget::Web(url) => {
            app.open_new_agent_browser_tab_for_owner(server, Some(sid), &url, None, focus)
        }
        AgentTabTarget::Preview { display_url, spec } => app.open_resolved_preview_tab_for(
            Some(server),
            Some(sid),
            &display_url,
            spec,
            None,
            focus,
            Some(browser_pane::TabDriver::Agent),
        ),
    };
    if !background {
        return Some(open(app));
    }
    let (focused, on_active) = (
        app.workspace_panes.browser.host.focused_tab_id(),
        *server == *crate::servers::runtime::active(app),
    );
    let strip = if on_active {
        App::panel_root(app, sid).to_owned()
    } else {
        crate::session_state::tab_root_of(app, server, sid).into_owned()
    };
    let (before, shared_open, pane_focus) = {
        let side = app.kernel.slots.get(&SIDE);
        (side.sessions.get(&strip).cloned(), side.shared_open, side.active_pane_focus)
    };
    let id = if keep_keyboard { app.keeping_keyboard(open) } else { open(app) };
    if on_active
        && App::active_session_id(app)
            .is_some_and(|active| App::panel_root(app, active) == strip)
        && !rune::Tracked::untracked(&app.plugins)
            .running()
            .any(|(_, p)| p.manifest.id == PLUGIN)
    {
        app.later(Box::new(|app: &mut App, _: &mut Tx| {
            let _ = crate::plugin_host::ensure_plugin_running(app, PLUGIN);
        }));
    }
    let key = panel_key(PLUGIN, &id.to_string());
    let side = app.kernel.slots.get_mut(&SIDE);
    side.shared_open = shared_open;
    side.active_pane_focus = pane_focus;
    let mut kept = before.unwrap_or_default();
    if !kept.tab_state.tabs.all.contains(&key) {
        kept.tab_state.tabs.all.push(key);
    }
    side.sessions.insert(strip, kept);
    if let Some(prev) = focused.filter(|prev| *prev != id) {
        app.workspace_panes.browser.host.focus_tab(prev);
    }
    App::mark_browser_tab_unseen(app, id);
    Some(id)
}

/// Closes `tab_id` from its strip and browser host without recording a Recently Closed (`⇧⌘T`)
/// entry and without moving keyboard focus.
pub(super) fn close_silent_strip_tab(
    app: &mut App,
    server: &ServerKey,
    sid: &str,
    tab_id: u64,
    tx: Option<&mut Tx>,
) {
    let composer_focused = app.composer.focused;
    let (side_focus, active_pane_focus) = {
        let side = app.kernel.slots.untracked(&SIDE);
        (side.focus.mode(), side.active_pane_focus)
    };
    let shared = app.settings.shared_side_panel;
    let on_active = *server == *crate::servers::runtime::active(app);
    let active_panel =
        on_active.then(|| App::panel_session_id(app).map(str::to_owned)).flatten();
    let root = if on_active {
        App::panel_root(app, sid).to_owned()
    } else {
        crate::session_state::tab_root_of(app, server, sid).into_owned()
    };
    let key = panel_key(PLUGIN, &tab_id.to_string());
    let ctx = StripClose { shared, active_panel: active_panel.as_deref(), key: &key };

    let mut cleared_strips = Vec::new();
    let has_key = |st: &SessionSideState| st.tab_state.tabs.all.iter().any(|k| k == ctx.key);
    if app.kernel.slots.try_untracked(&SIDE).is_some_and(|side| {
        side.sessions.get(&root).is_some_and(has_key) || side.sessions.values().any(has_key)
    }) {
        let side = app.kernel.slots.get_mut(&SIDE);
        let mut pruned = false;
        if let Some(st) = side.sessions.get_mut(&root)
            && remove_tab_from_strip(&root, st, &side.adding, &mut side.shared_open, &ctx)
        {
            cleared_strips.push(root.clone());
            pruned = true;
        }
        if !pruned {
            for (strip_sid, st) in &mut side.sessions {
                if remove_tab_from_strip(strip_sid, st, &side.adding, &mut side.shared_open, &ctx)
                {
                    cleared_strips.push(strip_sid.clone());
                }
            }
        }
    }
    for strip in &cleared_strips {
        crate::panels::width::clear_panel_compact(app, strip, &key);
    }

    app.forget_browser_tab(tab_id);

    app.composer.focused = composer_focused;
    let panels_closed = !app.side_open() && !app.bottom_open();
    if panels_closed && side_focus.is_focused() {
        if app.kernel.slots.try_untracked(&SIDE).is_some_and(|side| side.focus.is_focused()) {
            app.kernel.slots.get_mut(&SIDE).focus.blur();
        }
    } else if app.kernel.slots.try_untracked(&SIDE).is_some_and(|side| {
        side.focus.mode() != side_focus || side.active_pane_focus != active_pane_focus
    }) {
        let side = app.kernel.slots.get_mut(&SIDE);
        side.focus.restore(side_focus);
        side.active_pane_focus = active_pane_focus;
    }

    if App::browser_panel_shows(app, server, sid) {
        app.sync_visible_browser_tabs();
        if let Some(tx) = tx {
            tx.request_cold_trim();
        }
    }
}
