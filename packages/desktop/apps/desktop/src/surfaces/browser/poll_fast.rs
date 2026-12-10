//! Read-only version stamps and direct zero-allocation visible-tab resolution for `browser.poll`,
//! keeping unchanged idle frames off `resolve_side_region()` / `surfaces_version_for()` and away
//! from per-frame mutex locks, URL parsing, and tab-strip scans.

use std::cell::Cell;
use std::hash::{Hash, Hasher};

use rune::Tracked;
use rune::time::Instant;

use super::PLUGIN;
use crate::App;
use crate::panels::{SESSION_PANES, SessionPane, SessionTabs, split_panel_key, tabs::session_tab_pane};
use crate::plugin_host::ui::panel_cache::{ListedKeyRef, deps_may_reenter};
use crate::plugin_host::ui::surfaces::stamp_surface_deps;

#[inline]
pub(super) fn cell<T>(t: &Tracked<T>) -> (u64, u64) {
    (Tracked::id(t), Tracked::version(t))
}

#[inline]
fn slot<T: 'static>(app: &App, s: &'static opencode_kernel::Slot<T>) -> (u64, u64) {
    (app.kernel.slots.cell_id(s), app.kernel.slots.version(s))
}

/// Shared O(1) structural inputs read by browser visibility, openers, and dependency version stamps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CoreBrowserStamp {
    browser: (u64, u64),
    side: (u64, u64),
    route: (u64, u64),
    tabs: (u64, u64),
    sessions: (u64, u64),
    launch: (u64, u64),
    checkout: (u64, u64),
}

/// Exact O(1) input snapshot for unambiguous `sync_visible_browser_tabs_inner` fast exits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BrowserVisStamp {
    core: CoreBrowserStamp,
    panel_surfaces_gen: u64,
    settings_screen: (u64, u64),
    plugins: (u64, u64),
    plugin_epoch: u64,
    contrib_epoch: u64,
    flags: u8,
}

/// Exact O(1) input snapshot for `App::sync_browser_openers`.
pub(crate) type OpenersStamp = CoreBrowserStamp;

/// Non-transcript inputs read by `transcript_busy_hash` for browser residency checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TranscriptBusyKey {
    browser: (u64, u64),
    rpc: (u64, u64),
    stops: (u64, u64),
    running: (u64, u64),
    inboxes: (u64, u64),
    starts: (u64, u64),
    source: (u64, u64),
    unsent: (u64, u64),
}

/// Exact input snapshot for `App::tick_browser_residency_at` / `browser_residency_wake_at`
/// when `active_app_reviews` is empty. Uses per-browser-session `transcript_busy_hash` (not
/// coarse `app.transcripts`) and `sessions_structural_version` (not `.cost`) so unrelated token
/// streaming and usage ticks never re-scan browser tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResidencyWakeStamp {
    busy_key: TranscriptBusyKey,
    transcript_busy_hash: u64,
    pending: (u64, u64),
    sessions: (u64, u64),
    connected: bool,
}

/// Exact O(1) input snapshot for `plugin_host::native::browser::version(app)` when
/// `overlay` is `Idle` and `active_app_reviews` is empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BrowserVersionStamp {
    core: CoreBrowserStamp,
    status_seq: u64,
    icons_finished: usize,
    icons_sources_gen: usize,
    cookies_counted: (Option<usize>, Option<usize>),
    github_pr_gen: u64,
    embeds: (u64, u64),
    flags: u8,
}

type ResidencyBusyCache = (TranscriptBusyKey, (u64, u64), bool, u64);

/// Interior-mutable idle poll caches stored on `BrowserVisibilityState` (zero fields on `App`).
#[derive(Clone, Debug, Default)]
pub(crate) struct BrowserPollCache {
    /// `(cell_id, last_raw_ver, effective_ver)` so pure CDP polls/pops never invalidate UI/tab stamps.
    effective_browser_ver: Cell<(u64, u64, u64)>,
    /// Monotonic counter bumped whenever `BrowserPane::panel_surfaces` changes.
    pub(crate) panel_surfaces_gen: Cell<u64>,
    /// Last settled unambiguous visibility stamp (valid only when `CloseSlide::Idle`,
    /// `!side.closing`, and `EMBEDS.entries.is_empty()`).
    pub(crate) vis_stamp: Cell<Option<BrowserVisStamp>>,
    /// Last settled `sync_browser_openers` stamp.
    pub(crate) openers_stamp: Cell<Option<OpenersStamp>>,
    /// Last settled `prune_browser_unseen` stamp (used only when `hard_hidden` and `!unseen.is_empty()`).
    pub(crate) unseen_stamp: Cell<Option<BrowserVisStamp>>,
    /// Cached `(stamp, earliest_wake)` shared by `tick_browser_residency_at` and `browser_residency_wake_at`.
    pub(crate) residency_wake: Cell<Option<(ResidencyWakeStamp, Option<Instant>)>>,
    /// Cached `(busy_key, transcripts_cell, any_inactive, hash)` so idle frames and the
    /// `tick_browser_residency_at` -> `browser_residency_wake_at` pair are O(1).
    pub(crate) residency_transcript_busy: Cell<Option<ResidencyBusyCache>>,
    /// Cached `(stamp, hash)` for `plugin_host::native::browser::version(app)`.
    pub(crate) dep_version: Cell<Option<(BrowserVersionStamp, u64)>>,
}

impl BrowserPollCache {
    pub(crate) fn bump_panel_surfaces(&self) {
        self.panel_surfaces_gen.set(self.panel_surfaces_gen.get().wrapping_add(1));
        self.vis_stamp.set(None);
    }
}

/// Effective `(cell_id, version)` for `app.workspace_panes.browser`, absorbing pure CDP
/// dequeue/poll version bumps that mutated zero visible UI or tab metadata.
#[inline]
pub(crate) fn effective_browser_cell(app: &App) -> (u64, u64) {
    let (id, raw) = cell(&app.workspace_panes.browser);
    let slot = &Tracked::untracked(&app.workspace_panes.browser).visibility.cache.effective_browser_ver;
    let (cid, last_raw, eff) = slot.get();
    if cid == id && last_raw == raw {
        (id, eff)
    } else {
        slot.set((id, raw, raw));
        (id, raw)
    }
}

/// Absorbs a `Tracked<BrowserPane>` version bump caused strictly by a CDP-only operation
/// (`poll_slice` with zero non-CDP mutations, or `pop_cdp_event`), preserving any earlier
/// unabsorbed mutation between `last_raw` and `pre_ver`.
#[inline]
pub(crate) fn absorb_cdp_only_bump(app: &App, pre_ver: u64, post_ver: u64) {
    if pre_ver == post_ver {
        return;
    }
    let id = Tracked::id(&app.workspace_panes.browser);
    let slot = &Tracked::untracked(&app.workspace_panes.browser).visibility.cache.effective_browser_ver;
    let (cid, last_raw, eff) = slot.get();
    let base_eff = if cid == id && last_raw == pre_ver { eff } else { pre_ver };
    slot.set((id, post_ver, base_eff));
}

#[inline]
fn core_stamp(app: &App) -> CoreBrowserStamp {
    CoreBrowserStamp {
        browser: effective_browser_cell(app),
        side: crate::panels::structural_version(app),
        route: cell(&app.route),
        tabs: cell(&app.tabs),
        sessions: crate::session_cost::sessions_structural_version(app),
        launch: cell(&app.launch),
        checkout: cell(app.checkout.tracked()),
    }
}

pub(crate) fn vis_stamp(app: &App) -> BrowserVisStamp {
    let browser = Tracked::untracked(&app.workspace_panes.browser);
    let plugins = Tracked::untracked(&app.plugins);
    let flags = u8::from(app.window.hidden)
        | (u8::from(app.narrow()) << 1)
        | (u8::from(Tracked::untracked(&app.settings).shared_side_panel) << 2)
        | (u8::from(plugins.mcp_calls.borrow().is_empty()) << 3);
    BrowserVisStamp {
        core: core_stamp(app),
        panel_surfaces_gen: browser.visibility.cache.panel_surfaces_gen.get(),
        settings_screen: slot(app, &crate::settings::SETTINGS_SCREEN),
        plugins: cell(&app.plugins),
        plugin_epoch: crate::plugin_host::epoch(),
        contrib_epoch: crate::plugin_host::contrib::epoch(),
        flags,
    }
}

pub(crate) fn openers_stamp(app: &App) -> OpenersStamp {
    core_stamp(app)
}

fn transcript_busy_hash(app: &App, busy_key: TranscriptBusyKey) -> u64 {
    let browser = Tracked::untracked(&app.workspace_panes.browser);
    let cache = &browser.visibility.cache.residency_transcript_busy;
    let transcripts_cell = cell(&app.transcripts);
    let host = &browser.host;
    let tab_inactive = |id: u64| host.tab(id).is_some_and(|t| t.residency().inactive_since().is_some());
    if let Some((prev_key, prev_t, prev_inactive, prev_hash)) = cache.get()
        && prev_key == busy_key
    {
        if prev_t == transcripts_cell {
            return prev_hash;
        }
        if !prev_inactive {
            cache.set(Some((busy_key, transcripts_cell, false, prev_hash)));
            return prev_hash;
        }
        if prev_t.0 == transcripts_cell.0
            && let Some(ids) = app.transcript_edits.edited_sessions(transcripts_cell.0, prev_t.1, transcripts_cell.1)
        {
            let rpc = app.kernel.slots.untracked(&super::rpc::BROWSER_RPC);
            let touches_inactive = ids.iter().any(|&sid| {
                browser.session_tabs.get(sid).is_some_and(|tids| tids.iter().copied().any(tab_inactive))
                    || rpc.has_wire_tab_for(sid, tab_inactive)
            });
            if !touches_inactive {
                cache.set(Some((busy_key, transcripts_cell, true, prev_hash)));
                return prev_hash;
            }
        }
    }
    let any_inactive = host.tabs().iter().any(|t| t.residency().inactive_since().is_some());
    if !any_inactive {
        cache.set(Some((busy_key, transcripts_cell, false, 0)));
        return 0;
    }
    fn hash_one(v: impl Hash) -> u64 {
        let mut h = std::hash::DefaultHasher::new();
        v.hash(&mut h);
        h.finish()
    }
    let (mut owner_xor, mut owner_cnt) = (0u64, 0u32);
    for (sid, tids) in &browser.session_tabs {
        if tids.iter().copied().any(tab_inactive) && app.session_busy(sid) {
            owner_xor ^= hash_one(sid.as_str());
            owner_cnt = owner_cnt.wrapping_add(1);
        }
    }
    let (rpc_xor, rpc_cnt) = app.kernel.slots.untracked(&super::rpc::BROWSER_RPC).busy_wire_summary(app, tab_inactive);
    let out = hash_one((owner_xor, owner_cnt, rpc_xor, rpc_cnt));
    cache.set(Some((busy_key, transcripts_cell, true, out)));
    out
}

pub(crate) fn residency_wake_stamp(app: &App, connected: bool) -> ResidencyWakeStamp {
    let busy_key = TranscriptBusyKey {
        browser: effective_browser_cell(app),
        rpc: slot(app, &super::rpc::BROWSER_RPC),
        stops: cell(&app.stops),
        running: cell(&app.running),
        inboxes: cell(&app.inboxes),
        starts: cell(&app.queue.starts),
        source: cell(&app.source),
        unsent: cell(&app.unsent),
    };
    ResidencyWakeStamp {
        busy_key,
        transcript_busy_hash: transcript_busy_hash(app, busy_key),
        pending: cell(&app.pending),
        sessions: crate::session_cost::sessions_structural_version(app),
        connected,
    }
}

pub(crate) fn browser_version_stamp(app: &App, github_pr_gen: u64, browser_editor_focused: bool) -> BrowserVersionStamp {
    let browser = Tracked::untracked(&app.workspace_panes.browser);
    let flags = u8::from(Tracked::untracked(&app.composer).focused)
        | (u8::from(browser_editor_focused) << 1);
    BrowserVersionStamp {
        core: core_stamp(app),
        status_seq: browser.host.status_seq(),
        icons_finished: browser.app_icons.finished(),
        icons_sources_gen: browser.app_icons.sources.generation(),
        cookies_counted: browser.cookies.counted(),
        github_pr_gen,
        embeds: slot(app, &crate::plugin_host::native::embeds::EMBEDS),
        flags,
    }
}

/// Inline small-buffer result from [`try_fast_visible_pane_tabs`] (zero heap allocations for the
/// common case of at most 3 visible browser tabs across `Side`, `Split`, and `Bottom`).
pub(super) struct FastVisibleTabs {
    buf: [(Option<SessionPane>, u64); 3],
    len: usize,
    extra: Vec<(Option<SessionPane>, u64)>,
    pub(super) cacheable: bool,
}

impl FastVisibleTabs {
    fn new(cacheable: bool) -> Self {
        Self { buf: [(None, 0); 3], len: 0, extra: Vec::new(), cacheable }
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

    pub(super) fn iter(&self) -> impl Iterator<Item = (Option<SessionPane>, u64)> + Clone + '_ {
        self.buf[..self.len].iter().copied().chain(self.extra.iter().copied())
    }

    pub(super) fn into_vec(self) -> Vec<(Option<SessionPane>, u64)> {
        let mut out = Vec::with_capacity(self.len + self.extra.len());
        out.extend_from_slice(&self.buf[..self.len]);
        out.extend(self.extra);
        out
    }
}

/// Refreshes `pane_viewports` via interior mutability and returns `true` when visibility state
/// is completely unchanged (read-only fast exit, zero `Tracked<BrowserPane>` write).
pub(super) fn refresh_viewports_and_match_track<I>(
    app: &App,
    panes: super::poll::OpenPanes,
    side_closing: bool,
    current: I,
) -> bool
where
    I: Iterator<Item = (Option<SessionPane>, u64)> + Clone,
{
    let browser = Tracked::untracked(&app.workspace_panes.browser);
    let host_vis = browser.host.visible_tabs();
    let mut vps = browser.visibility.pane_viewports.get();
    let mut updated = false;
    if let super::poll::PaneTrack::Observed { visible_panes, .. } = &browser.visibility.track {
        for &(p, id) in visible_panes {
            let slot_idx = super::poll::pane_index(p);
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
            let slot_idx = super::poll::pane_index(p);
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
        super::poll::PaneTrack::Observed { session_id: ps, panes: pp, visible: pv, visible_panes: pvp }
            if ps.as_deref() == sid
                && *pp == panes
                && pv.iter().copied().eq(current.clone().map(|(_, id)| id))
                && pvp.iter().copied().eq(current.clone().filter_map(|(p, id)| p.map(|p| (p, id))))
    );
    matches!(vis.slide, super::poll::CloseSlide::Idle)
        && !side_closing
        && same_track
        && host_vis.iter().copied().eq(current.map(|(_, id)| id))
}

#[derive(Clone, Copy)]
enum ListedKeyKind {
    Browser(u64),
    StaticNonBrowser,
    CachedInstanceNonBrowser,
}

fn live_browser_tab_id(
    app: &App,
    host: &browser_pane::BrowserHost,
    key: &str,
) -> Option<u64> {
    let (plugin, tid) = split_panel_key(key)?;
    if plugin != PLUGIN {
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
    let owner = plugins.list.iter().find(|p| p.manifest.id == plugin && p.running())?;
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
    let mut h = std::hash::DefaultHasher::new();
    (owner.half.surface_version(Some(script)), &open_buf[..open_len]).hash(&mut h);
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
            return Some(ListedKeyKind::CachedInstanceNonBrowser);
        }
    }
    None
}

/// Resolves visible browser tabs across open panes (`Side`, `Split`, `Bottom`) without calling
/// `resolve_side_region()` / `surfaces_version_for()` when every open pane that could display a
/// browser tab (or `ui.browserSurface`) has an unambiguous listed active tab. Returns `None` for
/// fallback selection, dynamic `enabled` predicates, pinned instance tabs, cache misses, or active
/// MCP tool calls so the caller falls back to `resolve_side_region()`.
pub(super) fn try_fast_visible_pane_tabs(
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
    let mut out = FastVisibleTabs::new(!matches!(act_kind, ListedKeyKind::CachedInstanceNonBrowser));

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
            if matches!(kind, ListedKeyKind::CachedInstanceNonBrowser) {
                out.cacheable = false;
            }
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

/// O(1) quiescent fast exit at the top of `plugin_host::native::browser::poll`: returns `true`
/// when the browser engine is quiet (disconnected or connected with live tabs), zero pending
/// queues/overlays/devtools/cookie jobs/extension events/previews exist, settled visibility,
/// openers, prompt-UI, viewport, focus, and residency stamps match, and `poll_wake` already
/// covers the earliest pending deadline.
pub(crate) fn is_browser_poll_quiet(app: &App, now: Instant, now_clock: f64) -> bool {
    let b = Tracked::untracked(&app.workspace_panes.browser);
    let host = &b.host;
    let (quiet, connected, ready) = host.quiet_snapshot(now);
    if !quiet
        || !b.devtools.is_empty()
        || !b.cookies.is_idle()
        || (connected && ready && host.engine_cookies() && b.cookies.has_disk_count_active())
        || b.app_icons.has_landed()
        || !b.preview_bindings.is_empty()
        || host.has_preview_fetches()
        || !matches!(b.overlay.state, super::comment::Overlay::Idle)
        || !b.overlay.describe.is_idle()
        || !b.active_app_reviews.borrow().is_empty()
        || !matches!(b.visibility.slide, super::poll::CloseSlide::Idle)
    {
        return false;
    }
    if host.has_unsupported_local_previews()
        || host.has_closed_tabs()
        || host.has_popup_opens()
        || host.has_app_links()
        || host.has_download_only_tabs()
        || host.has_copied_texts()
        || host.has_copied_images()
        || host.has_pending_ext_wakes()
        || host.has_context_menus()
        || host.has_diagnostics()
        || host.has_download_save_requests()
        || host.has_picked()
        || host.has_extension_events()
        || host.has_extension_notification_ops()
        || host.popup_tab_id().is_some()
        || host.popup_needs_focus()
        || host.popup_refocus_page()
    {
        return false;
    }
    if b.site_permissions_version
        != crate::plugin_host::services::store::store_version("browser", "rune.sitePermissions")
    {
        return false;
    }
    if app.kernel.slots.untracked(&super::extensions::BROWSER_EXTENSIONS).has_pending_apply()
        || host.extension_notifications_enabled()
            != Some(crate::notifications::extension_notifications_allowed(app))
        || crate::notifications::has_extension_notifications()
    {
        return false;
    }
    if app.kernel.slots.untracked(&crate::panels::SIDE).closing.session().is_some()
        || !app.kernel.slots.untracked(&crate::plugin_host::native::embeds::EMBEDS).entries.is_empty()
        || !crate::surfaces::files::pdf::is_empty(app)
    {
        return false;
    }
    let vis = vis_stamp(app);
    if b.visibility.cache.vis_stamp.get() != Some(vis)
        || b.visibility.cache.openers_stamp.get() != Some(vis.core)
    {
        return false;
    }
    let hard_hidden = app.is_browser_hard_hidden();
    if !b.unseen_tabs.is_empty() {
        let unseen_quiet = if hard_hidden {
            b.visibility.cache.unseen_stamp.get() == Some(vis)
        } else {
            b.panel_surfaces.borrow().is_empty()
                && matches!(
                    &b.visibility.track,
                    super::poll::PaneTrack::Observed { visible, .. }
                        if !b.unseen_tabs.iter().any(|&id| host.tab(id).is_none() || visible.contains(&id))
                )
        };
        if !unseen_quiet {
            return false;
        }
    }
    let filter_wake = host.filter_gate_deadline();
    if host.tabs().is_empty() {
        let prompts = app.kernel.slots.untracked(&super::prompts::BROWSER_PROMPTS);
        return prompts.visible_tab.is_none()
            && prompts.dialog_target.is_none()
            && prompts.auth_target.is_none()
            && prompts.perm_target.is_none()
            && b.visibility.poll_wake.get().is_settled(now_clock, filter_wake);
    }
    is_live_tabs_poll_quiet(app, b, now, now_clock, connected, hard_hidden, filter_wake)
}

fn is_live_tabs_poll_quiet(
    app: &App,
    b: &super::BrowserPane,
    now: Instant,
    now_clock: f64,
    connected: bool,
    hard_hidden: bool,
    filter_wake: Option<Instant>,
) -> bool {
    let host = &b.host;
    let super::poll::PaneTrack::Observed { visible, visible_panes, .. } = &b.visibility.track else {
        return false;
    };
    let host_vis = host.visible_tabs();
    let vps = b.visibility.pane_viewports.get();
    for &(p, id) in visible_panes {
        if host_vis.contains(&id)
            && let Some(vp) = host.tab(id).and_then(browser_pane::BrowserTab::laid_viewport)
            && vps[super::poll::pane_index(p)] != Some(vp)
        {
            return false;
        }
    }
    if visible.iter().any(|&id| host.tab(id).is_some_and(|t| t.residency().is_hibernated())) {
        return false;
    }
    let (side_open, bottom_open) = (app.side_open(), app.bottom_open());
    let prompt_tab_id = (side_open && !app.narrow()).then(|| app.active_browser_tab_id()).flatten();
    let prompts = app.kernel.slots.untracked(&super::prompts::BROWSER_PROMPTS);
    if prompts.visible_tab != prompt_tab_id {
        return false;
    }
    let (dialog_key, auth_key, perm_key) =
        match prompt_tab_id.and_then(|id| host.tab(id).map(|t| (id, t))) {
            Some((id, t)) => (
                t.prompts.dialog.open().map(|d| (id, d.id)),
                t.prompts.auth.active().map(|c| (id, c.challenge.id)),
                t.prompts.permission.active().map(|q| (id, q.request.id)),
            ),
            None => (None, None, None),
        };
    if prompts.dialog_target != dialog_key
        || prompts.auth_target != auth_key
        || prompts.perm_target != perm_key
    {
        return false;
    }
    if !hard_hidden && (side_open || bottom_open) {
        let focus_id = if side_open { prompt_tab_id } else { app.active_browser_tab_id() };
        if let (Some(sid), Some(id)) = (app.panel_session_id(), focus_id)
            && app
                .kernel
                .slots
                .untracked(&crate::panels::SIDE)
                .sessions
                .get(sid)
                .and_then(|st| {
                    Some(crate::panels::tabs::session_tab_pane(
                        &st.tab_state.tabs,
                        st.tab_state.tabs.active.as_deref()?,
                    ))
                })
                .is_some_and(|pane| super::poll::pane_is_open(pane, side_open, bottom_open))
            && host.tab(id).is_some()
            && host.focused_tab_id() != Some(id)
        {
            return false;
        }
    }
    let (prompts_need_tick, prompts_wake) = host.prompt_tick_or_wake(now);
    if prompts_need_tick {
        return false;
    }
    let residency_wake = if connected && host.engine_tab_hibernation() {
        let stamp = residency_wake_stamp(app, connected);
        match b.visibility.cache.residency_wake.get() {
            Some((prev, wake)) if prev == stamp && wake.is_none_or(|at| now < at) => wake,
            _ => return false,
        }
    } else {
        None
    };
    let earliest = [prompts_wake, filter_wake, residency_wake].into_iter().flatten().min();
    b.visibility.poll_wake.get().is_settled(now_clock, earliest)
}
