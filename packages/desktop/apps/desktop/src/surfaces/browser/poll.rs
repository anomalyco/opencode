//! The browser's part of every poll (`App::poll_browser`): the engine's messages, the tabs it
//! closed, popups and app-link reviews, multi-pane visibility sync, and the settings it reloads.

use std::cell::RefCell;
use std::time::Duration;

use rune::Tx;
use rune::time::Instant;

use super::PLUGIN;
use crate::App;
use crate::panels::{SESSION_PANES, SessionPane, SessionTabs, panel_key, split_panel_key};

/// Grace window matching `features/panels/src/view/mod.rs::CLOSE_FADE` (400 ms) so closing
/// the side or bottom pane keeps its retained frame visible while sliding out instead of
/// flashing blank on `surface.clear()`.
const CLOSE_SLIDE_GRACE: Duration = Duration::from_millis(420);

thread_local! {
    /// Buffered `tab_id`s emitted by `ui.browserSurface` during an executing `panels::render` call.
    static RENDERING_SURFACES: RefCell<Option<Vec<u64>>> = const { RefCell::new(None) };
}

/// RAII guard buffering `ui.browserSurface` renders during one `panels::render` call so
/// memo-cache hits leave `BrowserPane::panel_surfaces` untouched.
pub struct PanelSurfaceGuard {
    /// `Some(prev)` while active; `None` once `finish()` has restored `prev`.
    prev: Option<Option<Vec<u64>>>,
}

impl PanelSurfaceGuard {
    /// Commits buffered `ui.browserSurface` tab IDs into `BrowserPane::panel_surfaces` ONLY
    /// when `executed` is true (plugin render script ran, not a memo cache hit). Wakes the window
    /// when a newly committed or removed live tab differs from `BrowserHost::visible_tabs()`.
    pub fn finish(mut self, app: &App, panel_sid: String, panel_key: String, executed: bool) {
        let prev = self.prev.take().flatten();
        let buffered = RENDERING_SURFACES.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), prev));
        if !executed {
            return;
        }
        let tabs = buffered.unwrap_or_default();
        let mut needs_wake = false;
        {
            let mut map = app.workspace_panes.browser.panel_surfaces.borrow_mut();
            let key = (panel_sid, panel_key);
            let visible = app.workspace_panes.browser.host.visible_tabs();
            if tabs.is_empty() {
                if let Some(old) = map.remove(&key) {
                    rune::Tracked::untracked(&app.workspace_panes.browser).visibility.cache.bump_panel_surfaces();
                    needs_wake = old.iter().any(|id| visible.contains(id));
                }
            } else if map.get(&key) != Some(&tabs) {
                let added_unseen = tabs.iter().any(|id| {
                    app.workspace_panes.browser.host.tab(*id).is_some() && !visible.contains(id)
                });
                let removed_seen = map
                    .get(&key)
                    .is_some_and(|old| old.iter().any(|id| !tabs.contains(id) && visible.contains(id)));
                needs_wake = added_unseen || removed_seen;
                map.insert(key, tabs);
                rune::Tracked::untracked(&app.workspace_panes.browser).visibility.cache.bump_panel_surfaces();
            }
        }
        if needs_wake && let Some(w) = rune::Tracked::untracked(&app.waker).as_ref() {
            w();
        }
    }
}

impl Drop for PanelSurfaceGuard {
    fn drop(&mut self) {
        if let Some(prev) = self.prev.take() {
            RENDERING_SURFACES.with(|slot| *slot.borrow_mut() = prev);
        }
    }
}

/// Begins buffering `ui.browserSurface` renders emitted during a visible `panels::render` call.
pub fn begin_panel_surface_render() -> PanelSurfaceGuard {
    let prev = RENDERING_SURFACES.with(|slot| slot.borrow_mut().replace(Vec::new()));
    PanelSurfaceGuard { prev: Some(prev) }
}

/// Records that `tab_id` was rendered via `browser::view::surface` inside the active panel render.
pub(crate) fn note_surface_drawn(tab_id: u64) {
    RENDERING_SURFACES.with(|slot| {
        if let Some(buf) = &mut *slot.borrow_mut()
            && !buf.contains(&tab_id)
        {
            buf.push(tab_id);
        }
    });
}

/// Explicit OS window visibility state for throttling browser tabs when occluded or minimized.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowVisState {
    #[default]
    Visible,
    Occluded,
    Minimized,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowVisEvent {
    OsVisibility { shown: bool },
    Placement { minimized: bool },
}

impl WindowVisState {
    pub fn is_hidden(self) -> bool {
        !matches!(self, Self::Visible)
    }

    pub fn step(&mut self, event: WindowVisEvent) {
        *self = match (*self, event) {
            (_, WindowVisEvent::Placement { minimized: true }) => Self::Minimized,
            (Self::Minimized, WindowVisEvent::Placement { minimized: false }) => Self::Visible,
            (state, WindowVisEvent::Placement { minimized: false }) => state,
            (Self::Minimized, WindowVisEvent::OsVisibility { shown: false }) => Self::Minimized,
            (_, WindowVisEvent::OsVisibility { shown: false }) => Self::Occluded,
            (_, WindowVisEvent::OsVisibility { shown: true }) => Self::Visible,
        };
    }
}

/// Explicit open/closed state of the side and bottom regions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OpenPanes {
    #[default]
    None,
    SideOnly,
    BottomOnly,
    Both,
}

impl OpenPanes {
    fn from_open(side: bool, bottom: bool) -> Self {
        match (side, bottom) {
            (false, false) => Self::None,
            (true, false) => Self::SideOnly,
            (false, true) => Self::BottomOnly,
            (true, true) => Self::Both,
        }
    }

    fn any_closed(self, next: Self) -> bool {
        let side_closed = matches!(self, Self::SideOnly | Self::Both)
            && matches!(next, Self::None | Self::BottomOnly);
        let bottom_closed = matches!(self, Self::BottomOnly | Self::Both)
            && matches!(next, Self::None | Self::SideOnly);
        side_closed || bottom_closed
    }
}

pub(super) fn pane_index(pane: SessionPane) -> usize {
    match pane {
        SessionPane::Side => 0,
        SessionPane::Split => 1,
        SessionPane::Bottom => 2,
    }
}

pub(super) fn pane_is_open(pane: SessionPane, side_open: bool, bottom_open: bool) -> bool {
    match pane {
        SessionPane::Side | SessionPane::Split => side_open,
        SessionPane::Bottom => bottom_open,
    }
}

pub(super) fn close_empty_side_tab(st: &mut crate::panels::SessionSideState, key: &str) {
    st.tab_state = crate::panels::tabs::close_session_tab(&st.tab_state, key);
    if st.tab_state.tabs.all.is_empty() {
        st.visibility.step(false);
    }
}

/// Last observed pane visibility snapshot for detecting pane close-slide edges and snapshotting
/// outgoing visible tabs' latest laid-out viewports on immediate tab switches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PaneTrack {
    #[default]
    Unobserved,
    Observed {
        session_id: Option<String>,
        panes: OpenPanes,
        visible: Vec<u64>,
        visible_panes: Vec<(SessionPane, u64)>,
    },
}

/// Explicit close-slide grace state machine for smooth 400 ms side/bottom pane close animation.
#[derive(Clone, Debug, Default)]
pub enum CloseSlide {
    #[default]
    Idle,
    Sliding {
        session_id: String,
        tabs: Vec<u64>,
        until: Instant,
    },
}

impl CloseSlide {
    fn step(
        &mut self,
        now: Instant,
        hard_hidden: bool,
        session_id: Option<&str>,
        panes: OpenPanes,
        current_visible: &[u64],
        prev: &PaneTrack,
    ) {
        if hard_hidden {
            *self = Self::Idle;
            return;
        }
        let Some(sid) = session_id else {
            *self = Self::Idle;
            return;
        };
        // Expire or prune any in-flight slide first.
        if let Self::Sliding { session_id: sliding_sid, tabs, until } = self {
            if sliding_sid != sid || now >= *until {
                *self = Self::Idle;
            } else {
                tabs.retain(|id| !current_visible.contains(id));
                if tabs.is_empty() {
                    *self = Self::Idle;
                }
            }
        }
        // Merge any newly dropped tabs when a pane closes on the same session (handles
        // sequential Side -> Bottom closes without overwriting the first slide).
        if let PaneTrack::Observed { session_id: prev_sid, panes: prev_panes, visible: prev_vis, .. } = prev
            && prev_sid.as_deref() == Some(sid)
            && prev_panes.any_closed(panes)
        {
            let dropped: Vec<u64> = prev_vis
                .iter()
                .copied()
                .filter(|id| !current_visible.contains(id))
                .collect();
            if !dropped.is_empty() {
                let until = now + CLOSE_SLIDE_GRACE;
                match self {
                    Self::Sliding { session_id: sliding_sid, tabs, until: cur_until } if sliding_sid == sid => {
                        for id in dropped {
                            if !tabs.contains(&id) {
                                tabs.push(id);
                            }
                        }
                        *cur_until = until;
                    }
                    _ => *self = Self::Sliding { session_id: sid.to_owned(), tabs: dropped, until },
                }
            }
        }
    }

    fn wake_at(&self) -> Option<Instant> {
        match self {
            Self::Idle => None,
            Self::Sliding { until, .. } => Some(*until),
        }
    }
}

/// Explicit timer-arming state for browser polling deadlines in Rune's `tx.clock()` domain so
/// each deadline is scheduled once via a keyed wake and cannot be consumed before `BrowserPollWake`
/// treats it as fired.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum BrowserPollWake {
    #[default]
    Idle,
    Armed {
        due_clock: f64,
        want: Instant,
    },
}

/// Effect returned by [`BrowserPollWake::step`] for the caller to apply to `Tx`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BrowserPollWakeEffect {
    None,
    Arm(f64),
    Cancel,
}

impl BrowserPollWake {
    pub fn step(
        &mut self,
        now: Instant,
        now_clock: f64,
        want: Option<Instant>,
    ) -> BrowserPollWakeEffect {
        match (*self, want) {
            (Self::Idle, None) => BrowserPollWakeEffect::None,
            (Self::Armed { .. }, None) => {
                *self = Self::Idle;
                BrowserPollWakeEffect::Cancel
            }
            (Self::Armed { due_clock, want: armed_want }, Some(at))
                if due_clock > now_clock + 1e-6 && armed_want <= at =>
            {
                BrowserPollWakeEffect::None
            }
            (_, Some(at)) => {
                let delay = at.saturating_duration_since(now).max(Duration::from_millis(25));
                let due_clock = now_clock + delay.as_secs_f64();
                *self = Self::Armed { due_clock, want: at };
                BrowserPollWakeEffect::Arm(due_clock)
            }
        }
    }

    /// True when `step(now, now_clock, want)` would return [`BrowserPollWakeEffect::None`] without
    /// changing state.
    #[inline]
    pub fn is_settled(self, now_clock: f64, want: Option<Instant>) -> bool {
        match (self, want) {
            (Self::Idle, None) => true,
            (Self::Armed { due_clock, want: armed_want }, Some(at)) => {
                due_clock > now_clock + 1e-6 && armed_want <= at
            }
            _ => false,
        }
    }
}

/// Per-window browser pane visibility tracker (stored on `BrowserPane`, zero fields on `App`).
#[derive(Clone, Debug, Default)]
pub struct BrowserVisibilityState {
    pub window: WindowVisState,
    pub slide: CloseSlide,
    pub(super) track: PaneTrack,
    /// Active visible-pane browser tabs preserved against CDP freeze during temporary Cmd+Tab
    /// window occlusion (`WindowVisState::Occluded` only; cleared on `Visible`/`Minimized`/hide).
    pub(super) occluded_pane_tabs: Vec<u64>,
    /// Armed wake deadline for browser poll timers (`Cell` so reading/updating avoids `Tracked` writes).
    pub poll_wake: std::cell::Cell<BrowserPollWake>,
    /// Last laid-out `(width_pt, height_pt, scale)` observed per `SessionPane` for pre-resizing
    /// newly revealed hidden tabs ahead of `SetVisibleTabs`.
    pub pane_viewports: std::cell::Cell<[Option<(f32, f32, f32)>; 3]>,
    pub(crate) cache: super::poll_fast::BrowserPollCache,
}

impl App {
    pub(crate) fn prune_panel_surface_tab(&self, id: u64) {
        let mut changed = false;
        self.workspace_panes.browser.panel_surfaces.borrow_mut().retain(|_, ids| {
            let before = ids.len();
            ids.retain(|&x| x != id);
            changed |= ids.len() != before;
            !ids.is_empty()
        });
        if changed {
            rune::Tracked::untracked(&self.workspace_panes.browser).visibility.cache.bump_panel_surfaces();
        }
    }

    fn active_server_owns_visible_tab(&self, active_srv: &opencode_kit::servers::ServerKey, pane: Option<SessionPane>, id: u64) -> bool {
        match self.browser_tab_owner(id) {
            Some((srv, _)) => *srv == *active_srv,
            None => pane.is_none(),
        }
    }

    /// Exact set of logically visible browser tabs across `Side`, `Split`, and `Bottom` panes
    /// (including third-party plugin tabs rendering `ui.browserSurface` and `pane_active`
    /// fallbacks; empty when on Home, Settings, narrow layout, hidden/minimized window, or
    /// covered by New Tab).
    fn visible_browser_tabs_with_pane(&self, ignore_occlusion: bool) -> Vec<(Option<SessionPane>, u64)> {
        if self.workspace_panes.browser.host.tabs().is_empty() {
            return Vec::new();
        }
        let mut visible: Vec<(Option<SessionPane>, u64)> =
            crate::plugin_host::native::embeds::active_mounted_tab_ids(self)
                .into_iter()
                .filter(|&id| self.workspace_panes.browser.host.tab(id).is_some())
                .map(|id| (None, id))
                .collect();
        if if ignore_occlusion { self.window.hidden || self.settings_open() || self.narrow() } else { self.is_browser_hard_hidden() } {
            return visible;
        }
        let (side_is_open, bottom_is_open) = (self.side_open(), self.bottom_open());
        if !side_is_open && !bottom_is_open {
            return visible;
        }
        let Some(reg) = self.resolve_side_region() else {
            return visible;
        };
        let active_srv = crate::servers::runtime::active(self);
        let mut empty = None;
        let side = self.kernel.slots.get(&crate::panels::SIDE);
        let tabs = side
            .sessions
            .get(&reg.session_id)
            .map(|st| &st.tab_state.tabs)
            .unwrap_or_else(|| empty.insert(SessionTabs::default()));
        let panel_surfaces = self.workspace_panes.browser.panel_surfaces.borrow();
        for pane in SESSION_PANES {
            if !pane_is_open(pane, side_is_open, bottom_is_open) {
                continue;
            }
            let Some(key) = reg.pane_active(pane, tabs) else {
                continue;
            };
            if self.shown_new_tab(&reg.session_id, pane, Some(&key)).is_some() {
                continue;
            }
            if let Some((plugin, tid)) = split_panel_key(&key)
                && plugin == PLUGIN
                && let Ok(id) = tid.parse::<u64>()
                && self.workspace_panes.browser.host.tab(id).is_some()
                && self.active_server_owns_visible_tab(active_srv, Some(pane), id)
                && !visible.iter().any(|(_, x)| *x == id)
            {
                visible.push((Some(pane), id));
            }
            if !panel_surfaces.is_empty()
                && let Some((_, drawn)) = panel_surfaces.iter().find(|((s, k), _)| *s == reg.session_id && *k == key)
            {
                for &id in drawn {
                    if self.workspace_panes.browser.host.tab(id).is_some()
                        && self.active_server_owns_visible_tab(active_srv, None, id)
                        && !visible.iter().any(|(_, x)| *x == id)
                    {
                        // Plugin-embedded `ui.browserSurface` widgets can be smaller than the full
                        // pane; keep `None` so they neither overwrite nor inherit `pane_viewports`.
                        visible.push((None, id));
                    }
                }
            }
        }
        visible
    }

    pub(super) fn is_browser_hard_hidden(&self) -> bool {
        self.window.hidden
            || rune::Tracked::untracked(&self.workspace_panes.browser).visibility.window.is_hidden()
            || self.settings_open()
            || self.narrow()
    }

    /// Snapshots an active closing browser tab's laid-out viewport into `pane_viewports` before
    /// close so the replacement tab revealed by middle-click / close pre-resizes before waking.
    /// Ignores inactive tabs so closing a hidden tab never poisons `pane_viewports` with stale data.
    pub(crate) fn note_closing_browser_tab_viewport(&self, pane: SessionPane, tab_id: u64) {
        let host = &self.workspace_panes.browser.host;
        if !host.visible_tabs().contains(&tab_id) {
            return;
        }
        if let Some(vp) = host.tab(tab_id).and_then(browser_pane::BrowserTab::laid_viewport) {
            let cell = &rune::Tracked::untracked(&self.workspace_panes.browser).visibility.pane_viewports;
            let mut vps = cell.get();
            vps[pane_index(pane)] = Some(vp);
            cell.set(vps);
        }
    }

    /// Computes effective visible tabs (honoring the 400 ms close-slide animation), pre-resizes
    /// newly revealed hidden tabs to their pane's latest viewport ahead of `SetVisibleTabs`, and
    /// updates `BrowserHost::set_visible_tabs` (deduplicated; read-only no-op when unchanged).
    pub fn sync_visible_browser_tabs(&mut self) {
        let hard_hidden = self.is_browser_hard_hidden();
        self.sync_visible_browser_tabs_at(Instant::now(), hard_hidden);
    }

    fn sync_visible_browser_tabs_at(&mut self, now: Instant, hard_hidden: bool) {
        let side_closing = self.kernel.slots.untracked(&crate::panels::SIDE).closing.session().is_some();
        let embeds_empty = self.kernel.slots.untracked(&crate::plugin_host::native::embeds::EMBEDS).entries.is_empty()
            && crate::surfaces::files::pdf::is_empty(self)
            && crate::surfaces::mcp_apps::is_empty(self);
        let stamp = if embeds_empty && !side_closing {
            let vis = &rune::Tracked::untracked(&self.workspace_panes.browser).visibility;
            if matches!(vis.slide, CloseSlide::Idle) {
                let s = super::poll_fast::vis_stamp(self);
                if vis.cache.vis_stamp_matches(self, s) { return; }
                Some(s)
            } else { None }
        } else { None };
        let (side_open, bottom_open) = (self.side_open(), self.bottom_open());
        let panes = OpenPanes::from_open(side_open, bottom_open);
        let occluded_only = !self.window.hidden
            && rune::Tracked::untracked(&self.workspace_panes.browser).visibility.window == WindowVisState::Occluded
            && !self.settings_open()
            && !self.narrow();
        let app: &App = self;
        let active_srv = crate::servers::runtime::active(app);
        let (occluded_cacheable, occluded_guards, next_occluded): (bool, super::poll_fast::SiblingListedGuards, Vec<u64>) = if occluded_only && (side_open || bottom_open) && !rune::Tracked::untracked(&app.workspace_panes.browser).host.tabs().is_empty() {
            if embeds_empty && let Some(f) = super::poll_fast::try_fast_visible_pane_tabs(app, side_open, bottom_open) {
                (f.cacheable, f.sibling_guards, f.iter().filter(|&(pane, id)| app.active_server_owns_visible_tab(active_srv, pane, id)).map(|(_, id)| id).collect())
            } else {
                (false, [None; 3], app.visible_browser_tabs_with_pane(true).into_iter().map(|(_, id)| id).collect())
            }
        } else { (true, [None; 3], Vec::new()) };
        let fast = if embeds_empty {
            let no_tabs = rune::Tracked::untracked(&app.workspace_panes.browser).host.tabs().is_empty();
            if no_tabs || hard_hidden || (!side_open && !bottom_open) { Some(None) }
            else { super::poll_fast::try_fast_visible_pane_tabs(app, side_open, bottom_open).map(Some) }
        } else { None };
        let (cacheable, sibling_guards, current_with_pane) = if let Some(f) = fast {
            let can_cache = occluded_cacheable && f.as_ref().is_none_or(|v| v.cacheable);
            let guards = f.as_ref().map_or(occluded_guards, |v| v.sibling_guards);
            let kept = f.iter().flat_map(super::poll_fast::FastVisibleTabs::iter).filter(move |&(pane, id)| app.active_server_owns_visible_tab(active_srv, pane, id));
            if super::poll_fast::refresh_viewports_and_match_track(app, panes, side_closing, &next_occluded, kept) {
                rune::Tracked::untracked(&app.workspace_panes.browser).visibility.cache.set_vis_stamp(if can_cache { stamp } else { None }, guards);
                return;
            }
            (can_cache, guards, f.map_or_else(Vec::new, |v| { let mut out = v.into_vec(); out.retain(|&(pane, id)| app.active_server_owns_visible_tab(active_srv, pane, id)); out }))
        } else {
            let vec = self.visible_browser_tabs_with_pane(false);
            if super::poll_fast::refresh_viewports_and_match_track(self, panes, side_closing, &next_occluded, vec.iter().copied()) {
                rune::Tracked::untracked(&self.workspace_panes.browser).visibility.cache.set_vis_stamp(None, [None; 3]);
                return;
            }
            (false, [None; 3], vec)
        };

        let session_id = self.panel_session_id().map(str::to_owned);
        let current: Vec<u64> = current_with_pane.iter().map(|&(_, id)| id).collect();
        let current_panes: Vec<(SessionPane, u64)> = current_with_pane
            .iter()
            .filter_map(|&(pane, id)| pane.map(|p| (p, id)))
            .collect();
        let mut effective = current.clone();
        let pane_vps = rune::Tracked::untracked(&self.workspace_panes.browser).visibility.pane_viewports.get();
        let prev_visible: Vec<u64> = self.workspace_panes.browser.host.visible_tabs().to_vec();
        let current_scale = (crate::windows::view_scale(self) / self.effective_zoom().clamp(0.25, 4.0)).max(1.0);
        {
            let browser = &mut *self.workspace_panes.browser;
            let vis = &mut browser.visibility;
            vis.slide.step(now, hard_hidden, session_id.as_deref(), panes, &current, &vis.track);
            vis.occluded_pane_tabs = next_occluded;
            vis.track = PaneTrack::Observed {
                session_id,
                panes,
                visible: current,
                visible_panes: current_panes.clone(),
            };
        }
        if let CloseSlide::Sliding { tabs, .. } = &rune::Tracked::untracked(&self.workspace_panes.browser).visibility.slide {
            let active_srv = crate::servers::runtime::active(self);
            let host = &rune::Tracked::untracked(&self.workspace_panes.browser).host;
            for &id in tabs {
                if host.tab(id).is_some()
                    && self.browser_tab_owner(id).is_none_or(|(srv, _)| *srv == *active_srv)
                    && !effective.contains(&id)
                {
                    effective.push(id);
                }
            }
        }
        // Also keep any live tab held by `side.closing` visible while its region slides shut.
        if !hard_hidden && let Some(sid) = self.panel_session_id() {
            let active_srv = crate::servers::runtime::active(self);
            let side = self.kernel.slots.get(&crate::panels::SIDE);
            for pane in SESSION_PANES {
                if let Some(entry) = side.closing.held(sid, pane)
                    && entry.plugin == PLUGIN
                    && let Ok(id) = entry.tab.id.parse::<u64>()
                    && self.workspace_panes.browser.host.tab(id).is_some()
                    && self.active_server_owns_visible_tab(active_srv, Some(pane), id)
                    && !effective.contains(&id)
                {
                    effective.push(id);
                }
            }
        }
        // Pre-resize newly visible hidden tabs strictly before `SetVisibleTabs` so CEF wakes
        // directly at the target pane's current dimensions instead of painting a stale size first.
        // Skip if the cached viewport's scale no longer matches the window's current display scale.
        for &(p, id) in &current_panes {
            if !prev_visible.contains(&id)
                && let Some((w, h, sc)) = pane_vps[pane_index(p)]
                && (sc - current_scale).abs() <= 0.01
            {
                self.workspace_panes.browser.host.pre_resize_tab(id, w, h, sc);
            }
        }
        self.workspace_panes.browser.host.set_visible_tabs(&effective);
        let b = rune::Tracked::untracked(&self.workspace_panes.browser);
        let host_vis = b.host.visible_tabs();
        let mut vps = b.visibility.pane_viewports.get();
        let mut vp_updated = false;
        for &(p, id) in &current_panes {
            let slot_idx = pane_index(p);
            if host_vis.contains(&id)
                && let Some(vp) = b.host.tab(id).and_then(browser_pane::BrowserTab::laid_viewport)
                && vps[slot_idx] != Some(vp)
            {
                vps[slot_idx] = Some(vp);
                vp_updated = true;
            }
        }
        if vp_updated {
            b.visibility.pane_viewports.set(vps);
        }
        let vis = &b.visibility;
        let can_stamp = cacheable && embeds_empty && !side_closing && matches!(vis.slide, CloseSlide::Idle);
        vis.cache.set_vis_stamp(can_stamp.then(|| super::poll_fast::vis_stamp(self)), sibling_guards);
    }

    pub(crate) fn browser_visibility_wake_at(&self, now: Instant, connected: bool) -> Option<Instant> {
        let b = rune::Tracked::untracked(&self.workspace_panes.browser);
        [b.visibility.slide.wake_at(), self.browser_residency_wake_at(now, connected), b.host.drawn_viewport_wake_at()]
            .into_iter()
            .flatten()
            .min()
    }

    fn step_browser_window_vis(&mut self, event: WindowVisEvent) {
        let mut next = self.workspace_panes.browser.visibility.window;
        next.step(event);
        if next != self.workspace_panes.browser.visibility.window {
            self.workspace_panes.browser.visibility.window = next;
            self.sync_visible_browser_tabs();
        }
    }

    /// Handles Rune's OS window visibility hook (`on_visibility`) and immediately updates engine
    /// visibility when the window hides or returns.
    pub fn on_browser_window_visibility(&mut self, shown: bool) {
        self.step_browser_window_vis(WindowVisEvent::OsVisibility { shown });
    }

    /// Updates minimized state from `App::on_window_placement` (and close/quit placement samples).
    pub fn set_browser_window_minimized(&mut self, minimized: bool) {
        self.step_browser_window_vis(WindowVisEvent::Placement { minimized });
    }

    /// The engine's messages and the page the engine paints: the
    /// routed session's selected one. True when what the pane shows changed.
    pub fn poll_browser(&mut self) -> bool {
        let changed = self.poll_browser_at(Instant::now()).0;
        if crate::plugin_host::native::browser::has_pending_cursor_update(self)
            && let Some(w) = rune::Tracked::untracked(&self.waker).as_ref()
        {
            w();
        }
        changed
    }

    /// Single-clock, single-lock poll returning `(changed, engine_connected, engine_ready)`.
    pub(crate) fn poll_browser_at(&mut self, now: Instant) -> (bool, bool, bool) {
        super::poll_fast::reconcile_drawn_viewports(self, now);
        self.sync_browser_audio_prefs();
        // Every poll comes here: the pane is written only when the engine has something.
        let (quiet, mut connected, mut ready) = rune::Tracked::untracked(&self.workspace_panes.browser)
            .host
            .quiet_snapshot(now);
        let mut changed = if !quiet {
            let pre_ver = rune::Tracked::version(&self.workspace_panes.browser);
            let flags = self.workspace_panes.browser.host.poll_slice();
            if (flags & browser_pane::BrowserHost::POLL_HOST_MUTATED) == 0 {
                super::poll_fast::absorb_cdp_only_bump(self, pre_ver, rune::Tracked::version(&self.workspace_panes.browser));
            }
            let b = rune::Tracked::untracked(&self.workspace_panes.browser);
            (connected, ready) = b.host.engine_state_flags();
            let cdp_waiters = (flags & browser_pane::BrowserHost::POLL_CDP_RESPONSES) != 0
                && (!b.devtools.is_empty()
                    || !matches!(b.overlay.state, super::comment::Overlay::Idle)
                    || !self.kernel.slots.untracked(&crate::plugin_host::native::embeds::EMBEDS).pending_cdp.is_empty());
            (flags & browser_pane::BrowserHost::POLL_UI_CHANGED) != 0 || cdp_waiters
        } else {
            false
        };
        changed |= self.pump_preview_fetches();
        changed |= self.pump_cookie_import_with_engine(connected, ready);
        // Another browser's icon or the browsers' list, read off this thread, is in.
        if self.workspace_panes.browser.app_icons.take_landed() {
            rune::Tracked::touch(&self.workspace_panes.browser);
            changed = true;
        }
        if rune::Tracked::untracked(&self.workspace_panes.browser).host.has_unsupported_local_previews() {
            for (tab_id, doc) in self.workspace_panes.browser.host.drain_unsupported_local_previews() {
                // Non-agent local HTML clicks on an older engine (`!Ready.preview`) open in the
                // Files code viewer ("show source", never `file://`). Agent tabs stay refused.
                let is_agent = self.workspace_panes.browser.host.tab(tab_id).is_some_and(|t| t.prompts.agent_driven);
                if !is_agent
                    && let Some((srv, sid)) = self.browser_tab_owner(tab_id).map(|(k, s)| (k.clone(), s.to_owned()))
                {
                    self.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                        s.close_browser_tab_for_session_on(&srv, &sid, tab_id, tx);
                        if srv == *crate::servers::runtime::active(s) {
                            s.open_workspace_file_source(&sid, &doc, false, None, true, tx);
                        }
                    }));
                    changed = true;
                }
            }
        }
        // Prune `session_tabs` and side-panel strip entries for any tab closed by the engine,
        // surfacing a plain-language toast only for fatal proxy/context teardown (never `DropContext`).
        if rune::Tracked::untracked(&self.workspace_panes.browser).host.has_closed_tabs() {
            let engine_closed: Vec<(u64, bool)> = self.workspace_panes.browser.host.drain_closed_tabs().collect();
            for (closed_id, fatal_close) in engine_closed {
                if crate::plugin_host::native::embeds::on_engine_tab_closed(self, closed_id) {
                    changed = true;
                    continue;
                }
                let owner = self.browser_tab_owner(closed_id).map(|(k, s)| (k.clone(), s.to_owned()));
                self.purge_browser_tab_state(closed_id);
                if let Some((srv, sid)) = owner {
                    let key = panel_key(PLUGIN, &closed_id.to_string());
                    if srv == *crate::servers::runtime::active(self) {
                        close_empty_side_tab(self.session_side_mut(&sid), &key);
                    } else {
                        let root = crate::session_state::tab_root_of(self, &srv, &sid).into_owned();
                        if let Some(st) = self.kernel.slots.get_mut(&crate::panels::SIDE).sessions.get_mut(&root) {
                            close_empty_side_tab(st, &key);
                        }
                    }
                    changed = true;
                }
                if fatal_close {
                    super::rpc::diag_log::log_page_event(
                        self.persists(), "error", "browser tab closed by fatal proxy failure",
                        Some(closed_id), serde_json::json!({ "fatalClose": true }),
                    );
                    crate::status_toast::fail(self, opencode_i18n::t!("rune.browser.proxy.closed").to_owned(), String::new());
                    changed = true;
                }
            }
        }
        changed |= self.drain_browser_popups();
        changed |= self.poll_app_link_reviews();
        changed |= self.close_download_only_tabs();
        self.copy_browser_clipboard();
        // Reload persisted site permissions when Settings > Browser edits `rune.sitePermissions`.
        let perm_ver = super::poll_fast::site_permissions_version(self);
        if perm_ver != self.workspace_panes.browser.site_permissions_version {
            self.workspace_panes.browser.site_permissions_version = perm_ver;
            if self.persists() {
                self.workspace_panes.browser.host.remember_site_permissions(super::permission_store());
            }
        }
        let hard_hidden = self.is_browser_hard_hidden();
        let (side_open, bottom_open) = (self.side_open(), self.bottom_open());
        // Keep keyboard focus on the routed session's active browser tab when its pane is open.
        if !hard_hidden
            && (side_open || bottom_open)
            && let (Some(sid), Some(id)) = (self.panel_session_id(), self.active_browser_tab_id())
            && self.kernel.slots.untracked(&crate::panels::SIDE).sessions.get(sid)
                .and_then(|st| Some(crate::panels::tabs::session_tab_pane(&st.tab_state.tabs, st.tab_state.tabs.active.as_deref()?)))
                .is_some_and(|pane| pane_is_open(pane, side_open, bottom_open))
            && {
                let host = &rune::Tracked::untracked(&self.workspace_panes.browser).host;
                host.tab(id).is_some() && host.focused_tab_id() != Some(id)
            }
        {
            changed |= self.workspace_panes.browser.host.focus_tab(id);
        }
        changed |= self.drain_extension_wake_tabs();
        // Sync the exact visible set across Side, Split, and Bottom panes (deduplicated).
        self.sync_visible_browser_tabs_at(now, hard_hidden);
        // Wake any visible hibernated tab immediately without allocating when none are hibernated.
        let any_hibernated = {
            let b = rune::Tracked::untracked(&self.workspace_panes.browser);
            matches!(&b.visibility.track, PaneTrack::Observed { visible, .. }
                if visible.iter().any(|&id| b.host.tab(id).is_some_and(|t| t.residency().is_hibernated())))
        };
        if any_hibernated {
            let active_id = self.active_browser_tab_id();
            let mut to_wake: Vec<(u64, Option<String>)> = Vec::new();
            let b = rune::Tracked::untracked(&self.workspace_panes.browser);
            if let PaneTrack::Observed { visible, .. } = &b.visibility.track {
                for &id in visible {
                    let Some(t) = b.host.tab(id) else { continue };
                    if !t.residency().is_hibernated() || !self.preview_server_ready_for_wake(id) { continue; }
                    if t.refusal.is_none() {
                        to_wake.push((id, None));
                    } else if let (browser_pane::ContextKind::RemoteServer { server_id, .. }, Some("browser.proxy.required")) = (&t.context, t.refusal.as_deref())
                        && let Some(cfg) = b.host.remote_proxy(server_id)
                    {
                        let pk = format!("{}:{}", cfg.host, cfg.port);
                        if b.proxy_wake_tried.get(&id).map(String::as_str) != Some(pk.as_str()) {
                            to_wake.push((id, Some(pk)));
                        }
                    }
                }
            }
            for (id, pk) in to_wake {
                if let Some(pk) = pk { self.workspace_panes.browser.proxy_wake_tried.insert(id, pk); }
                else { self.workspace_panes.browser.proxy_wake_tried.remove(&id); }
                if self.wake_browser_tab(id, Some(id) == active_id) { changed = true; }
            }
        }
        self.tick_browser_residency_at(now, connected);
        changed |= self.prune_browser_unseen(hard_hidden);
        changed |= self.sync_browser_openers();
        changed |= self.note_browser_heard();
        (changed, connected, ready)
    }
}
