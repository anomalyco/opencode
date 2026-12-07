//! Chrome-style opener-chain tab placement and initial `"New tab"` title hold (`UP-118`,
//! `anomalyco/opencode` `#65126`, `80d7c17d8e`: `tab-openers.ts`, `pane-machine.ts`).
//!
//! When a user opens a link in a new tab (Cmd/Ctrl-click, middle-click, `target="_blank"`, or
//! context menu "Open link/image in new tab"), the new tab inserts beside its opener (or after
//! the contiguous row of tabs that opener already opened in background order) and keeps `"New tab"`
//! until its document names itself or finishes loading.

use std::collections::{HashMap, HashSet};

use browser_pane::{BrowserHost, BrowserTab};

use crate::panels::{SessionPane, panel_key, tabs::split_panel_key};
use crate::App;

use super::PLUGIN;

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

    pub fn unnamed_ids_sorted(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self.unnamed.keys().copied().collect();
        ids.sort_unstable();
        ids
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

impl App {
    /// Opens a link's new tab beside `opener_id` in session `sid` (`UP-118`, `tab-openers.ts`).
    pub(crate) fn open_new_browser_tab_beside(
        &mut self,
        sid: Option<&str>,
        url: &str,
        opener_id: u64,
        front: bool,
        context: browser_pane::ContextKind,
        driver: Option<browser_pane::TabDriver>,
    ) -> u64 {
        let agent_driven = driver.is_some();
        let candidate = browser_pane::resolve_address(url);
        match self.resolve_preview_target(sid, &candidate, agent_driven) {
            super::preview::PreviewTarget::Preview { display_url, spec } => {
                return self.open_resolved_preview_tab(sid, &display_url, spec, None, front, driver);
            }
            super::preview::PreviewTarget::Refused(code) => {
                return self.open_refused_browser_tab(sid, code, None, front);
            }
            super::preview::PreviewTarget::NotPreview => {}
        }
        let id = if self.use_mock_browser() {
            let refused = browser_pane::refusal(&candidate, &[]);
            let resolved = if refused.is_some() { "about:blank".into() } else { candidate };
            let title = if resolved == "about:blank" { String::new() } else { resolved.clone() };
            let id = self.workspace_panes.browser.host.insert_mock_tab(&resolved, &title, browser_pane::EngineStatus::Ready);
            self.workspace_panes.browser.host.set_mock_history(id, false, false);
            if let Some(why) = refused {
                self.workspace_panes.browser.host.set_mock_refusal(id, why.code());
            }
            id
        } else {
            if !agent_driven && matches!(context, browser_pane::ContextKind::RemoteServer { .. }) {
                super::rpc::grant_remote_navigation(self, sid, &candidate);
            }
            self.workspace_panes.browser.host.open_tab_with_context(url, Vec::new(), context, false, agent_driven)
        };
        if let Some(d) = driver {
            self.workspace_panes.browser.host.set_tab_driver(id, d);
        }
        let Some(sid) = sid else { return id };
        if agent_driven {
            self.attach_browser_tab_to_session(Some(sid), id, None, front);
            return id;
        }
        self.attach_browser_tab_beside(sid, id, opener_id, front);
        id
    }

    fn attach_browser_tab_beside(&mut self, sid: &str, id: u64, opener_id: u64, front: bool) {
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
            self.attach_browser_tab_to_session(Some(sid), id, None, front);
            return;
        };
        let after_id = self.workspace_panes.browser.openers.placed_after(&strip_browser_ids, opener_id, front);
        let after_key = panel_key(PLUGIN, &after_id.to_string());
        let snap = self.workspace_panes.browser.host.tab(id).map(|t| {
            (t.url.clone(), t.title.clone(), t.loading, t.load_error.is_some())
        });
        self.workspace_panes.browser.openers.record_open(id, opener_id, front, snap);

        let vec = self.workspace_panes.browser.session_tabs.entry(sid.to_owned()).or_default();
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
        let last = self.browser_tab_session(id).is_some_and(|sid| {
            self.workspace_panes
                .browser
                .session_tabs
                .get(sid)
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
        let Some(sid_ref) = self.panel_session_id() else {
            return false;
        };
        {
            let browser = rune::Tracked::untracked(&self.workspace_panes.browser);
            let side = self.kernel.slots.get(&crate::panels::SIDE);
            let stored = side.sessions.get(sid_ref).map(|st| &st.tab_state.tabs.all);
            let any_missing = browser.session_tabs.iter().any(|(owner, ids)| {
                self.panel_root(owner) == sid_ref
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
            let mut owners: Vec<&String> = browser.session_tabs.keys().filter(|owner| self.panel_root(owner) == sid).collect();
            owners.sort_unstable();
            let mut missing = Vec::new();
            for owner in owners {
                let live_ids: Vec<u64> = browser.session_tabs[owner]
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
                if allowed_ext {
                    let new_id = self.workspace_panes.browser.host.open_extension_page_tab(&popup.url);
                    let sid = about_tab
                        .and_then(|t| self.browser_tab_session(t).map(str::to_owned))
                        .or_else(|| self.active_session_id().map(str::to_owned));
                    if let Some(sid) = sid {
                        if let Some(opener) = about_tab {
                            self.attach_browser_tab_beside(&sid, new_id, opener, !popup.background);
                        } else {
                            self.attach_browser_tab_to_session(Some(&sid), new_id, None, !popup.background);
                        }
                    }
                    changed = true;
                } else if browser_policy::destination_origin(&popup.url).is_some() {
                    let sid = about_tab
                        .and_then(|t| self.browser_tab_session(t).map(str::to_owned))
                        .or_else(|| self.active_session_id().map(str::to_owned));
                    if let Some(opener) = about_tab {
                        let _ = self.open_new_browser_tab_beside(
                            sid.as_deref(),
                            &popup.url,
                            opener,
                            !popup.background,
                            browser_pane::ContextKind::Default,
                            None,
                        );
                    } else if let Some(sid) = sid {
                        let new_id = self.workspace_panes.browser.host.open_tab_with_context(
                            &popup.url,
                            Vec::new(),
                            browser_pane::ContextKind::Default,
                            false,
                            false,
                        );
                        self.attach_browser_tab_to_session(Some(&sid), new_id, None, !popup.background);
                    }
                    changed = true;
                }
                continue;
            }
            let Some((driver, opener_ctx)) = self.browser_context_for_opener(popup.opener_tab_id) else {
                // Opener closed before drain: refuse rather than downgrading to direct `Private`.
                continue;
            };
            let sid = self.browser_tab_session(popup.opener_tab_id).map(str::to_owned);
            let opened = self.open_new_browser_tab_beside(
                sid.as_deref(),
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
                && let Some(sid) = self.browser_tab_session(tab_id).map(str::to_owned)
            {
                self.later(Box::new(move |s: &mut App, tx: &mut rune::Tx| s.close_browser_tab_for_session(&sid, tab_id, tx)));
                changed = true;
            }
        }
        changed
    }
}
