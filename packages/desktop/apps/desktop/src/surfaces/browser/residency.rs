//! Desktop Tier 2 CDP Freeze, Tier 3 Hibernation triggers/blockers, and seamless user/extension wake.

use std::time::Duration;

use browser_pane::{ContextKind, DownloadState, PermissionKind, SiteSetting, TabResidency};
use rune::time::Instant;

use crate::App;

/// How long a hidden browser tab retains its last-frame GPU/CPU surface snapshot before dropping it.
pub const DROP_HIDDEN_SURFACE_AFTER: Duration = Duration::from_secs(60);

/// How long an eligible hidden browser tab stays unfrozen before Tier 2 CDP Freeze triggers.
pub const FREEZE_AFTER: Duration = Duration::from_secs(120);

/// How long an eligible hidden/frozen browser tab stays inactive before Tier 3 Hibernation triggers.
pub const HIBERNATE_AFTER: Duration = Duration::from_secs(15 * 60);

enum ResidencyCacheLookup {
    Skip,
    Hit(Option<Instant>),
    Miss(Option<super::poll_fast::ResidencyWakeStamp>),
}

/// Blockers common to Tier 2 freeze and both idle and session-close Tier 3 hibernation.
fn has_common_tab_blockers(browser: &super::BrowserPane, t: &browser_pane::BrowserTab, tab_id: u64) -> bool {
    let host = &browser.host;
    !t.has_engine_tab()
        || !t.engine_confirmed()
        || t.loading
        || t.prompts.waiting_on_user()
        || t.files.iter().any(|f| f.state == DownloadState::Pending)
        || browser.save_dialog_open
        || host.has_download_save_requests()
        || browser.devtools.values().any(|p| p.tab_id == tab_id)
        || host.has_extension_popup_for(tab_id)
        || host.is_tab_unthrottled(tab_id)
}

/// Additional O(1) blockers for idle background freeze and hibernation.
fn has_idle_tab_blockers(browser: &super::BrowserPane, t: &browser_pane::BrowserTab, tab_id: u64) -> bool {
    let host = &browser.host;
    host.visible_tabs().contains(&tab_id)
        || browser.visibility.occluded_pane_tabs.contains(&tab_id)
        || t.audible
        || t.inspecting
        || browser.overlay.active_for(tab_id)
        || browser.active_app_reviews.borrow().contains_key(&tab_id)
        || host.tab_has_notification_grant(tab_id)
        || t.prompts.visit_permissions.iter().any(|((_, kind), setting)| {
            *setting == SiteSetting::Allow && matches!(kind, PermissionKind::Camera | PermissionKind::Microphone)
        })
}

/// True when `tab_id` is currently selected in an open pane (`Side`, `Split`, `Bottom`) of the
/// active panel session (including while temporarily covered by Settings, narrow layout, or OS
/// window occlusion/minimization) so its Frame-0 snapshot must remain retained across occlusion.
pub(super) fn is_selected_in_open_pane(app: &App, browser: &super::BrowserPane, tab_id: u64) -> bool {
    let (side_open, bottom_open) = (app.side_open(), app.bottom_open());
    if !side_open && !bottom_open {
        return false;
    }
    let Some(sid) = app.panel_session_id() else {
        return false;
    };
    let side = app.kernel.slots.untracked(&crate::panels::SIDE);
    let Some(tabs) = side.sessions.get(sid).map(|st| &st.tab_state.tabs) else {
        return false;
    };
    let panel_surfaces = browser.panel_surfaces.borrow();
    let matches_key = |key: &str| -> bool {
        if let Some((plugin, tid)) = crate::panels::split_panel_key(key)
            && plugin == super::PLUGIN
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
        let act_pane = crate::panels::tabs::session_tab_pane(tabs, act);
        if super::poll::pane_is_open(act_pane, side_open, bottom_open) && matches_key(act) {
            return true;
        }
    }
    for pane in crate::panels::SESSION_PANES {
        if super::poll::pane_is_open(pane, side_open, bottom_open)
            && let Some(sel) = tabs.selected.get(&pane)
            && crate::panels::tabs::session_tab_pane(tabs, sel) == pane
            && matches_key(sel)
        {
            return true;
        }
    }
    false
}

/// Pure eligibility predicate for 60 s background hidden-surface snapshot eviction: protects the
/// focused tab, tabs selected in open panes (even while covered by Settings or another window),
/// occluded pane tabs, active overlays, unthrottled tabs, and mounted embeds.
fn can_drop_hidden_surface(app: &App, tab_id: u64) -> bool {
    let browser = rune::Tracked::untracked(&app.workspace_panes.browser);
    let host = &browser.host;
    !host.visible_tabs().contains(&tab_id)
        && !host.is_tab_unthrottled(tab_id)
        && host.focused_tab_id() != Some(tab_id)
        && !browser.visibility.occluded_pane_tabs.contains(&tab_id)
        && !browser.overlay.active_for(tab_id)
        && !crate::plugin_host::native::embeds::is_embed_tab(app, tab_id)
        && !is_selected_in_open_pane(app, browser, tab_id)
}

/// Pure eligibility predicate for Tier 2 CDP Freeze on `tab_id`.
pub fn can_freeze_tab(app: &App, tab_id: u64) -> bool {
    let browser = &app.workspace_panes.browser;
    let host = &browser.host;
    if !host.has_live_sidecar() {
        return false;
    }
    let Some(t) = host.tab(tab_id) else { return false };
    !has_common_tab_blockers(browser, t, tab_id) && !has_idle_tab_blockers(browser, t, tab_id)
}

fn can_hibernate_tab_inner(app: &App, tab_id: u64, for_session_close: bool, check_session_busy: bool) -> bool {
    let browser = &app.workspace_panes.browser;
    let host = &browser.host;
    if !host.has_live_sidecar() || !host.engine_tab_hibernation() {
        return false;
    }
    let Some(t) = host.tab(tab_id) else { return false };
    if matches!(t.residency(), TabResidency::Hibernated { .. } | TabResidency::Waking)
        || t.refusal.is_some()
        || has_common_tab_blockers(browser, t, tab_id)
        || t.url.is_empty()
        || t.url.eq_ignore_ascii_case("about:blank")
        || browser.openers.is_unnamed(tab_id)
    {
        return false;
    }
    if !for_session_close && (matches!(t.context, ContextKind::Private) || has_idle_tab_blockers(browser, t, tab_id)) {
        return false;
    }
    let busy = if check_session_busy {
        super::rpc::is_tab_or_session_busy(app, tab_id)
    } else {
        super::rpc::is_tab_rpc_busy(app, tab_id)
    };
    if busy {
        return false;
    }
    if for_session_close {
        // Explicit session close/archive intentionally hibernates `ContextKind::Private` and
        // `RemoteServer` tabs too (matching official `pane-machine.ts` `release-pages` disposal).
        return true;
    }
    // Keep the last live tab of an open `RemoteServer` at Tier 2 Freeze so remote cookies survive.
    if let ContextKind::RemoteServer { server_id, .. } = &t.context {
        let has_other_live = host.tabs().iter().any(|other| {
            other.id != tab_id
                && other.has_engine_tab()
                && !other.residency().is_hibernated()
                && matches!(&other.context, ContextKind::RemoteServer { server_id: oid, .. } if oid == server_id)
        });
        if !has_other_live {
            return false;
        }
    }
    true
}

/// Pure eligibility predicate for Tier 3 Hibernation (`HostMsg::HibernateTab`) on `tab_id`.
pub fn can_hibernate_tab(app: &App, tab_id: u64, for_session_close: bool) -> bool {
    can_hibernate_tab_inner(app, tab_id, for_session_close, true)
}

impl App {
    /// Canonical Tier 3 hibernation: ensures `tab_id` is hidden, tears down its CEF browser via
    /// `BrowserHost::hibernate_tab`, revokes any in-flight preview fetch binding, and notifies
    /// `browser::rpc::on_tab_hibernated` (clearing frames/refs and bumping generation ON HIBERNATE).
    pub fn hibernate_browser_tab(&mut self, tab_id: u64) -> bool {
        let can_attempt = {
            let host = &self.workspace_panes.browser.host;
            host.has_live_sidecar()
                && host.engine_tab_hibernation()
                && !host.is_tab_unthrottled(tab_id)
                && host.tab(tab_id).is_some_and(|t| {
                    t.has_engine_tab()
                        && !t.loading
                        && !matches!(t.residency(), TabResidency::Hibernated { .. })
                })
        };
        if !can_attempt {
            return false;
        }
        if self.workspace_panes.browser.host.visible_tabs().contains(&tab_id) {
            let next: Vec<u64> = self
                .workspace_panes
                .browser
                .host
                .visible_tabs()
                .iter()
                .copied()
                .filter(|&id| id != tab_id)
                .collect();
            self.workspace_panes.browser.host.set_visible_tabs(&next);
        }
        if !self.workspace_panes.browser.host.hibernate_tab(tab_id) {
            return false;
        }
        self.revoke_preview_binding(tab_id);
        super::rpc::on_tab_hibernated(self, tab_id);
        true
    }

    /// Hibernates previously resolved browser tab IDs using strictly window-wide state.
    pub(crate) fn hibernate_browser_tab_ids(&mut self, tab_ids: &[u64]) {
        for &tab_id in tab_ids {
            self.hibernate_browser_tab(tab_id);
        }
    }

    fn is_bare_browser_owner_open_or_routed(&self, owner: &str) -> bool {
        self.tabs.iter().any(|t| !t.is_draft() && t.id == owner)
            || matches!(&*self.route, crate::Route::Session { id, .. } if id == owner)
    }

    fn is_browser_owner_open_or_routed(&self, owner: &str) -> bool {
        if self.is_bare_browser_owner_open_or_routed(owner) {
            return true;
        }
        let in_open_tab = self.tabs.iter().any(|t| {
            !t.is_draft() && self.ancestors(owner).any(|a| a == t.id)
        });
        let is_routed = matches!(&*self.route, crate::Route::Session { id, .. }
            if self.ancestors(id).any(|a| a == owner)
                || self.ancestors(owner).any(|a| a == id.as_str())
        );
        in_open_tab || is_routed
    }

    /// Collects eligible live browser tab IDs for `sid` and its subagent family on the currently
    /// checked-out server, evaluating both ancestry and `can_hibernate_tab` against `self`.
    pub(crate) fn eligible_browser_tabs_to_hibernate(&self, sid: &str) -> Vec<u64> {
        self.workspace_panes
            .browser
            .session_tabs
            .iter()
            .filter(|(owner, _)| {
                (*owner == sid || self.ancestors(owner).any(|a| a == sid))
                    && !self.is_browser_owner_open_or_routed(owner)
            })
            .flat_map(|(_, ids)| ids.iter().copied())
            .filter(|&tab_id| can_hibernate_tab(self, tab_id, true))
            .collect()
    }

    /// Collects eligible live browser tab IDs owned directly by the exact bare session ID `sid`
    /// without consulting any server checkout's `ancestors` or session/subtree busyness, keeping
    /// all window-wide tab blockers and direct per-tab RPC busy checks.
    pub(crate) fn eligible_browser_tabs_to_hibernate_exact(&self, sid: &str) -> Vec<u64> {
        if self.is_bare_browser_owner_open_or_routed(sid) {
            return Vec::new();
        }
        let Some(ids) = self.workspace_panes.browser.session_tabs.get(sid) else {
            return Vec::new();
        };
        ids.iter()
            .copied()
            .filter(|&tab_id| can_hibernate_tab_inner(self, tab_id, true, false))
            .collect()
    }

    /// Hibernates eligible live browser tabs belonging to session `sid` and its subagent family
    /// on the currently checked-out server (matching official `pane-machine.ts`
    /// `session.presence { listed: false }` -> `release-pages`), skipping any child subagent
    /// whose own tab or family route is still open.
    /// Preserves `BrowserTab` metadata and strip entries so `reopen_tab` and Undo Archive restore them.
    pub fn hibernate_browser_tabs_for_session(&mut self, sid: &str) {
        let ids = self.eligible_browser_tabs_to_hibernate(sid);
        self.hibernate_browser_tab_ids(&ids);
    }

    /// Called from `App::rest`: hibernates any remaining live browser tabs whose owning session
    /// is neither open in `self.tabs` nor currently routed (catches tabs that were busy/loading
    /// when their session tab closed and later became idle).
    pub fn hibernate_orphaned_browser_tabs(&mut self) {
        let host = &self.workspace_panes.browser.host;
        if !host.has_live_sidecar() || !host.engine_tab_hibernation() {
            return;
        }
        let candidates: Vec<u64> = self
            .workspace_panes
            .browser
            .session_tabs
            .iter()
            .filter(|(owner, _)| !self.is_browser_owner_open_or_routed(owner))
            .flat_map(|(_, ids)| ids.iter().copied())
            .collect();
        for tab_id in candidates {
            if can_hibernate_tab(self, tab_id, true) {
                self.hibernate_browser_tab(tab_id);
            }
        }
    }

    /// Returns `false` when `tab_id` is a remote/artifact preview whose owning server is offline
    /// or signed out so callers never spawn a CEF browser into a sticky 403.
    pub(super) fn preview_server_ready_for_wake(&self, tab_id: u64) -> bool {
        let needs_server = self
            .workspace_panes
            .browser
            .host
            .tab(tab_id)
            .and_then(|t| t.preview_spec.as_ref())
            .is_some_and(|spec| {
                matches!(
                    spec,
                    browser_pane::PreviewSpec::Remote { .. }
                        | browser_pane::PreviewSpec::Artifact { .. }
                )
            });
        if !needs_server {
            return true;
        }
        let sid = self.browser_tab_session(tab_id);
        self.preview_server_for(sid).is_some()
    }

    /// Re-establishes `PreviewTabBinding` if a live preview tab lost its binding (e.g. after
    /// server sign-out/reconnect) before issuing a user reload.
    pub fn ensure_preview_binding(&mut self, tab_id: u64) {
        let needs_bind = self
            .workspace_panes
            .browser
            .host
            .tab(tab_id)
            .is_some_and(|t| t.preview_spec.is_some())
            && !self.workspace_panes.browser.preview_bindings.contains_key(&tab_id);
        if needs_bind {
            let sid = self.browser_tab_session(tab_id).map(str::to_owned);
            self.bind_preview_tab(tab_id, sid.as_deref());
        }
    }

    /// Wakes a hibernated browser tab at its preserved URL and context, re-establishing any
    /// `PreviewTabBinding` for isolated preview/artifact tabs first. Fails closed without spawning
    /// a CEF browser when a remote/artifact preview's owning server is signed out or offline.
    pub fn wake_browser_tab(&mut self, tab_id: u64, focused: bool) -> bool {
        let (is_preview, remote_grant) = self
            .workspace_panes
            .browser
            .host
            .tab(tab_id)
            .filter(|t| t.residency().is_hibernated())
            .map(|t| {
                let is_preview = t.preview_spec.is_some();
                let remote_url = (!t.prompts.agent_driven
                    && matches!(t.context, ContextKind::RemoteServer { .. }))
                .then(|| t.url.clone());
                (is_preview, remote_url)
            })
            .unwrap_or((false, None));
        if is_preview {
            if !self.preview_server_ready_for_wake(tab_id) {
                return false;
            }
            let sid = self.browser_tab_session(tab_id).map(str::to_owned);
            self.bind_preview_tab(tab_id, sid.as_deref());
        }
        if let Some(url) = remote_grant {
            let sid = self.browser_tab_session(tab_id).map(str::to_owned);
            super::rpc::grant_remote_navigation(self, sid.as_deref(), &url);
        }
        let woke = self.workspace_panes.browser.host.wake_tab(tab_id, focused);
        if !woke && is_preview {
            self.revoke_preview_binding(tab_id);
        }
        woke
    }

    /// Wakes a hibernated non-preview browser tab directly to `url` in `context`.
    pub fn wake_browser_tab_to_url(
        &mut self,
        tab_id: u64,
        url: &str,
        context: ContextKind,
        focused: bool,
    ) -> bool {
        self.workspace_panes
            .browser
            .host
            .wake_tab_to_url(tab_id, url, context, focused)
    }

    fn lookup_residency_cache(&self, now: Instant, connected: bool) -> ResidencyCacheLookup {
        let browser = rune::Tracked::untracked(&self.workspace_panes.browser);
        let host = &browser.host;
        let can_manage_tiers = connected && host.engine_tab_hibernation();
        if host.tabs().is_empty() || (!can_manage_tiers && !host.has_retained_hidden_surfaces()) {
            return ResidencyCacheLookup::Skip;
        }
        let reviews_empty = browser.active_app_reviews.borrow().is_empty();
        let stamp = reviews_empty.then(|| super::poll_fast::residency_wake_stamp(self, connected));
        if let Some(s) = stamp {
            if let Some((prev, wake)) = browser.visibility.cache.residency_wake.get()
                && prev == s
                && wake.is_none_or(|at| now < at)
            {
                return ResidencyCacheLookup::Hit(wake);
            }
        } else {
            browser.visibility.cache.residency_wake.set(None);
        }
        ResidencyCacheLookup::Miss(stamp)
    }

    /// Drops retained hidden tab surfaces reaching [`DROP_HIDDEN_SURFACE_AFTER`], freezes eligible
    /// `Hidden` tabs reaching [`FREEZE_AFTER`], and hibernates eligible `Hidden`/`Frozen` tabs
    /// reaching [`HIBERNATE_AFTER`]. Read-only fast exit when no tab is due so
    /// `Tracked<BrowserPane>` is never dirtied needlessly.
    pub(crate) fn tick_browser_residency_at(&mut self, now: Instant, connected: bool) {
        let ResidencyCacheLookup::Miss(stamp) = self.lookup_residency_cache(now, connected) else { return };
        let browser = rune::Tracked::untracked(&self.workspace_panes.browser);
        let host = &browser.host;
        let can_manage_tiers = connected && host.engine_tab_hibernation();
        let floor = now + Duration::from_secs(1);
        let mut earliest: Option<Instant> = None;
        let mut to_drop_surface = Vec::new();
        let mut to_hibernate = Vec::new();
        let mut to_freeze = Vec::new();
        for t in host.tabs() {
            if let TabResidency::Hidden {
                since,
                snapshot: browser_pane::residency::HiddenSnapshot::Retained,
            } = t.residency()
                && can_drop_hidden_surface(self, t.id)
            {
                if now.saturating_duration_since(since) >= DROP_HIDDEN_SURFACE_AFTER {
                    to_drop_surface.push(t.id);
                } else if stamp.is_some()
                    && to_drop_surface.is_empty()
                    && to_hibernate.is_empty()
                    && to_freeze.is_empty()
                {
                    let at = (since + DROP_HIDDEN_SURFACE_AFTER).max(floor);
                    if earliest.is_none_or(|cur| at < cur) {
                        earliest = Some(at);
                    }
                }
            }
            if !can_manage_tiers {
                continue;
            }
            if let Some(since) = t.residency().inactive_since() {
                if now.saturating_duration_since(since) >= HIBERNATE_AFTER {
                    if can_hibernate_tab(self, t.id, false) {
                        to_hibernate.push(t.id);
                        continue;
                    }
                } else if stamp.is_some()
                    && to_drop_surface.is_empty()
                    && to_hibernate.is_empty()
                    && to_freeze.is_empty()
                {
                    let at = (since + HIBERNATE_AFTER).max(floor);
                    if earliest.is_none_or(|cur| at < cur) && can_hibernate_tab(self, t.id, false) {
                        earliest = Some(at);
                    }
                }
            }
            if let Some(since) = t.residency().hidden_since() {
                if now.saturating_duration_since(since) >= FREEZE_AFTER {
                    if can_freeze_tab(self, t.id) {
                        to_freeze.push(t.id);
                    }
                } else if stamp.is_some()
                    && to_drop_surface.is_empty()
                    && to_hibernate.is_empty()
                    && to_freeze.is_empty()
                {
                    let at = (since + FREEZE_AFTER).max(floor);
                    if earliest.is_none_or(|cur| at < cur) && can_freeze_tab(self, t.id) {
                        earliest = Some(at);
                    }
                }
            }
        }
        if to_drop_surface.is_empty() && to_hibernate.is_empty() && to_freeze.is_empty() {
            // Seed the wake cache so `browser_residency_wake_at` later in the same poll hits O(1).
            if let Some(s) = stamp {
                browser.visibility.cache.residency_wake.set(Some((s, earliest)));
            }
            return;
        }
        browser.visibility.cache.residency_wake.set(None);
        for tab_id in to_drop_surface {
            self.workspace_panes.browser.host.drop_hidden_surface(tab_id);
        }
        for tab_id in to_hibernate {
            // Re-check right before hibernating so the last live tab of an open `RemoteServer`
            // context is preserved even if multiple tabs cross `HIBERNATE_AFTER` on the same tick.
            if can_hibernate_tab(self, tab_id, false) {
                self.hibernate_browser_tab(tab_id);
            }
        }
        for tab_id in to_freeze {
            self.workspace_panes.browser.host.freeze_tab(tab_id, true);
        }
    }

    /// Earliest deadline at which a hidden/frozen browser tab reaches [`DROP_HIDDEN_SURFACE_AFTER`],
    /// [`FREEZE_AFTER`], or [`HIBERNATE_AFTER`].
    pub(crate) fn browser_residency_wake_at(&self, now: Instant, connected: bool) -> Option<Instant> {
        let stamp = match self.lookup_residency_cache(now, connected) {
            ResidencyCacheLookup::Skip => return None,
            ResidencyCacheLookup::Hit(wake) => return wake,
            ResidencyCacheLookup::Miss(stamp) => stamp,
        };
        let browser = rune::Tracked::untracked(&self.workspace_panes.browser);
        let host = &browser.host;
        let can_manage_tiers = connected && host.engine_tab_hibernation();
        let floor = now + Duration::from_secs(1);
        let mut earliest: Option<Instant> = None;
        for t in host.tabs() {
            if let TabResidency::Hidden {
                since,
                snapshot: browser_pane::residency::HiddenSnapshot::Retained,
            } = t.residency()
                && can_drop_hidden_surface(self, t.id)
            {
                let at = (since + DROP_HIDDEN_SURFACE_AFTER).max(floor);
                if earliest.is_none_or(|cur| at < cur) {
                    earliest = Some(at);
                }
            }
            if !can_manage_tiers {
                continue;
            }
            if let Some(since) = t.residency().hidden_since() {
                // `tick_browser_residency` already ran on this turn; if a due tab could not
                // transition yet, back off 1 s instead of spinning at 40 Hz.
                let at = (since + FREEZE_AFTER).max(floor);
                if earliest.is_none_or(|cur| at < cur) && can_freeze_tab(self, t.id) {
                    earliest = Some(at);
                }
            }
            if let Some(since) = t.residency().inactive_since() {
                let at = (since + HIBERNATE_AFTER).max(floor);
                if earliest.is_none_or(|cur| at < cur) && can_hibernate_tab(self, t.id, false) {
                    earliest = Some(at);
                }
            }
        }
        if let Some(s) = stamp {
            browser.visibility.cache.residency_wake.set(Some((s, earliest)));
        }
        earliest
    }

    /// Processes queued `EngineMsg::ExtensionWakeTab` requests emitted when an extension targets
    /// a discarded (hibernated) tab via `chrome.tabs.{update, reload, highlight}`.
    pub fn drain_extension_wake_tabs(&mut self) -> bool {
        if !self.workspace_panes.browser.host.has_pending_ext_wakes() {
            return false;
        }
        let wakes: Vec<_> = self
            .workspace_panes
            .browser
            .host
            .drain_extension_wake_tabs()
            .collect();
        let mut changed = false;
        for req in wakes {
            let state = self.workspace_panes.browser.host.tab(req.tab_id).and_then(|t| {
                // Re-verify desktop-side that the tab is still extension-visible before acting.
                if t.prompts.agent_driven || t.context.is_isolated() || t.preview.is_some() {
                    return None;
                }
                Some((t.residency().is_hibernated(), t.context.clone()))
            });
            let Some((hibernated, ctx)) = state else {
                continue;
            };
            if hibernated {
                if let Some(url) = req.url {
                    self.wake_browser_tab_to_url(req.tab_id, &url, ctx, req.focus);
                } else {
                    self.wake_browser_tab(req.tab_id, req.focus);
                }
            } else {
                if let Some(url) = req.url {
                    self.workspace_panes
                        .browser
                        .host
                        .navigate_with_policy(req.tab_id, &url, false);
                } else if req.reload {
                    self.workspace_panes.browser.host.reload(req.tab_id);
                }
                if req.focus {
                    self.workspace_panes.browser.host.focus_tab(req.tab_id);
                }
            }
            changed = true;
        }
        changed
    }
}
