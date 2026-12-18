//! Chrome-style opener-chain tab placement and initial `"New tab"` title hold (`UP-118`,
//! `anomalyco/opencode` `#65126`, `80d7c17d8e`: `tab-openers.ts`, `pane-machine.ts`).
//!
//! When a user opens a link in a new tab (Cmd/Ctrl-click, middle-click, `target="_blank"`, or
//! context menu "Open link/image in new tab"), the new tab inserts beside its opener (or after
//! the contiguous row of tabs that opener already opened in background order) and keeps `"New tab"`
//! until its document names itself or finishes loading.

use std::collections::{HashMap, HashSet};

use browser_pane::{BrowserHost, BrowserTab};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use crate::panels::{SessionPane, panel_key, tabs::split_panel_key};
use crate::App;

use super::{BrowserPane, PLUGIN};

#[derive(Clone, Debug)]
struct UnnamedSnap {
    url: String,
    title: String,
    loading: bool,
    had_error: bool,
}

#[derive(Default)]
pub struct TabOpeners {
    /// Child tab id -> opener tab id (`tab-openers.ts`).
    openers: HashMap<u64, u64>,
    /// Tabs opened from a link whose first document has not named itself yet.
    unnamed: HashMap<u64, UnnamedSnap>,
    /// Last active browser tab per session for `openers_after_select`.
    last_selected: HashMap<String, u64>,
}

impl TabOpeners {
    /// Tab id after which a new tab opened from `opener` stands (`DetermineInsertionIndex`).
    pub fn placed_after(&self, strip_tabs: &[u64], opener: u64, front: bool) -> u64 {
        if front {
            return opener;
        }
        let Some(pos) = strip_tabs.iter().position(|&t| t == opener) else {
            return opener;
        };
        let mut family = HashSet::from([opener]);
        let mut last = opener;
        for &tab in &strip_tabs[pos + 1..] {
            let Some(&from) = self.openers.get(&tab) else { break };
            if !family.contains(&from) {
                break;
            }
            family.insert(tab);
            last = tab;
        }
        last
    }

    /// Updates the opener map after `opener` opens `tab` (`openersAfterOpen`).
    pub fn record_open(&mut self, tab: u64, opener: u64, front: bool, snap: Option<(String, String, bool, bool)>) {
        if front {
            self.openers.clear();
        }
        self.openers.insert(tab, opener);
        let (url, title, loading, had_error) = snap.unwrap_or_else(|| (String::new(), String::new(), true, false));
        self.unnamed.insert(tab, UnnamedSnap { url, title, loading, had_error });
    }

    /// Updates openers after switching selection from `from` to `to` (`openersAfterSelect`).
    pub fn on_select(&mut self, from: Option<u64>, to: u64) {
        let Some(from) = from else { return };
        if self.openers.is_empty() || from == to {
            return;
        }
        let next = self.openers.get(&to).copied();
        let previous = self.openers.get(&from).copied();
        if !(next == previous || next == Some(from) || previous == Some(to)) {
            self.openers.clear();
        }
    }

    /// Reparents children of closed `tab` to `tab`'s own opener (`openersAfterClose` / `FixOpeners`).
    pub fn on_close(&mut self, tab: u64) {
        self.unnamed.remove(&tab);
        if self.openers.is_empty() {
            return;
        }
        let parent = self.openers.remove(&tab);
        let children: Vec<u64> = self
            .openers
            .iter()
            .filter_map(|(&child, &op)| (op == tab).then_some(child))
            .collect();
        for child in children {
            match parent {
                Some(p) => { self.openers.insert(child, p); }
                None => { self.openers.remove(&child); }
            }
        }
    }

    /// Clears openers when the user manually addresses a tab, except a fresh blank tab at the end
    /// (`pane-machine.ts` `tab.addressed`).
    pub fn on_addressed(&mut self, is_blank_last: bool) {
        if !self.openers.is_empty() && !is_blank_last {
            self.openers.clear();
        }
    }

    pub fn is_unnamed(&self, tab: u64) -> bool {
        self.unnamed.contains_key(&tab)
    }


    fn is_unnamed_resolved(before: &UnnamedSnap, tab: &BrowserTab) -> bool {
        let blank = tab.url.is_empty() || tab.url == "about:blank";
        if !tab.loading {
            (before.loading || before.had_error) && (blank || !tab.title.is_empty())
        } else {
            !blank && !tab.title.is_empty() && tab.title != before.title && tab.url == before.url
        }
    }

    /// Allocation-free pre-check mirroring `sync_unnamed` so callers skip `Tracked::DerefMut`
    /// when every entry in `unnamed` is already up to date.
    pub fn needs_sync_unnamed(&self, host: &BrowserHost) -> bool {
        self.unnamed.iter().any(|(&id, before)| {
            let Some(tab) = host.tab(id) else {
                return true;
            };
            Self::is_unnamed_resolved(before, tab)
                || before.url != tab.url
                || before.title != tab.title
                || before.loading != tab.loading
                || before.had_error != tab.load_error.is_some()
        })
    }

    /// Advances unnamed link-opened tabs against current engine snapshots (`pane-machine.ts` `named`).
    pub fn sync_unnamed(&mut self, host: &BrowserHost) -> bool {
        if self.unnamed.is_empty() {
            return false;
        }
        let ids: Vec<u64> = self.unnamed.keys().copied().collect();
        let mut changed = false;
        for id in ids {
            let Some(tab) = host.tab(id) else {
                self.unnamed.remove(&id);
                changed = true;
                continue;
            };
            let Some(before) = self.unnamed.get(&id).cloned() else { continue };
            if Self::is_unnamed_resolved(&before, tab) {
                self.unnamed.remove(&id);
                changed = true;
            } else {
                let now_err = tab.load_error.is_some();
                if before.url != tab.url || before.title != tab.title || before.loading != tab.loading || before.had_error != now_err {
                    self.unnamed.insert(
                        id,
                        UnnamedSnap {
                            url: tab.url.clone(),
                            title: tab.title.clone(),
                            loading: tab.loading,
                            had_error: now_err,
                        },
                    );
                }
            }
        }
        changed
    }
}

impl BrowserPane {
    /// Zero-allocation lookup of the browser tab IDs owned by `(server, sid)`.
    #[inline]
    pub(crate) fn tabs_for(&self, server: &ServerKey, sid: &str) -> Option<&[u64]> {
        if self.session_tabs.is_empty() {
            return None;
        }
        self.session_tabs
            .iter()
            .find_map(|((k, s), ids)| (k == server && s == sid).then_some(ids.as_slice()))
    }

    /// Returns a mutable reference to `(server, sid)`'s tab list, inserting an empty entry when absent.
    pub(crate) fn tabs_entry(&mut self, server: &ServerKey, sid: &str) -> &mut Vec<u64> {
        self.session_tabs.entry((server.clone(), sid.to_owned())).or_default()
    }
}

impl App {
    /// The `(server, session)` pair page `id` belongs to.
    pub fn browser_tab_owner(&self, id: u64) -> Option<(&ServerKey, &str)> {
        self.workspace_panes
            .browser
            .session_tabs
            .iter()
            .find(|(_, ids)| ids.contains(&id))
            .map(|((srv, sid), _)| (srv, sid.as_str()))
    }

    /// The session page `id` belongs to.
    pub fn browser_tab_session(&self, id: u64) -> Option<&str> {
        self.browser_tab_owner(id).map(|(_, sid)| sid)
    }

    /// Whether `(server, sid)`'s side panel is currently shown on the routed page.
    pub(crate) fn browser_panel_shows(&self, server: &ServerKey, sid: &str) -> bool {
        matches!(&*self.route, crate::Route::Session { server: rsrv, .. } if rsrv == server)
            && *server == *crate::servers::runtime::active(self)
            && self.panel_shows(sid)
    }

    /// Session `sid`'s active browser tab on the currently checked-out server.
    pub fn active_browser_tab_for_session(&self, sid: &str) -> Option<u64> {
        self.active_browser_tab_for_session_on(crate::servers::runtime::active(self), sid)
    }

    /// Session `sid`'s active browser tab on `server`: the one its side panel has selected,
    /// strictly when owned by `(server, sid)`.
    pub(crate) fn active_browser_tab_for_session_on(&self, server: &ServerKey, sid: &str) -> Option<u64> {
        let root = if *server == *crate::servers::runtime::active(self) {
            std::borrow::Cow::Borrowed(self.panel_root(sid))
        } else {
            crate::session_state::tab_root_of(self, server, sid)
        };
        self.strip_browser_tab(&root).filter(|&id| self.browser_tab_owner(id) == Some((server, sid)))
    }

    /// Best default browser tab for `sid` on the checked-out server: its active browser tab,
    /// else the host's focused tab when owned by `(active, sid)`, else its most recent live non-embed tab.
    pub fn default_browser_tab_for_session(&self, sid: &str) -> Option<u64> {
        let active = crate::servers::runtime::active(self);
        let owned = |id: u64| {
            self.browser_tab_owner(id) == Some((active, sid))
                && !crate::plugin_host::native::embeds::is_embed_tab(self, id)
        };
        self.active_browser_tab_for_session_on(active, sid)
            .or_else(|| self.workspace_panes.browser.host.focused_tab_id().filter(|&id| owned(id)))
            .or_else(|| {
                self.workspace_panes
                    .browser
                    .tabs_for(active, sid)?
                    .iter()
                    .rev()
                    .copied()
                    .find(|&id| self.workspace_panes.browser.host.tab(id).is_some() && owned(id))
            })
    }

    /// Appends `key` to an off-checkout session's `SIDE` strip without mutating active-server focus.
    pub(crate) fn append_off_checkout_side_tab(&mut self, server: &ServerKey, sid: &str, key: &str) {
        let strip = crate::session_state::tab_root_of(self, server, sid).into_owned();
        let side = self.kernel.slots.get_mut(&crate::panels::SIDE);
        let st = side.sessions.entry(strip).or_default();
        if !st.tab_state.tabs.all.iter().any(|k| k == key) {
            st.tab_state.tabs.all.push(key.to_owned());
        }
    }

    /// Opens `key` in `(server, sid)`'s side strip keeping keyboard focus, or appends without
    /// touching active-server pane focus when `server` is not currently checked out.
    pub(crate) fn open_side_tab_for_owner_keeping_keyboard(&mut self, server: &ServerKey, sid: &str, key: &str) {
        if *server == *crate::servers::runtime::active(self) {
            self.keeping_keyboard(|s| s.open_side_tab_for_session(sid, key, None, false, false));
        } else {
            self.append_off_checkout_side_tab(server, sid, key);
        }
    }

    pub fn register_existing_browser_tab(&mut self, id: u64) {
        let routed = match &*self.route {
            crate::Route::Session { server, id } => Some((server.clone(), id.clone())),
            _ => None,
        };
        if let Some((server, sid)) = routed {
            self.register_existing_browser_tab_for_owner(&server, &sid, id, true);
        }
    }

    pub fn register_existing_browser_tab_for_session(&mut self, sid: &str, id: u64, steal_focus: bool) {
        let server = self.browser_server_for_session(Some(sid));
        self.register_existing_browser_tab_for_owner(&server, sid, id, steal_focus);
    }

    pub(crate) fn register_existing_browser_tab_for_owner(
        &mut self,
        server: &ServerKey,
        sid: &str,
        id: u64,
        steal_focus: bool,
    ) {
        let vec = self.workspace_panes.browser.tabs_entry(server, sid);
        if !vec.contains(&id) {
            vec.push(id);
        }
        let key = panel_key(PLUGIN, &id.to_string());
        if *server != *crate::servers::runtime::active(self) {
            self.append_off_checkout_side_tab(server, sid, &key);
        } else if steal_focus {
            self.open_side_tab_for_session(sid, &key, None, false, false);
        } else {
            self.keeping_keyboard(|s| s.open_side_tab_for_session(sid, &key, None, false, false));
        }
    }

    pub fn close_browser_tab_for_session(&mut self, sid: &str, id: u64, tx: &mut Tx) {
        let server = self
            .browser_tab_owner(id)
            .map(|(k, _)| k.clone())
            .unwrap_or_else(|| self.browser_server_for_session(Some(sid)));
        self.close_browser_tab_for_session_on(&server, sid, id, tx);
    }

    pub(crate) fn close_browser_tab_for_session_on(&mut self, server: &ServerKey, sid: &str, id: u64, tx: &mut Tx) {
        let (composer, side) = (self.composer.focused, self.kernel.slots.get(&crate::panels::SIDE).focus.mode());
        let key = panel_key(PLUGIN, &id.to_string());
        let routed = self.browser_panel_shows(server, sid);
        let was_side = routed && self.side_open();
        let was_bottom = routed && self.bottom_open();
        if routed {
            self.close_side_tab(&key, tx);
        } else if *server == *crate::servers::runtime::active(self) {
            super::poll::close_empty_side_tab(self.session_side_mut(sid), &key);
        } else {
            let root = crate::session_state::tab_root_of(self, server, sid).into_owned();
            if let Some(st) = self.kernel.slots.get_mut(&crate::panels::SIDE).sessions.get_mut(&root) {
                super::poll::close_empty_side_tab(st, &key);
            }
        }
        self.forget_browser_tab(id);
        self.composer.focused = composer;
        if (was_side && !self.side_open()) || (was_bottom && !self.bottom_open()) {
            let s = self.kernel.slots.get_mut(&crate::panels::SIDE);
            if side.is_focused() {
                s.focus.blur();
            }
            s.close_guard.step(crate::panels::CloseTabGuardEvent::Emptied { now: tx.clock() });
        } else {
            self.kernel.slots.get_mut(&crate::panels::SIDE).focus.restore(side);
        }
    }

    /// Closes every live browser tab owned by `(server, sid)` without recording `ClosedSideTab`
    /// (`⇧⌘T`) history (used on permanent session deletion and cross-window tab tear-out so
    /// CEF renderer processes never leak and strips stay clean even for subagent keys).
    pub fn close_browser_tabs_for_session(&mut self, server: &ServerKey, sid: &str) {
        crate::surfaces::mcp_apps::forget_session_on(self, server, sid);
        if self.workspace_panes.browser.session_tabs.is_empty() {
            return;
        }
        let ids = self
            .workspace_panes
            .browser
            .session_tabs
            .remove(&(server.clone(), sid.to_owned()))
            .unwrap_or_default();
        if ids.is_empty() {
            return;
        }
        let root = if *server == *crate::servers::runtime::active(self) {
            self.panel_root(sid).to_owned()
        } else {
            crate::session_state::tab_root_of(self, server, sid).into_owned()
        };
        for id in ids {
            let key = panel_key(PLUGIN, &id.to_string());
            let side = self.kernel.slots.get_mut(&crate::panels::SIDE);
            let mut pruned = false;
            if let Some(st) = side.sessions.get_mut(&root)
                && st.tab_state.tabs.all.iter().any(|k| k == &key)
            {
                super::poll::close_empty_side_tab(st, &key);
                pruned = true;
            }
            if !pruned {
                for st in side.sessions.values_mut() {
                    if st.tab_state.tabs.all.iter().any(|k| k == &key) {
                        super::poll::close_empty_side_tab(st, &key);
                    }
                }
            }
            self.forget_browser_tab(id);
        }
    }

    pub(crate) fn purge_browser_tab_state(&mut self, id: u64) {
        super::rpc::on_tab_closed(self, id);
        self.workspace_panes.browser.proxy_wake_tried.remove(&id);
        self.forget_tab_marks(id);
        self.workspace_panes.browser.active_app_reviews.borrow_mut().remove(&id);
        self.prune_panel_surface_tab(id);
        self.revoke_preview_binding(id);
        self.workspace_panes.browser.session_tabs.retain(|_, ids| {
            ids.retain(|&x| x != id);
            !ids.is_empty()
        });
    }

    /// Page `id`'s tab left its strip: the page closes and any preview server binding revokes.
    pub fn forget_browser_tab(&mut self, id: u64) {
        self.workspace_panes.browser.openers.on_close(id);
        crate::plugin_host::services::browser_contract::revoke_tab(self, id);
        self.purge_browser_tab_state(id);
        if self.workspace_panes.browser.host.tab(id).is_some() {
            self.workspace_panes.browser.host.close_tab(id);
        }
    }

    /// Opens a link's new tab beside `opener_id` in session `(owner, sid)` (`UP-118`, `tab-openers.ts`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_new_browser_tab_beside_for(
        &mut self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        url: &str,
        opener_id: u64,
        front: bool,
        context: browser_pane::ContextKind,
        driver: Option<browser_pane::TabDriver>,
    ) -> u64 {
        let agent_driven = driver.is_some();
        let candidate = browser_pane::resolve_address(url);
        match self.resolve_preview_target_for(owner, sid, None, &candidate, agent_driven) {
            super::preview::PreviewTarget::Preview { display_url, spec } => {
                return self.open_resolved_preview_tab_for(owner, sid, &display_url, spec, None, front, driver);
            }
            super::preview::PreviewTarget::Refused(code) => {
                return self.open_refused_with_driver_for(owner, sid, code, None, front, driver);
            }
            super::preview::PreviewTarget::NotPreview => {}
        }
        let id = self.open_web_or_mock_tab(owner, sid, url, &candidate, false, context, agent_driven, false);
        if let Some(d) = driver {
            self.workspace_panes.browser.host.set_tab_driver(id, d);
        }
        let Some(sid) = sid else { return id };
        if agent_driven {
            self.attach_browser_tab_to_session_for(owner, Some(sid), id, None, front);
            return id;
        }
        self.attach_browser_tab_beside_for(owner, sid, id, opener_id, front);
        id
    }

    fn attach_browser_tab_beside_for(
        &mut self,
        owner: Option<&ServerKey>,
        sid: &str,
        id: u64,
        opener_id: u64,
        front: bool,
    ) {
        let srv = owner
            .cloned()
            .unwrap_or_else(|| self.browser_server_for_session(Some(sid)));
        if srv != *crate::servers::runtime::active(self) {
            self.attach_browser_tab_to_session_for(Some(&srv), Some(sid), id, None, front);
            return;
        }
        let opener_key = panel_key(PLUGIN, &opener_id.to_string());
        let (strip_browser_ids, opener_pane) = {
            let st = self.session_side_mut(sid);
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
            let pane = st.tab_state.tabs.all.contains(&opener_key)
                .then(|| crate::panels::tabs::session_tab_pane(&st.tab_state.tabs, &opener_key));
            (ids, pane)
        };
        let Some(target_pane) = opener_pane else {
            self.attach_browser_tab_to_session_for(Some(&srv), Some(sid), id, None, front);
            return;
        };
        let after_id = self.workspace_panes.browser.openers.placed_after(&strip_browser_ids, opener_id, front);
        let after_key = panel_key(PLUGIN, &after_id.to_string());
        let snap = self.workspace_panes.browser.host.tab(id).map(|t| {
            (t.url.clone(), t.title.clone(), t.loading, t.load_error.is_some())
        });
        self.workspace_panes.browser.openers.record_open(id, opener_id, front, snap);

        let vec = self.workspace_panes.browser.tabs_entry(&srv, sid);
        if let Some(pos) = vec.iter().position(|&x| x == after_id) {
            vec.insert(pos + 1, id);
        } else {
            vec.push(id);
        }

        let key = panel_key(PLUGIN, &id.to_string());
        // The strip is the family's (`App::panel_root`); the tab stays `sid`'s own.
        let strip = self.panel_root(sid).to_owned();
        if front {
            let focused_tab = self.workspace_panes.browser.host.focused_tab_id();
            let shared = self.settings.shared_side_panel;
            let side = self.kernel.slots.get_mut(&crate::panels::SIDE);
            let st = side.sessions.entry(strip.clone()).or_default();
            st.tab_state = crate::panels::tabs::open_session_tab_after(
                &st.tab_state,
                &key,
                &HashSet::new(),
                Some(&after_key),
                Some(target_pane),
            );
            if target_pane == SessionPane::Bottom {
                st.bottom_open = true;
            } else {
                st.visibility.step(true);
                if shared {
                    side.shared_open = Some(true);
                }
            }
            side.focus.focus();
            side.active_pane_focus = target_pane;
            if focused_tab != Some(id) {
                self.workspace_panes.browser.host.focus_tab(id);
            }
            self.workspace_panes.browser.openers.last_selected.insert(strip, id);
        } else {
            // Background tab stays behind the current tab without changing selection or focus.
            let prev_focused = self.workspace_panes.browser.host.focused_tab_id();
            let st = self.session_side_mut(sid);
            st.tab_state.tabs = crate::panels::tabs::append_session_tab(&st.tab_state.tabs, &key, Some(&after_key));
            if let Some(prev) = prev_focused.filter(|&p| p != id) {
                self.workspace_panes.browser.host.focus_tab(prev);
            }
        }
    }

    /// The tab left its strip: it is no longer closing, nor a page-opened tab a later download
    /// could close (READER-12, #581 follow-up b).
    pub(super) fn forget_tab_marks(&mut self, id: u64) {
        self.workspace_panes.browser.closing_tabs.remove(&id);
        self.workspace_panes.browser.page_opened_tabs.remove(&id);
    }

    pub(crate) fn note_browser_addressed(&mut self, id: u64) {
        // The person addressed this tab: it is theirs now, so a download it starts never closes it
        // as a page-opened download-only tab (READER-12, #581 follow-up b).
        self.workspace_panes.browser.page_opened_tabs.remove(&id);
        let blank = self
            .workspace_panes
            .browser
            .host
            .tab(id)
            .is_some_and(|t| t.url.is_empty() || t.url == "about:blank");
        let last = self.browser_tab_owner(id).is_some_and(|(srv, sid)| {
            self.workspace_panes
                .browser
                .tabs_for(srv, sid)
                .and_then(|v| v.last().copied())
                == Some(id)
        });
        self.workspace_panes.browser.openers.on_addressed(blank && last);
    }

    pub(crate) fn sync_browser_openers(&mut self) -> bool {
        let stamp = super::poll_fast::openers_stamp(self);
        if rune::Tracked::untracked(&self.workspace_panes.browser)
            .visibility
            .cache
            .openers_stamp
            .get()
            == Some(stamp)
        {
            return false;
        }
        let mut changed = self.sync_browser_strip_tabs();
        if let Some(sid) = self.panel_session_id()
            && let Some(active) = self.active_browser_tab_id()
            && rune::Tracked::untracked(&self.workspace_panes.browser)
                .openers
                .last_selected
                .get(sid)
                != Some(&active)
        {
            let sid = sid.to_owned();
            let prev = self.workspace_panes.browser.openers.last_selected.insert(sid, active);
            self.workspace_panes.browser.openers.on_select(prev, active);
        }
        if {
            let browser = rune::Tracked::untracked(&self.workspace_panes.browser);
            browser.openers.needs_sync_unnamed(&browser.host)
        } {
            let browser: &mut super::BrowserPane = &mut self.workspace_panes.browser;
            changed |= browser.openers.sync_unnamed(&browser.host);
        }
        // Store the pre-pass stamp so any mutation during this turn re-runs one settle pass
        // (preserving `sync_unnamed`'s two-pass `had_error` resolution).
        rune::Tracked::untracked(&self.workspace_panes.browser)
            .visibility
            .cache
            .openers_stamp
            .set(Some(stamp));
        changed
    }

    /// `UP-148` (`#65322`): keeps every live open browser tab of the page's strip present in it
    /// (the routed session's, and those of the rest of its family: `App::panel_root`), restoring
    /// any tab the strip lost without an explicit close in exact relative order after its
    /// predecessor among its session's tabs.
    fn sync_browser_strip_tabs(&mut self) -> bool {
        if self.workspace_panes.browser.session_tabs.is_empty() {
            return false;
        }
        let crate::Route::Session { server: ref route_srv, .. } = *self.route else {
            return false;
        };
        if *route_srv != *crate::servers::runtime::active(self) {
            return false;
        }
        let Some(sid_ref) = self.panel_session_id() else {
            return false;
        };
        {
            let browser = rune::Tracked::untracked(&self.workspace_panes.browser);
            let side = self.kernel.slots.get(&crate::panels::SIDE);
            let stored = side.sessions.get(sid_ref).map(|st| &st.tab_state.tabs.all);
            let any_missing = browser.session_tabs.iter().any(|((owner_srv, owner_sid), ids)| {
                owner_srv == route_srv
                    && self.panel_root(owner_sid) == sid_ref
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
                return false;
            }
        }
        let sid = sid_ref.to_owned();
        let missing: Vec<(u64, Option<u64>)> = {
            let browser = &self.workspace_panes.browser;
            let side = self.kernel.slots.get(&crate::panels::SIDE);
            let stored = side.sessions.get(&sid).map(|st| &st.tab_state.tabs.all);
            let mut owners: Vec<(&str, &[u64])> = browser
                .session_tabs
                .iter()
                .filter(|((owner_srv, owner_sid), _)| owner_srv == route_srv && self.panel_root(owner_sid) == sid)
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
        };
        if missing.is_empty() {
            return false;
        }
        let st = self.session_side_mut(&sid);
        for (id, after) in missing {
            let key = panel_key(PLUGIN, &id.to_string());
            let after_key = after.map(|prev| panel_key(PLUGIN, &prev.to_string()));
            st.tab_state.tabs = crate::panels::tabs::append_session_tab(&st.tab_state.tabs, &key, after_key.as_deref());
        }
        true
    }

    pub fn browser_tab_unnamed(&self, id: u64) -> bool {
        self.workspace_panes.browser.openers.is_unnamed(id)
    }

    pub(super) fn drain_browser_popups(&mut self) -> bool {
        if !self.workspace_panes.browser.host.has_popup_opens() {
            return false;
        }
        let popups: Vec<_> = self.workspace_panes.browser.host.drain_popup_opens().collect();
        let mut changed = false;
        for popup in popups {
            if crate::plugin_host::native::embeds::is_embed_tab(self, popup.opener_tab_id) {
                continue;
            }
            if self.workspace_panes.browser.host.popup_tab_id() == Some(popup.opener_tab_id) {
                let (ext_id, about_tab) = self
                    .workspace_panes
                    .browser
                    .host
                    .extension_popup()
                    .map(|p| (p.ext_id.to_owned(), p.about_tab))
                    .unwrap_or_default();
                self.workspace_panes.browser.host.close_extension_popup();
                let own_prefix = format!("chrome-extension://{ext_id}/");
                let allowed_ext = !ext_id.is_empty() && popup.url.starts_with(&own_prefix);
                let owner = about_tab
                    .and_then(|t| self.browser_tab_owner(t).map(|(k, s)| (k.clone(), s.to_owned())))
                    .or_else(|| match &*self.route {
                        crate::Route::Session { server, id } => Some((server.clone(), id.clone())),
                        _ => None,
                    });
                if allowed_ext {
                    let new_id = self.workspace_panes.browser.host.open_extension_page_tab(&popup.url);
                    if let Some((srv, sid)) = owner {
                        if let Some(opener) = about_tab {
                            self.attach_browser_tab_beside_for(Some(&srv), &sid, new_id, opener, !popup.background);
                        } else {
                            self.attach_browser_tab_to_session_for(Some(&srv), Some(&sid), new_id, None, !popup.background);
                        }
                    }
                    changed = true;
                } else if browser_policy::destination_origin(&popup.url).is_some() {
                    if let Some(opener) = about_tab {
                        let owner_srv = owner.as_ref().map(|(k, _)| k);
                        let sid = owner.as_ref().map(|(_, s)| s.as_str());
                        let _ = self.open_new_browser_tab_beside_for(
                            owner_srv, sid, &popup.url, opener, !popup.background, browser_pane::ContextKind::Default, None,
                        );
                    } else if let Some((srv, sid)) = owner {
                        let new_id = self.workspace_panes.browser.host.open_tab_with_context(
                            &popup.url, Vec::new(), browser_pane::ContextKind::Default, false, false,
                        );
                        self.attach_browser_tab_to_session_for(Some(&srv), Some(&sid), new_id, None, !popup.background);
                    }
                    changed = true;
                }
                continue;
            }
            let Some((driver, opener_ctx)) = self.browser_context_for_opener(popup.opener_tab_id) else {
                // Opener closed before drain: refuse rather than downgrading to direct `Private`.
                continue;
            };
            let owner = self.browser_tab_owner(popup.opener_tab_id).map(|(k, s)| (k.clone(), s.to_owned()));
            let opened = self.open_new_browser_tab_beside_for(
                owner.as_ref().map(|(k, _)| k),
                owner.as_ref().map(|(_, s)| s.as_str()),
                &popup.url,
                popup.opener_tab_id,
                !popup.background,
                opener_ctx,
                driver,
            );
            self.workspace_panes.browser.page_opened_tabs.insert(opened);
            changed = true;
        }
        changed
    }

    /// A tab a page opened whose first navigation only became the person's download closes once
    /// the download has its place (official `chromium.ts:1076-1083`, `closesUnshown`).
    pub(super) fn close_download_only_tabs(&mut self) -> bool {
        if !rune::Tracked::untracked(&self.workspace_panes.browser).host.has_download_only_tabs() {
            return false;
        }
        let mut changed = false;
        let download_only: Vec<u64> = self.workspace_panes.browser.host.drain_download_only_tabs().collect();
        for tab_id in download_only {
            if crate::plugin_host::native::embeds::is_embed_tab(self, tab_id) {
                continue;
            }
            if self.workspace_panes.browser.page_opened_tabs.remove(&tab_id)
                && let Some((srv, sid)) = self.browser_tab_owner(tab_id).map(|(k, s)| (k.clone(), s.to_owned()))
            {
                self.later(Box::new(move |s: &mut App, tx: &mut rune::Tx| {
                    s.close_browser_tab_for_session_on(&srv, &sid, tab_id, tx);
                }));
                changed = true;
            }
        }
        changed
    }
}
