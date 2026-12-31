//! Side-strip and `SideState` panel helpers backing [`super::super::host::BrowserSurfaceHost`].

use std::collections::HashSet;
use std::sync::Mutex;

use opencode_kit::servers::ServerKey;
use opencode_ui::palette::Pal;
use rune::{El, Tracked, Tx, col, el, row};
use rustc_hash::FxHashMap;

use crate::App;
use crate::panels::tabs::{
    SessionTabState, append_session_tab, close_session_tab, open_session_tab_after,
    session_tab_pane,
};
use crate::panels::{
    CloseTabGuardEvent, PanelSessionCtx, PanelTabDesc, PanelViewCtx, SESSION_PANES, SIDE,
    SessionPane, SessionSideState, SessionTabs, panel_key, split_panel_key,
};
use crate::plugin_host::Life;

use super::super::host::BrowserPaneTarget;
use super::super::{BrowserPane, PLUGIN};
use super::{from_session_pane, to_session_pane};

/// Window ids (`Tracked::id(&app.plugins)`) with an in-flight one-shot fallback wake queued.
static BROWSER_FALLBACK_WAKE: Mutex<Vec<u64>> = Mutex::new(Vec::new());

struct BrowserFallbackWakeGuard(u64);

impl Drop for BrowserFallbackWakeGuard {
    fn drop(&mut self) {
        let mut pending = BROWSER_FALLBACK_WAKE.lock().unwrap_or_else(|e| e.into_inner());
        pending.retain(|&id| id != self.0);
    }
}

fn schedule_browser_fallback_wake(app: &App) {
    if !crate::headless() || crate::realtime() || crate::flag("--no-plugins") {
        return;
    }
    let plugins = Tracked::untracked(&app.plugins);
    if plugins.is_disabled(PLUGIN) {
        return;
    }
    let can_wake = match plugins.find(PLUGIN).map(|i| &plugins.list[i]) {
        Some(p) => matches!(p.life, Life::Dormant),
        None => plugins.is_deferred(PLUGIN),
    };
    if !can_wake {
        return;
    }
    let win = Tracked::id(&app.plugins);
    {
        let mut pending = BROWSER_FALLBACK_WAKE.lock().unwrap_or_else(|e| e.into_inner());
        if pending.contains(&win) {
            return;
        }
        pending.push(win);
    }
    let guard = BrowserFallbackWakeGuard(win);
    app.later(Box::new(move |app: &mut App, _: &mut Tx| {
        let _guard = guard;
        let _ = crate::plugin_host::ensure_plugin_running(app, PLUGIN);
    }));
}

fn browser_toolbar_skeleton(p: &Pal) -> El {
    let pill = |key: &'static str| {
        el().key(key).w(24.0).h(24.0).radius(6.0).fill(p.layer2).a11y_hidden()
    };
    col()
        .key("browser-fallback-bar-frame")
        .w_full()
        .child(
            row()
                .key("browser-fallback-bar")
                .w_full()
                .h(35.0)
                .px(12.0)
                .gap(8.0)
                .center_y()
                .fill(p.bg_base)
                .child(
                    row()
                        .gap(4.0)
                        .center_y()
                        .child(pill("browser-fallback-back"))
                        .child(pill("browser-fallback-forward"))
                        .child(pill("browser-fallback-reload")),
                )
                .child(
                    el().key("browser-fallback-address")
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .h(24.0)
                        .radius(6.0)
                        .fill(p.layer2)
                        .a11y_hidden(),
                )
                .child(pill("browser-fallback-options")),
        )
        .child(el().w_full().h(1.0).fill(p.border_muted).a11y_hidden())
}

impl App {
    /// Whether the native pre-boot browser panel fallback should answer for `"browser"`.
    /// Subscribes to `self.plugins` while active so `view_app` and `resolve_side_region`
    /// re-render as soon as `"browser"` finishes booting or is disabled.
    pub(crate) fn browser_panel_fallback_active(&self) -> bool {
        if crate::flag("--no-plugins") {
            return false;
        }
        let plugins = Tracked::untracked(&self.plugins);
        if plugins.is_disabled(PLUGIN) {
            return false;
        }
        let pending = match plugins.find(PLUGIN).map(|i| &plugins.list[i]) {
            Some(p) => {
                !p.running() && matches!(p.life, Life::Discovered | Life::Dormant | Life::Loading)
            }
            None => plugins.is_deferred(PLUGIN),
        };
        if !pending {
            return false;
        }
        let _ = &*self.plugins;
        true
    }

    /// Builds `PanelTabDesc` entries directly from `BrowserHost` while `"browser"` has not yet
    /// finished booting, using the globe icon and `BrowserTab::label()` (which may briefly show
    /// the full bare URL until `"browser"` boots and applies `tabs.js` display-host formatting).
    pub(crate) fn browser_fallback_panel_list(&self, ctx: &PanelSessionCtx<'_>) -> Vec<PanelTabDesc> {
        let host = &self.workspace_panes.browser.host;
        ctx.open_ids
            .iter()
            .map(|id| {
                let title: String = match id
                    .parse::<u64>()
                    .ok()
                    .and_then(|tab_id| host.tab(tab_id).map(|tab| (tab_id, tab)))
                {
                    Some((tab_id, _)) if self.browser_tab_unnamed(tab_id) => {
                        opencode_i18n::t!("plugin.browser.tab.new").into()
                    }
                    Some((_, tab)) => tab.label(),
                    None => opencode_i18n::t!("plugin.browser.tab.title").into(),
                };
                PanelTabDesc::new(id.as_str(), title)
                    .icon(&rune_theme_opencode::icons::GLOBE)
                    .group(PLUGIN)
                    .fallback()
            })
            .collect()
    }

    /// Renders a lightweight 36 pt toolbar skeleton above the real native browser surface while
    /// `"browser"` boots, queueing a one-shot wake on non-realtime headless multi-frame runs.
    pub(crate) fn browser_fallback_panel_render(&self, p: &Pal, ctx: &PanelViewCtx<'_>) -> El {
        if ctx.visible {
            schedule_browser_fallback_wake(self);
        }
        let _panel_slot =
            super::super::view::begin_panel_render(from_session_pane(ctx.pane), ctx.mobile);
        let surface_id =
            super::super::view::surface_instance_id(0, PLUGIN, "", Some("browser-page"));
        let surface = ctx
            .tab
            .id
            .parse::<u64>()
            .ok()
            .and_then(|tab_id| {
                super::super::view::surface(self, p, surface_id, tab_id, ctx.env_scale)
            })
            .unwrap_or_else(|| col().key("browser-no-page").grow(1.0).w_full());
        let toolbar = (!self.browser_unsupported()).then(|| browser_toolbar_skeleton(p));
        col()
            .key("browser-fallback-pane")
            .w_full()
            .h_full()
            .fill(p.bg_base)
            .children(toolbar)
            .child(
                col()
                    .key("panel-body")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .clip_soft(0.0)
                    .child(surface),
            )
    }
}

#[inline]
fn pane_is_open(pane: SessionPane, side_open: bool, bottom_open: bool) -> bool {
    match pane {
        SessionPane::Side | SessionPane::Split => side_open,
        SessionPane::Bottom => bottom_open,
    }
}

fn session_side_needs_close(st: &SessionSideState, key: &str) -> bool {
    let t = &st.tab_state.tabs;
    if t.all.iter().any(|k| k == key)
        || t.active.as_deref() == Some(key)
        || st.tab_state.preview.as_deref() == Some(key)
        || (t.all.is_empty() && st.visibility.open())
        || t.panes.iter().any(|(k, &p)| p == SessionPane::Side || !t.all.iter().any(|a| a == k))
    {
        return true;
    }
    let active_pane = t.active.as_deref().map(|a| session_tab_pane(t, a));
    SESSION_PANES.into_iter().any(|pane| {
        let cur = t.selected.get(&pane).map(String::as_str);
        if Some(pane) == active_pane {
            cur != t.active.as_deref()
        } else {
            match cur {
                Some(s) => session_tab_pane(t, s) != pane,
                None => {
                    pane != SessionPane::Side
                        && t.all.iter().any(|k| session_tab_pane(t, k) == pane)
                }
            }
        }
    })
}

fn close_empty_side_tab(st: &mut SessionSideState, key: &str) {
    st.tab_state = close_session_tab(&st.tab_state, key);
    if st.tab_state.tabs.all.is_empty() {
        st.visibility.step(false);
    }
}

#[inline]
fn parse_browser_tab_key(key: &str) -> Option<u64> {
    key.strip_prefix(PLUGIN)
        .and_then(|rest| rest.strip_prefix(':'))
        .and_then(|raw| raw.parse::<u64>().ok())
}

#[inline]
fn is_browser_tab_key(key: &str, tab_id: u64) -> bool {
    parse_browser_tab_key(key) == Some(tab_id)
}

fn tab_state_has_browser_key(tab_state: &SessionTabState, tab_id: u64) -> bool {
    let t = &tab_state.tabs;
    t.all.iter().any(|k| is_browser_tab_key(k, tab_id))
        || t.active.as_deref().is_some_and(|k| is_browser_tab_key(k, tab_id))
        || t.selected.values().any(|k| is_browser_tab_key(k, tab_id))
        || t.panes.keys().any(|k| is_browser_tab_key(k, tab_id))
        || tab_state.preview.as_deref().is_some_and(|k| is_browser_tab_key(k, tab_id))
}

pub(super) fn active_side_tab_pane(
    app: &App,
    sid: &str,
    tracked: bool,
) -> Option<BrowserPaneTarget> {
    let side = if tracked {
        app.kernel.slots.get(&SIDE)
    } else {
        app.kernel.slots.untracked(&SIDE)
    };
    let st = side.sessions.get(sid)?;
    let act = st.tab_state.tabs.active.as_deref()?;
    Some(from_session_pane(session_tab_pane(&st.tab_state.tabs, act)))
}

pub(super) fn append_off_checkout_side_tab(app: &mut App, server: &ServerKey, sid: &str, key: &str) {
    let strip = crate::session_state::tab_root_of(app, server, sid).into_owned();
    let side = app.kernel.slots.get_mut(&SIDE);
    let st = side.sessions.entry(strip).or_default();
    if !st.tab_state.tabs.all.iter().any(|k| k == key) {
        st.tab_state.tabs.all.push(key.to_owned());
    }
}

pub(super) fn close_browser_strip_tab_and_forget(
    app: &mut App,
    server: &ServerKey,
    sid: &str,
    tab_id: u64,
    routed: bool,
    tx: &mut Tx,
) {
    let (composer, side) = (app.composer.focused, app.kernel.slots.get(&SIDE).focus.mode());
    let key = panel_key(PLUGIN, &tab_id.to_string());
    let was_side = routed && app.side_open();
    let was_bottom = routed && app.bottom_open();
    if routed {
        app.close_side_tab(&key, tx);
    } else if *server == *crate::servers::runtime::active(app) {
        close_empty_side_tab(app.session_side_mut(sid), &key);
    } else {
        let root = crate::session_state::tab_root_of(app, server, sid).into_owned();
        if app
            .kernel
            .slots
            .try_untracked(&SIDE)
            .and_then(|s| s.sessions.get(&root))
            .is_some_and(|st| session_side_needs_close(st, &key))
            && let Some(st) = app.kernel.slots.get_mut(&SIDE).sessions.get_mut(&root)
        {
            close_empty_side_tab(st, &key);
        }
    }
    super::super::openers::forget_browser_tab(app, tab_id);
    app.composer.focused = composer;
    if (was_side && !app.side_open()) || (was_bottom && !app.bottom_open()) {
        let s = app.kernel.slots.get_mut(&SIDE);
        if side.is_focused() {
            s.focus.blur();
        }
        s.close_guard.step(CloseTabGuardEvent::Emptied { now: tx.clock() });
    } else if app.kernel.slots.untracked(&SIDE).focus.mode() != side {
        app.kernel.slots.get_mut(&SIDE).focus.restore(side);
    }
}

pub(super) fn remove_browser_tab_from_strips(app: &mut App, root: &str, key: &str) {
    let has_key = |st: &SessionSideState| st.tab_state.tabs.all.iter().any(|k| k == key);
    if !app.kernel.slots.try_untracked(&SIDE).is_some_and(|side| {
        side.sessions.get(root).is_some_and(has_key) || side.sessions.values().any(has_key)
    }) {
        return;
    }
    let side = app.kernel.slots.get_mut(&SIDE);
    let mut pruned = false;
    if let Some(st) = side.sessions.get_mut(root)
        && has_key(st)
    {
        close_empty_side_tab(st, key);
        pruned = true;
    }
    if !pruned {
        for st in side.sessions.values_mut() {
            if has_key(st) {
                close_empty_side_tab(st, key);
            }
        }
    }
}

pub(super) fn remove_browser_tab_from_session_strip(
    app: &mut App,
    server: &ServerKey,
    sid: &str,
    key: &str,
) {
    if *server == *crate::servers::runtime::active(app) {
        close_empty_side_tab(app.session_side_mut(sid), key);
    } else {
        let root = crate::session_state::tab_root_of(app, server, sid).into_owned();
        if app
            .kernel
            .slots
            .try_untracked(&SIDE)
            .and_then(|s| s.sessions.get(&root))
            .is_some_and(|st| session_side_needs_close(st, key))
            && let Some(st) = app.kernel.slots.get_mut(&SIDE).sessions.get_mut(&root)
        {
            close_empty_side_tab(st, key);
        }
    }
}

pub(super) fn session_strip_browser_ids_and_pane(
    app: &mut App,
    sid: &str,
    opener_key: &str,
) -> (Vec<u64>, Option<BrowserPaneTarget>) {
    let st = app.session_side_mut(sid);
    let ids: Vec<u64> = st
        .tab_state
        .tabs
        .all
        .iter()
        .filter_map(|k| {
            let (plug, local) = split_panel_key(k)?;
            (plug == PLUGIN).then(|| local.parse::<u64>().ok()).flatten()
        })
        .collect();
    let pane = st
        .tab_state
        .tabs
        .all
        .iter()
        .any(|k| k == opener_key)
        .then(|| from_session_pane(session_tab_pane(&st.tab_state.tabs, opener_key)));
    (ids, pane)
}

pub(super) fn insert_strip_tab_beside(
    app: &mut App,
    strip: &str,
    sid: &str,
    key: &str,
    after_key: &str,
    target_pane: BrowserPaneTarget,
    front: bool,
) {
    let pane = to_session_pane(target_pane);
    if front {
        let shared = app.settings.shared_side_panel;
        let side = app.kernel.slots.get_mut(&SIDE);
        let st = side.sessions.entry(strip.to_owned()).or_default();
        st.tab_state =
            open_session_tab_after(&st.tab_state, key, &HashSet::new(), Some(after_key), Some(pane));
        if pane == SessionPane::Bottom {
            st.bottom_open = true;
        } else {
            st.visibility.step(true);
            if shared {
                side.shared_open = Some(true);
            }
        }
        side.focus.focus();
        side.active_pane_focus = pane;
    } else {
        let st = app.session_side_mut(sid);
        st.tab_state.tabs = append_session_tab(&st.tab_state.tabs, key, Some(after_key));
    }
}

pub(super) fn find_missing_strip_browser_tabs(
    app: &App,
    sid: &str,
    route_srv: &ServerKey,
) -> Vec<(u64, Option<u64>)> {
    {
        let browser = Tracked::untracked(&app.workspace_panes.browser);
        let side = app.kernel.slots.get(&SIDE);
        let stored = side.sessions.get(sid).map(|st| &st.tab_state.tabs.all);
        let any_missing = browser.session_tabs.iter().any(|((owner_srv, owner_sid), ids)| {
            owner_srv == route_srv
                && app.panel_root(owner_sid) == sid
                && ids.iter().any(|&id| {
                    !browser.closing_tabs.contains(&id)
                        && browser.host.tab(id).is_some()
                        && !stored.is_some_and(|all| {
                            all.iter().any(|k| {
                                split_panel_key(k).is_some_and(|(p, tid)| {
                                    p == PLUGIN
                                        && tid.bytes().all(|b| b.is_ascii_digit())
                                        && (tid == "0" || !tid.starts_with('0'))
                                        && tid.parse::<u64>() == Ok(id)
                                })
                            })
                        })
                })
        });
        if !any_missing {
            return Vec::new();
        }
    }
    let browser = &app.workspace_panes.browser;
    let side = app.kernel.slots.get(&SIDE);
    let stored = side.sessions.get(sid).map(|st| &st.tab_state.tabs.all);
    let mut owners: Vec<(&str, &[u64])> = browser
        .session_tabs
        .iter()
        .filter(|((owner_srv, owner_sid), _)| owner_srv == route_srv && app.panel_root(owner_sid) == sid)
        .map(|((_, owner_sid), ids)| (owner_sid.as_str(), ids.as_slice()))
        .collect();
    owners.sort_unstable_by_key(|(owner_sid, _)| *owner_sid);
    let mut missing = Vec::new();
    for (_, ids) in owners {
        let live_ids: Vec<u64> = ids
            .iter()
            .copied()
            .filter(|id| !browser.closing_tabs.contains(id) && browser.host.tab(*id).is_some())
            .collect();
        for (idx, &id) in live_ids.iter().enumerate() {
            if !stored.is_some_and(|all| all.contains(&panel_key(PLUGIN, &id.to_string()))) {
                missing.push((id, idx.checked_sub(1).and_then(|prev| live_ids.get(prev).copied())));
            }
        }
    }
    missing
}

pub(super) fn append_strip_tabs(app: &mut App, sid: &str, items: &[(u64, Option<u64>)]) {
    let st = app.session_side_mut(sid);
    for &(id, after) in items {
        let key = panel_key(PLUGIN, &id.to_string());
        let after_key = after.map(|prev| panel_key(PLUGIN, &prev.to_string()));
        st.tab_state.tabs = append_session_tab(&st.tab_state.tabs, &key, after_key.as_deref());
    }
}

pub(super) fn is_strip_tab_not_covered_by_new_tab(app: &App, sid: &str, key: &str) -> bool {
    let Some(pane) = app
        .kernel
        .slots
        .get(&SIDE)
        .sessions
        .get(sid)
        .map(|st| session_tab_pane(&st.tab_state.tabs, key))
    else {
        return false;
    };
    app.shown_new_tab(sid, pane, Some(key)).is_none()
}

pub(super) fn is_tab_selected_in_open_pane(
    app: &App,
    browser: &BrowserPane,
    tab_id: u64,
    side_open: bool,
    bottom_open: bool,
    sid: &str,
) -> bool {
    let side = app.kernel.slots.untracked(&SIDE);
    let Some(tabs) = side.sessions.get(sid).map(|st| &st.tab_state.tabs) else {
        return false;
    };
    let panel_surfaces = browser.panel_surfaces.borrow();
    let matches_key = |key: &str| -> bool {
        if !app.side_tab_on_active_server(key) {
            return false;
        }
        if let Some((plugin, tid)) = split_panel_key(key)
            && plugin == PLUGIN
            && tid.parse::<u64>().ok() == Some(tab_id)
        {
            return true;
        }
        !panel_surfaces.is_empty()
            && panel_surfaces
                .iter()
                .any(|((s, k), ids)| s == sid && k == key && ids.contains(&tab_id))
    };
    if let Some(act) = tabs.active.as_deref() {
        let act_pane = session_tab_pane(tabs, act);
        if pane_is_open(act_pane, side_open, bottom_open) && matches_key(act) {
            return true;
        }
    }
    for pane in SESSION_PANES {
        if pane_is_open(pane, side_open, bottom_open)
            && let Some(sel) = tabs.selected.get(&pane)
            && session_tab_pane(tabs, sel) == pane
            && matches_key(sel)
        {
            return true;
        }
    }
    false
}

pub(super) fn resolved_open_pane_tabs(
    app: &App,
    side_open: bool,
    bottom_open: bool,
) -> Option<(String, Vec<(BrowserPaneTarget, String)>)> {
    let reg = app.resolve_side_region()?;
    let side = app.kernel.slots.get(&SIDE);
    let tabs = if let Some(st) = side.sessions.get(&reg.session_id) {
        &st.tab_state.tabs
    } else {
        SessionTabs::empty()
    };
    let mut out = Vec::new();
    for pane in SESSION_PANES {
        if !pane_is_open(pane, side_open, bottom_open) {
            continue;
        }
        let Some(key) = reg.pane_active(pane, tabs) else {
            continue;
        };
        if app.shown_new_tab(&reg.session_id, pane, Some(&key)).is_some() {
            continue;
        }
        out.push((from_session_pane(pane), key));
    }
    Some((reg.session_id.clone(), out))
}

pub(super) fn closing_held_browser_tab_ids(app: &App, sid: &str) -> Vec<(BrowserPaneTarget, u64)> {
    let side = app.kernel.slots.get(&SIDE);
    let mut out = Vec::new();
    for pane in SESSION_PANES {
        if let Some(entry) = side.closing.held(sid, pane)
            && entry.plugin == PLUGIN
            && let Ok(id) = entry.tab.id.parse::<u64>()
        {
            out.push((from_session_pane(pane), id));
        }
    }
    out
}

pub(super) fn strip_session_for_browser_tab(
    app: &App,
    owner_srv: &ServerKey,
    owner_sid: &str,
    strip_hint: Option<&str>,
    tab_id: u64,
) -> Option<String> {
    let side = app.kernel.slots.untracked(&SIDE);
    if let Some(hint) = strip_hint
        && side.sessions.get(hint).is_some_and(|st| tab_state_has_browser_key(&st.tab_state, tab_id))
    {
        return Some(hint.to_owned());
    }
    let root_cow = if *owner_srv == *crate::servers::runtime::active(app) {
        std::borrow::Cow::Borrowed(app.panel_root(owner_sid))
    } else {
        crate::session_state::tab_root_of(app, owner_srv, owner_sid)
    };
    let root = root_cow.as_ref();
    if side.sessions.get(root).is_some_and(|st| tab_state_has_browser_key(&st.tab_state, tab_id)) {
        return Some(root.to_owned());
    }
    if owner_sid != root
        && side
            .sessions
            .get(owner_sid)
            .is_some_and(|st| tab_state_has_browser_key(&st.tab_state, tab_id))
    {
        return Some(owner_sid.to_owned());
    }
    let mut sids: Vec<&str> = side.sessions.keys().map(String::as_str).collect();
    sids.sort_unstable();
    sids.into_iter()
        .find(|&sid| tab_state_has_browser_key(&side.sessions[sid].tab_state, tab_id))
        .map(str::to_owned)
}

pub(super) fn strip_has_browser_tab_untracked(app: &App, strip_sid: &str, tab_id: u64) -> bool {
    app.kernel
        .slots
        .untracked(&SIDE)
        .sessions
        .get(strip_sid)
        .is_some_and(|st| tab_state_has_browser_key(&st.tab_state, tab_id))
}

pub(super) fn build_browser_strip_map(app: &App) -> FxHashMap<u64, String> {
    let side = app.kernel.slots.untracked(&SIDE);
    let mut sids: Vec<&str> = side.sessions.keys().map(String::as_str).collect();
    sids.sort_unstable();
    let mut map = FxHashMap::default();
    for sid in sids {
        let st = &side.sessions[sid];
        let t = &st.tab_state.tabs;
        let keys = t
            .all
            .iter()
            .map(String::as_str)
            .chain(t.active.as_deref())
            .chain(t.selected.values().map(String::as_str))
            .chain(t.panes.keys().map(String::as_str))
            .chain(st.tab_state.preview.as_deref());
        for key in keys {
            if let Some(id) = parse_browser_tab_key(key) {
                map.entry(id).or_insert_with(|| sid.to_owned());
            }
        }
    }
    map
}