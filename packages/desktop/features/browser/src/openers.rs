//! Chrome-style opener-chain tab placement and initial `"New tab"` title hold (`UP-118`,
//! `anomalyco/opencode` `#65126`, `80d7c17d8e`: `tab-openers.ts`, `pane-machine.ts`).
//!
//! When a user opens a link in a new tab (Cmd/Ctrl-click, middle-click, `target="_blank"`, or
//! context menu "Open link/image in new tab"), the new tab inserts beside its opener (or after
//! the contiguous row of tabs that opener already opened in background order) and keeps `"New tab"`
//! until its document names itself or finishes loading.

use std::collections::HashMap;

use browser_pane::{BrowserHost, BrowserTab};
use opencode_kit::servers::ServerKey;
use rune::Tx;
use rustc_hash::{FxHashMap, FxHashSet};

use super::BrowserPane;
use super::host::{BrowserSurfaceHost, browser_panel_key};
use super::preview::{
    attach_browser_tab_to_session_for, open_refused_with_driver_for, open_resolved_preview_tab_for,
    resolve_preview_target_for, revoke_preview_binding,
};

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
    openers: FxHashMap<u64, u64>,
    /// Tabs opened from a link whose first document has not named itself yet.
    unnamed: FxHashMap<u64, UnnamedSnap>,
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
        let mut family = FxHashSet::default();
        family.insert(opener);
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
    pub fn tabs_for(&self, server: &ServerKey, sid: &str) -> Option<&[u64]> {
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

/// The `(server, session)` pair page `id` belongs to.
pub fn browser_tab_owner(app: &dyn BrowserSurfaceHost, id: u64) -> Option<(&ServerKey, &str)> {
    app.browser().session_tabs
        .iter()
        .find(|(_, ids)| ids.contains(&id))
        .map(|((srv, sid), _)| (srv, sid.as_str()))
}

/// The session page `id` belongs to.
pub fn browser_tab_session(app: &dyn BrowserSurfaceHost, id: u64) -> Option<&str> {
    browser_tab_owner(app, id).map(|(_, sid)| sid)
}

/// Whether `(server, sid)`'s side panel is currently shown on the routed page.
pub fn browser_panel_shows(app: &dyn BrowserSurfaceHost, server: &ServerKey, sid: &str) -> bool {
    app.routed_session().is_some_and(|(rsrv, _)| rsrv == server)
        && *server == *app.active_server()
        && app.panel_shows(sid)
}

/// Session `sid`'s active browser tab on the currently checked-out server.
pub fn active_browser_tab_for_session(app: &dyn BrowserSurfaceHost, sid: &str) -> Option<u64> {
    active_browser_tab_for_session_on(app, app.active_server(), sid)
}

/// Session `sid`'s active browser tab on `server`: the one its side panel has selected,
/// strictly when owned by `(server, sid)`.
pub fn active_browser_tab_for_session_on(app: &dyn BrowserSurfaceHost, server: &ServerKey, sid: &str) -> Option<u64> {
    let root = if *server == *app.active_server() {
        std::borrow::Cow::Borrowed(app.panel_root(sid))
    } else {
        app.tab_root_of(server, sid)
    };
    app.strip_browser_tab(&root).filter(|&id| browser_tab_owner(app, id) == Some((server, sid)))
}

/// Best default browser tab for `sid` on the checked-out server: its active browser tab,
/// else the host's focused tab when owned by `(active, sid)`, else its most recent live non-embed tab.
pub fn default_browser_tab_for_session(app: &dyn BrowserSurfaceHost, sid: &str) -> Option<u64> {
    let active = app.active_server();
    let owned = |id: u64| {
        browser_tab_owner(app, id) == Some((active, sid))
            && !app.is_embed_tab( id)
    };
    active_browser_tab_for_session_on(app, active, sid)
        .or_else(|| app.browser().host.focused_tab_id().filter(|&id| owned(id)))
        .or_else(|| {
            app.browser().tabs_for(active, sid)?
                .iter()
                .rev()
                .copied()
                .find(|&id| app.browser().host.tab(id).is_some() && owned(id))
        })
}

/// Appends `key` to an off-checkout session's `SIDE` strip without mutating active-server focus.
pub fn append_off_checkout_side_tab(app: &mut dyn BrowserSurfaceHost, server: &ServerKey, sid: &str, key: &str) {
    app.append_off_checkout_side_tab(server, sid, key);
}

/// Opens `key` in `(server, sid)`'s side strip keeping keyboard focus, or appends without
/// touching active-server pane focus when `server` is not currently checked out.
pub fn open_side_tab_for_owner_keeping_keyboard(app: &mut dyn BrowserSurfaceHost, server: &ServerKey, sid: &str, key: &str) {
    if *server == *app.active_server() {
        app.open_side_tab_for_session_keeping_keyboard(sid, key, None, false, false);
    } else {
        app.append_off_checkout_side_tab(server, sid, key);
    }
}

pub fn register_existing_browser_tab(app: &mut dyn BrowserSurfaceHost, id: u64) {
    let routed = app.routed_session().map(|(server, id)| (server.clone(), id.to_owned()));
    if let Some((server, sid)) = routed {
        register_existing_browser_tab_for_owner(app, &server, &sid, id, true);
    }
}

pub fn register_existing_browser_tab_for_session(app: &mut dyn BrowserSurfaceHost, sid: &str, id: u64, steal_focus: bool) {
    let server = app.browser_server_for_session(Some(sid));
    register_existing_browser_tab_for_owner(app, &server, sid, id, steal_focus);
}

pub fn register_existing_browser_tab_for_owner(
    app: &mut dyn BrowserSurfaceHost,
    server: &ServerKey,
    sid: &str,
    id: u64,
    steal_focus: bool,
) {
    let vec = app.browser_mut().tabs_entry(server, sid);
    if !vec.contains(&id) {
        vec.push(id);
    }
    let key = browser_panel_key(id);
    if *server != *app.active_server() {
        app.append_off_checkout_side_tab(server, sid, &key);
    } else if steal_focus {
        app.open_side_tab_for_session(sid, &key, None, false, false);
    } else {
        app.open_side_tab_for_session_keeping_keyboard(sid, &key, None, false, false);
    }
}

pub fn close_browser_tab_for_session(app: &mut dyn BrowserSurfaceHost, sid: &str, id: u64, tx: &mut Tx) {
    let server = app
        .browser_tab_owner(id)
        .map(|(k, _)| k.clone())
        .unwrap_or_else(|| app.browser_server_for_session(Some(sid)));
    close_browser_tab_for_session_on(app, &server, sid, id, tx);
}

pub fn close_browser_tab_for_session_on(app: &mut dyn BrowserSurfaceHost, server: &ServerKey, sid: &str, id: u64, tx: &mut Tx) {
    let routed = browser_panel_shows(app, server, sid);
    app.close_browser_strip_tab_and_forget(server, sid, id, routed, tx);
}

/// Closes every live browser tab owned by `(server, sid)` without recording `ClosedSideTab`
/// (`⇧⌘T`) history (used on permanent session deletion and cross-window tab tear-out so
/// CEF renderer processes never leak and strips stay clean even for subagent keys).
pub fn close_browser_tabs_for_session(app: &mut dyn BrowserSurfaceHost, server: &ServerKey, sid: &str) {
    app.forget_mcp_apps_session_on( server, sid);
    if app.browser().session_tabs.is_empty() {
        return;
    }
    let ids = app.browser_mut().session_tabs
        .remove(&(server.clone(), sid.to_owned()))
        .unwrap_or_default();
    if ids.is_empty() {
        return;
    }
    let root = if *server == *app.active_server() {
        app.panel_root(sid).to_owned()
    } else {
        app.tab_root_of( server, sid).into_owned()
    };
    for id in ids {
        let key = browser_panel_key(id);
        app.remove_browser_tab_from_strips(&root, &key);
        forget_browser_tab(app, id);
    }
}

pub fn purge_browser_tab_state(app: &mut dyn BrowserSurfaceHost, id: u64) {
    crate::browse::on_tab_closed(app.browser_untracked().browse_window_id, id);
    app.rpc_on_tab_closed(id);
    app.browser_mut().proxy_wake_tried.remove(&id);
    forget_tab_marks(app, id);
    app.browser().active_app_reviews.borrow_mut().remove(&id);
    super::poll::prune_panel_surface_tab(app, id);
    revoke_preview_binding(app, id);
    app.browser_mut().session_tabs.retain(|_, ids| {
        ids.retain(|&x| x != id);
        !ids.is_empty()
    });
}

/// Page `id`'s tab left its strip: the page closes and any preview server binding revokes.
pub fn forget_browser_tab(app: &mut dyn BrowserSurfaceHost, id: u64) {
    app.browser_mut().openers.on_close(id);
    app.revoke_browser_contract_tab( id);
    purge_browser_tab_state(app, id);
    if app.browser().host.tab(id).is_some() {
        app.browser_mut().host.close_tab(id);
    }
}

/// Opens a link's new tab beside `opener_id` in session `(owner, sid)` (`UP-118`, `tab-openers.ts`).
#[allow(clippy::too_many_arguments)]
pub fn open_new_browser_tab_beside_for(
    app: &mut dyn BrowserSurfaceHost,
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
    match resolve_preview_target_for(app, owner, sid, None, &candidate, agent_driven) {
        super::preview::PreviewTarget::Preview { display_url, spec } => {
            return open_resolved_preview_tab_for(app, owner, sid, &display_url, spec, None, front, driver);
        }
        super::preview::PreviewTarget::Refused(code) => {
            return open_refused_with_driver_for(app, owner, sid, code, None, front, driver);
        }
        super::preview::PreviewTarget::NotPreview => {}
    }
    let id = app.open_web_or_mock_tab(owner, sid, url, &candidate, false, context, agent_driven, false);
    crate::browse::pairing::on_new_browser_tab_opened(app);
    if let Some(d) = driver {
        app.browser_mut().host.set_tab_driver(id, d);
    }
    let Some(sid) = sid else { return id };
    if agent_driven {
        attach_browser_tab_to_session_for(app, owner, Some(sid), id, None, front);
        return id;
    }
    attach_browser_tab_beside_for(app, owner, sid, id, opener_id, front);
    id
}

fn attach_browser_tab_beside_for(
    app: &mut dyn BrowserSurfaceHost,
    owner: Option<&ServerKey>,
    sid: &str,
    id: u64,
    opener_id: u64,
    front: bool,
) {
    let srv = owner
        .cloned()
        .unwrap_or_else(|| app.browser_server_for_session(Some(sid)));
    if srv != *app.active_server() {
        attach_browser_tab_to_session_for(app, Some(&srv), Some(sid), id, None, front);
        return;
    }
    let opener_key = browser_panel_key(opener_id);
    let (strip_browser_ids, opener_pane) = app.session_strip_browser_ids_and_pane(sid, &opener_key);
    let Some(target_pane) = opener_pane else {
        attach_browser_tab_to_session_for(app, Some(&srv), Some(sid), id, None, front);
        return;
    };
    let after_id = app.browser().openers.placed_after(&strip_browser_ids, opener_id, front);
    let after_key = browser_panel_key(after_id);
    let snap = app.browser().host.tab(id).map(|t| {
        (t.url.clone(), t.title.clone(), t.loading, t.load_error.is_some())
    });
    app.browser_mut().openers.record_open(id, opener_id, front, snap);

    let vec = app.browser_mut().tabs_entry(&srv, sid);
    if let Some(pos) = vec.iter().position(|&x| x == after_id) {
        vec.insert(pos + 1, id);
    } else {
        vec.push(id);
    }

    let key = browser_panel_key(id);
    // The strip is the family's (`panel_root`); the tab stays `sid`'s own.
    let strip = app.panel_root(sid).to_owned();
    if front {
        let focused_tab = app.browser().host.focused_tab_id();
        app.insert_strip_tab_beside(&strip, sid, &key, &after_key, target_pane, true);
        if focused_tab != Some(id) {
            app.browser_mut().host.focus_tab(id);
        }
        app.browser_mut().openers.last_selected.insert(strip, id);
    } else {
        // Background tab stays behind the current tab without changing selection or focus.
        let prev_focused = app.browser().host.focused_tab_id();
        app.insert_strip_tab_beside(&strip, sid, &key, &after_key, target_pane, false);
        if let Some(prev) = prev_focused.filter(|&p| p != id) {
            app.browser_mut().host.focus_tab(prev);
        }
    }
}

/// The tab left its strip: it is no longer closing, nor a page-opened tab a later download
/// could close (READER-12, #581 follow-up b).
pub(super) fn forget_tab_marks(app: &mut dyn BrowserSurfaceHost, id: u64) {
    app.browser_mut().closing_tabs.remove(&id);
    app.browser_mut().page_opened_tabs.remove(&id);
}

pub fn note_browser_addressed(app: &mut dyn BrowserSurfaceHost, id: u64) {
    // The person addressed this tab: it is theirs now, so a download it starts never closes it
    // as a page-opened download-only tab (READER-12, #581 follow-up b).
    app.browser_mut().page_opened_tabs.remove(&id);
    let blank = app.browser().host
        .tab(id)
        .is_some_and(|t| t.url.is_empty() || t.url == "about:blank");
    let last = browser_tab_owner(app, id).is_some_and(|(srv, sid)| {
        app.browser().tabs_for(srv, sid)
            .and_then(|v| v.last().copied())
            == Some(id)
    });
    app.browser_mut().openers.on_addressed(blank && last);
}

pub fn sync_browser_openers(app: &mut dyn BrowserSurfaceHost) -> bool {
    let stamp = super::poll_fast::openers_stamp(app);
    if app.browser_untracked()
        .visibility
        .cache
        .openers_stamp
        .get()
        == Some(stamp)
    {
        return false;
    }
    let mut changed = sync_browser_strip_tabs(app);
    if let Some(sid) = app.panel_session_id()
        && let Some(active) = app.active_browser_tab_id()
        && app.browser_untracked()
            .openers
            .last_selected
            .get(sid)
            != Some(&active)
    {
        let sid = sid.to_owned();
        let prev = app.browser_mut().openers.last_selected.insert(sid, active);
        app.browser_mut().openers.on_select(prev, active);
    }
    if {
        let browser = app.browser_untracked();
        browser.openers.needs_sync_unnamed(&browser.host)
    } {
        let browser = app.browser_mut();
        changed |= browser.openers.sync_unnamed(&browser.host);
    }
    // Store the pre-pass stamp so any mutation during this turn re-runs one settle pass
    // (preserving `sync_unnamed`'s two-pass `had_error` resolution).
    app.browser_untracked()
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
fn sync_browser_strip_tabs(app: &mut dyn BrowserSurfaceHost) -> bool {
    if app.browser().session_tabs.is_empty() {
        return false;
    }
    let Some((route_srv, _)) = app.routed_session() else {
        return false;
    };
    if *route_srv != *app.active_server() {
        return false;
    }
    let Some(sid_ref) = app.panel_session_id() else {
        return false;
    };
    let missing = app.find_missing_strip_browser_tabs(sid_ref, route_srv);
    if missing.is_empty() {
        return false;
    }
    let sid = sid_ref.to_owned();
    app.append_strip_tabs(&sid, &missing);
    true
}

pub fn browser_tab_unnamed(app: &dyn BrowserSurfaceHost, id: u64) -> bool {
    app.browser().openers.is_unnamed(id)
}

pub(super) fn drain_browser_popups(app: &mut dyn BrowserSurfaceHost) -> bool {
    if !app.browser().host.has_popup_opens() {
        return false;
    }
    let popups: Vec<_> = app.browser_mut().host.drain_popup_opens().collect();
    let mut changed = false;
    for popup in popups {
        if app.is_embed_tab( popup.opener_tab_id) {
            continue;
        }
        if app.browser().host.popup_tab_id() == Some(popup.opener_tab_id) {
            let (ext_id, about_tab) = app.browser().host
                .extension_popup()
                .map(|p| (p.ext_id.to_owned(), p.about_tab))
                .unwrap_or_default();
            app.browser_mut().host.close_extension_popup();
            let own_prefix = format!("chrome-extension://{ext_id}/");
            let allowed_ext = !ext_id.is_empty() && popup.url.starts_with(&own_prefix);
            let owner = about_tab
                .and_then(|t| browser_tab_owner(app, t).map(|(k, s)| (k.clone(), s.to_owned())))
                .or_else(|| app.routed_session().map(|(server, id)| (server.clone(), id.to_owned())));
            if allowed_ext {
                let new_id = app.browser_mut().host.open_extension_page_tab(&popup.url);
                if let Some((srv, sid)) = owner {
                    if let Some(opener) = about_tab {
                        attach_browser_tab_beside_for(app, Some(&srv), &sid, new_id, opener, !popup.background);
                    } else {
                        attach_browser_tab_to_session_for(app, Some(&srv), Some(&sid), new_id, None, !popup.background);
                    }
                }
                changed = true;
            } else if browser_policy::destination_origin(&popup.url).is_some() {
                if let Some(opener) = about_tab {
                    let owner_srv = owner.as_ref().map(|(k, _)| k);
                    let sid = owner.as_ref().map(|(_, s)| s.as_str());
                    let _ = open_new_browser_tab_beside_for(app,
                        owner_srv, sid, &popup.url, opener, !popup.background, browser_pane::ContextKind::Default, None,
                    );
                } else if let Some((srv, sid)) = owner {
                    let new_id = app.browser_mut().host.open_tab_with_context(
                        &popup.url, Vec::new(), browser_pane::ContextKind::Default, false, false,
                    );
                    attach_browser_tab_to_session_for(app, Some(&srv), Some(&sid), new_id, None, !popup.background);
                }
                changed = true;
            }
            continue;
        }
        let Some((driver, opener_ctx)) = app.browser_context_for_opener(popup.opener_tab_id) else {
            // Opener closed before drain: refuse rather than downgrading to direct `Private`.
            continue;
        };
        let owner = browser_tab_owner(app, popup.opener_tab_id).map(|(k, s)| (k.clone(), s.to_owned()));
        let opened = open_new_browser_tab_beside_for(app,
            owner.as_ref().map(|(k, _)| k),
            owner.as_ref().map(|(_, s)| s.as_str()),
            &popup.url,
            popup.opener_tab_id,
            !popup.background,
            opener_ctx,
            driver,
        );
        app.browser_mut().page_opened_tabs.insert(opened);
        crate::browse::on_popup_opened(app.browser_untracked().browse_window_id, popup.opener_tab_id, opened, &popup.url);
        changed = true;
    }
    changed
}

/// A tab a page opened whose first navigation only became the person's download closes once
/// the download has its place (official `chromium.ts:1076-1083`, `closesUnshown`).
pub(super) fn close_download_only_tabs(app: &mut dyn BrowserSurfaceHost) -> bool {
    if !app.browser_untracked().host.has_download_only_tabs() {
        return false;
    }
    let mut changed = false;
    let download_only: Vec<u64> = app.browser_mut().host.drain_download_only_tabs().collect();
    for tab_id in download_only {
        if app.is_embed_tab( tab_id) {
            continue;
        }
        if app.browser_mut().page_opened_tabs.remove(&tab_id)
            && let Some((srv, sid)) = browser_tab_owner(app, tab_id).map(|(k, s)| (k.clone(), s.to_owned()))
        {
            app.defer(Box::new(move |s: &mut dyn BrowserSurfaceHost, tx: &mut rune::Tx| {
                close_browser_tab_for_session_on(s, &srv, &sid, tab_id, tx);
            }));
            changed = true;
        }
    }
    changed
}
