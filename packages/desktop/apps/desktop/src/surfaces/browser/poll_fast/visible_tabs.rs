//! Resolves visible browser tabs and reconciles their tracked viewports.

use std::hash::{Hash, Hasher};

use rune::Tracked;

use super::super::{PLUGIN, poll};
use crate::App;
use crate::panels::{SESSION_PANES, SessionPane, SessionTabs, split_panel_key, tabs::session_tab_pane};
use crate::plugin_host::ui::panel_cache::{ListedKeyRef, deps_may_reenter};
use crate::plugin_host::ui::surfaces::stamp_surface_deps;

/// Inline small-buffer result from [`try_fast_visible_pane_tabs`] (zero heap allocations for the
/// common case of at most 3 visible browser tabs across `Side`, `Split`, and `Bottom`).
pub(in super::super) struct FastVisibleTabs {
    buf: [(Option<SessionPane>, u64); 3],
    len: usize,
    extra: Vec<(Option<SessionPane>, u64)>,
    pub(in super::super) sibling_guards: super::SiblingListedGuards,
    sibling_len: usize,
    pub(in super::super) cacheable: bool,
}

impl FastVisibleTabs {
    fn new(cacheable: bool) -> Self {
        Self {
            buf: [(None, 0); 3],
            len: 0,
            extra: Vec::new(),
            sibling_guards: [None; 3],
            sibling_len: 0,
            cacheable,
        }
    }

    fn note_listed_kind(&mut self, kind: ListedKeyKind) {
        if let ListedKeyKind::CachedInstanceNonBrowser { plugin_idx, surface_ver, cacheable } = kind {
            if !cacheable {
                self.cacheable = false;
                return;
            }
            let guard = super::SiblingListedGuard { plugin_idx, surface_ver };
            if self.sibling_guards[..self.sibling_len].contains(&Some(guard)) {
                return;
            }
            if self.sibling_len < self.sibling_guards.len() {
                self.sibling_guards[self.sibling_len] = Some(guard);
                self.sibling_len += 1;
            } else {
                self.cacheable = false;
            }
        }
    }

    fn contains_id(&self, id: u64) -> bool {
        self.buf[..self.len].iter().any(|&(_, x)| x == id)
            || self.extra.iter().any(|&(_, x)| x == id)
    }

    fn push_unique(&mut self, pane: Option<SessionPane>, id: u64) {
        if self.contains_id(id) {
            return;
        }
        if self.len < self.buf.len() {
            self.buf[self.len] = (pane, id);
            self.len += 1;
        } else {
            self.extra.push((pane, id));
        }
    }

    pub(in super::super) fn iter(&self) -> impl Iterator<Item = (Option<SessionPane>, u64)> + Clone + '_ {
        self.buf[..self.len].iter().copied().chain(self.extra.iter().copied())
    }

    pub(in super::super) fn into_vec(self) -> Vec<(Option<SessionPane>, u64)> {
        let mut out = Vec::with_capacity(self.len + self.extra.len());
        out.extend_from_slice(&self.buf[..self.len]);
        out.extend(self.extra);
        out
    }
}

/// Refreshes `pane_viewports` via interior mutability and returns `true` when visibility state
/// is completely unchanged (read-only fast exit, zero `Tracked<BrowserPane>` write).
pub(in super::super) fn refresh_viewports_and_match_track<I>(
    app: &App,
    panes: poll::OpenPanes,
    side_closing: bool,
    occluded_pane_tabs: &[u64],
    current: I,
) -> bool
where
    I: Iterator<Item = (Option<SessionPane>, u64)> + Clone,
{
    let browser = Tracked::untracked(&app.workspace_panes.browser);
    let host_vis = browser.host.visible_tabs();
    let mut vps = browser.visibility.pane_viewports.get();
    let mut updated = false;
    if let poll::PaneTrack::Observed { visible_panes, .. } = &browser.visibility.track {
        for &(p, id) in visible_panes {
            let slot_idx = poll::pane_index(p);
            if host_vis.contains(&id)
                && let Some(vp) = browser.host.tab(id).and_then(browser_pane::BrowserTab::laid_viewport)
                && vps[slot_idx] != Some(vp)
            {
                vps[slot_idx] = Some(vp);
                updated = true;
            }
        }
    }
    for (pane, id) in current.clone() {
        if let Some(p) = pane {
            let slot_idx = poll::pane_index(p);
            if host_vis.contains(&id)
                && let Some(vp) = browser.host.tab(id).and_then(browser_pane::BrowserTab::laid_viewport)
                && vps[slot_idx] != Some(vp)
            {
                vps[slot_idx] = Some(vp);
                updated = true;
            }
        }
    }
    if updated {
        browser.visibility.pane_viewports.set(vps);
    }
    let vis = &browser.visibility;
    let sid = app.panel_session_id();
    let same_track = matches!(
        &vis.track,
        poll::PaneTrack::Observed { session_id: ps, panes: pp, visible: pv, visible_panes: pvp }
            if ps.as_deref() == sid
                && *pp == panes
                && pv.iter().copied().eq(current.clone().map(|(_, id)| id))
                && pvp.iter().copied().eq(current.clone().filter_map(|(p, id)| p.map(|p| (p, id))))
    );
    matches!(vis.slide, poll::CloseSlide::Idle)
        && !side_closing
        && same_track
        && vis.occluded_pane_tabs == occluded_pane_tabs
        && host_vis.iter().copied().eq(current.map(|(_, id)| id))
}

#[derive(Clone, Copy)]
enum ListedKeyKind {
    Browser(u64),
    StaticNonBrowser,
    CachedInstanceNonBrowser {
        plugin_idx: usize,
        surface_ver: (Option<u64>, u64, u64),
        cacheable: bool,
    },
}

#[inline]
fn dep_covered_by_vis_stamp(dep: &crate::plugin_host::cx::Dep) -> bool {
    use crate::plugin_host::cx::Dep;
    matches!(
        dep,
        Dep::Terminals(_)
            | Dep::FilesMissing(_, _)
            | Dep::Store(_, _)
            | Dep::MemoryStore(_, _)
            | Dep::Console
            | Dep::Updater
            | Dep::Locale
            | Dep::Narrow
            | Dep::Routed
            | Dep::Server
            | Dep::StoredPanels(_)
            | Dep::Panel(_, _)
    )
}

fn live_browser_tab_id(
    app: &App,
    host: &browser_pane::BrowserHost,
    key: &str,
) -> Option<u64> {
    let (plugin, tid) = split_panel_key(key)?;
    if plugin != PLUGIN || !app.side_tab_on_active_server(key) {
        return None;
    }
    let id = tid.parse::<u64>().ok()?;
    (host.tab(id).is_some() && !crate::plugin_host::native::embeds::is_embed_tab(app, id))
        .then_some(id)
}

fn pane_has_live_browser(
    app: &App,
    host: &browser_pane::BrowserHost,
    tabs: &SessionTabs,
    pane: SessionPane,
) -> bool {
    tabs.all
        .iter()
        .any(|k| session_tab_pane(tabs, k) == pane && live_browser_tab_id(app, host, k).is_some())
}

fn classify_listed_key(
    app: &App,
    plugins: &crate::plugin_host::PluginHost,
    host: &browser_pane::BrowserHost,
    view_sid: &str,
    key: &str,
    tabs: &SessionTabs,
    builtin_browser_ok: bool,
) -> Option<ListedKeyKind> {
    if !tabs.all.iter().any(|k| k == key) {
        return None;
    }
    let (plugin, id) = split_panel_key(key)?;
    if plugin == PLUGIN {
        if !builtin_browser_ok {
            return None;
        }
        return live_browser_tab_id(app, host, key).map(ListedKeyKind::Browser);
    }
    if plugin == crate::surfaces::mcp_apps::PLUGIN {
        return Some(ListedKeyKind::StaticNonBrowser);
    }
    let (plugin_idx, owner) = plugins
        .list
        .iter()
        .enumerate()
        .find(|(_, p)| p.manifest.id == plugin && p.running())?;
    let script = owner.adopted_script()?;
    // Collect candidate list panel IDs onto the stack under a short `contribs` borrow so
    // `stamp_surface_deps` below never nests a second `RefCell` borrow on `contribs`.
    let mut list_panels: [([u8; 64], usize); 4] = [([0u8; 64], 0); 4];
    let mut list_len = 0usize;
    let mut open_buf: [&str; 16] = [""; 16];
    let mut open_len = 0usize;
    {
        let c = owner.half.contribs.borrow();
        if c.panels.iter().any(|q| {
            q.spec.id == id
                && q.f("list").is_none()
                && q.f("enabled").is_none()
                && q.spec.enabled != Some(false)
        }) {
            return Some(ListedKeyKind::StaticNonBrowser);
        }
        // Single panel exists for `id` with dynamic `enabled` or `enabled == false`: fall back.
        if c.panels.iter().any(|q| q.f("list").is_none() && q.spec.id == id) {
            return None;
        }
        for q in &c.panels {
            if q.f("list").is_some() && q.f("enabled").is_none() && q.spec.enabled != Some(false) {
                let bytes = q.spec.id.as_bytes();
                if list_len == list_panels.len() || bytes.len() > 64 {
                    return None;
                }
                list_panels[list_len].0[..bytes.len()].copy_from_slice(bytes);
                list_panels[list_len].1 = bytes.len();
                list_len += 1;
            }
        }
        if list_len == 0 {
            return None;
        }
        for k in &tabs.all {
            let Some((kp, kid)) = split_panel_key(k) else { continue };
            if kp != plugin || c.panels.iter().any(|q| q.f("list").is_none() && q.spec.id == kid) {
                continue;
            }
            if open_len == open_buf.len() {
                return None;
            }
            open_buf[open_len] = kid;
            open_len += 1;
        }
    }
    let surface_ver = owner.half.surface_version(Some(script));
    let mut h = std::hash::DefaultHasher::new();
    (surface_ver, &open_buf[..open_len]).hash(&mut h);
    let asked = h.finish();
    let map = plugins.panel_listed.borrow();
    for (buf, len) in &list_panels[..list_len] {
        let Ok(panel_id) = std::str::from_utf8(&buf[..*len]) else { continue };
        let lookup: &(dyn ListedKeyRef + '_) = &(plugin, panel_id, view_sid);
        let Some(entry) = map.get(lookup) else { continue };
        if entry.asked != asked || deps_may_reenter(&entry.reads) {
            continue;
        }
        if stamp_surface_deps(app, plugins, &entry.reads) == entry.read
            && entry.tabs.iter().any(|t| t.instance == id && t.pinned != Some(true))
        {
            let cacheable = entry.reads.iter().all(dep_covered_by_vis_stamp);
            return Some(ListedKeyKind::CachedInstanceNonBrowser {
                plugin_idx,
                surface_ver,
                cacheable,
            });
        }
    }
    None
}

/// Resolves visible browser tabs across open panes (`Side`, `Split`, `Bottom`) without calling
/// `resolve_side_region()` / `surfaces_version_for()` when every open pane that could display a
/// browser tab (or `ui.browserSurface`) has an unambiguous listed active tab. Returns `None` for
/// fallback selection, dynamic `enabled` predicates, pinned instance tabs, cache misses, or active
/// MCP tool calls so the caller falls back to `resolve_side_region()`.
pub(in super::super) fn try_fast_visible_pane_tabs(
    app: &App,
    side_is_open: bool,
    bottom_is_open: bool,
) -> Option<FastVisibleTabs> {
    let (Some(sid), Some(view_sid)) = (app.panel_session_id(), app.active_session_id()) else {
        return Some(FastVisibleTabs::new(true));
    };
    let browser = Tracked::untracked(&app.workspace_panes.browser);
    let host = &browser.host;
    let side = app.kernel.slots.untracked(&crate::panels::SIDE);
    let panel_surfaces = browser.panel_surfaces.borrow();
    let has_panel_surface = panel_surfaces.keys().any(|(s, _)| s == sid);
    let Some(tabs) = side.sessions.get(sid).map(|st| &st.tab_state.tabs) else {
        return (!has_panel_surface).then(|| FastVisibleTabs::new(true));
    };
    let any_open_browser = SESSION_PANES.iter().any(|&pane| {
        let open = match pane {
            SessionPane::Side | SessionPane::Split => side_is_open,
            SessionPane::Bottom => bottom_is_open,
        };
        open && pane_has_live_browser(app, host, tabs, pane)
    });
    if !has_panel_surface && !any_open_browser {
        return Some(FastVisibleTabs::new(true));
    }
    let plugins = Tracked::untracked(&app.plugins);
    let builtin_browser_ok = plugins.mcp_calls.borrow().is_empty()
        && plugins
            .list
            .iter()
            .any(|p| p.half.is_builtin(PLUGIN) && p.running() && p.adopted_script().is_some());
    let act = tabs.active.as_deref()?;
    let act_kind = classify_listed_key(app, plugins, host, view_sid, act, tabs, builtin_browser_ok)?;
    let act_pane = session_tab_pane(tabs, act);
    let mut out = FastVisibleTabs::new(true);
    out.note_listed_kind(act_kind);

    for pane in SESSION_PANES {
        let pane_open = match pane {
            SessionPane::Side | SessionPane::Split => side_is_open,
            SessionPane::Bottom => bottom_is_open,
        };
        if !pane_open {
            continue;
        }
        if !has_panel_surface && !pane_has_live_browser(app, host, tabs, pane) {
            continue;
        }
        let (pane_key, pane_kind) = if act_pane == pane {
            (act, act_kind)
        } else {
            let sel = tabs.selected.get(&pane)?.as_str();
            if session_tab_pane(tabs, sel) != pane {
                return None;
            }
            let kind = classify_listed_key(app, plugins, host, view_sid, sel, tabs, builtin_browser_ok)?;
            out.note_listed_kind(kind);
            (sel, kind)
        };
        if app.shown_new_tab(sid, pane, Some(pane_key)).is_some() {
            continue;
        }
        if let ListedKeyKind::Browser(id) = pane_kind {
            out.push_unique(Some(pane), id);
        }
        if has_panel_surface
            && let Some((_, drawn)) = panel_surfaces.iter().find(|((s, k), _)| s == sid && k == pane_key)
        {
            for &id in drawn {
                if host.tab(id).is_some() {
                    out.push_unique(None, id);
                }
            }
        }
    }
    Some(out)
}
