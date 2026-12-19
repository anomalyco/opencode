//! Desktop Tier 2 CDP Freeze, Tier 3 Hibernation triggers/blockers, and seamless user/extension wake.

use std::time::Duration;

use browser_pane::{ContextKind, DownloadState, PermissionKind, PreviewSpec, SiteSetting, TabResidency};
use opencode_kit::servers::ServerKey;
use rune::time::Instant;

use super::host::{BrowserRpcHost, BrowserSurfaceHost};
use super::openers::browser_tab_owner;
use super::preview::{bind_preview_tab_for, preview_server_for_owner, revoke_preview_binding};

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
pub fn is_selected_in_open_pane(app: &dyn BrowserSurfaceHost, browser: &super::BrowserPane, tab_id: u64) -> bool {
    let (side_open, bottom_open) = (app.side_open(), app.bottom_open());
    if !side_open && !bottom_open {
        return false;
    }
    let Some(sid) = app.panel_session_id() else {
        return false;
    };
    app.is_tab_selected_in_open_pane(browser, tab_id, side_open, bottom_open, sid)
}

/// Pure eligibility predicate for 60 s background hidden-surface snapshot eviction: protects the
/// focused tab, tabs selected in open panes (even while covered by Settings or another window),
/// occluded pane tabs, active overlays, unthrottled tabs, and mounted embeds.
fn can_drop_hidden_surface(app: &dyn BrowserSurfaceHost, tab_id: u64) -> bool {
    let browser = app.browser_untracked();
    let host = &browser.host;
    !host.visible_tabs().contains(&tab_id)
        && !host.is_tab_unthrottled(tab_id)
        && host.focused_tab_id() != Some(tab_id)
        && !browser.visibility.occluded_pane_tabs.contains(&tab_id)
        && !browser.overlay.active_for(tab_id)
        && !app.is_embed_tab( tab_id)
        && !is_selected_in_open_pane(app, browser, tab_id)
}

/// Pure eligibility predicate for Tier 2 CDP Freeze on `tab_id`.
pub fn can_freeze_tab(app: &dyn BrowserSurfaceHost, tab_id: u64) -> bool {
    let browser = app.browser();
    let host = &browser.host;
    if !host.has_live_sidecar() {
        return false;
    }
    let Some(t) = host.tab(tab_id) else { return false };
    !has_common_tab_blockers(browser, t, tab_id) && !has_idle_tab_blockers(browser, t, tab_id)
}

/// Pure eligibility predicate for Tier 3 Hibernation (`HostMsg::HibernateTab`) on `tab_id`.
pub fn can_hibernate_tab(app: &dyn BrowserSurfaceHost, tab_id: u64, for_session_close: bool) -> bool {
    let browser = app.browser();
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
    if app.rpc_tab_or_session_busy(tab_id) {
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

/// Canonical Tier 3 hibernation: ensures `tab_id` is hidden, tears down its CEF browser via
/// `BrowserHost::hibernate_tab`, revokes any in-flight preview fetch binding, and notifies
/// `browser::rpc::on_tab_hibernated` (clearing frames/refs and bumping generation ON HIBERNATE).
pub fn hibernate_browser_tab(app: &mut dyn BrowserSurfaceHost, tab_id: u64) -> bool {
    let can_attempt = {
        let host = &app.browser().host;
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
    if app.browser().host.visible_tabs().contains(&tab_id) {
        let next: Vec<u64> = app.browser().host
            .visible_tabs()
            .iter()
            .copied()
            .filter(|&id| id != tab_id)
            .collect();
        app.browser_mut().host.set_visible_tabs(&next);
    }
    if !app.browser_mut().host.hibernate_tab(tab_id) {
        return false;
    }
    revoke_preview_binding(app, tab_id);
    app.rpc_on_tab_hibernated(tab_id);
    true
}

/// Hibernates previously resolved browser tab IDs using strictly window-wide state.
pub fn hibernate_browser_tab_ids(app: &mut dyn BrowserSurfaceHost, tab_ids: &[u64]) {
    for &tab_id in tab_ids {
        hibernate_browser_tab(app, tab_id);
    }
}

/// Collects eligible live browser tab IDs for `(server, sid)` and its subagent family on `server`.
pub fn eligible_browser_tabs_to_hibernate(app: &dyn BrowserSurfaceHost, server: &ServerKey, sid: &str) -> Vec<u64> {
    app.browser().session_tabs
        .iter()
        .filter(|((owner_srv, owner), _)| {
            owner_srv == server
                && app.is_session_or_descendant_on(server, owner, sid)
                && !app.is_browser_owner_open_or_routed(server, owner)
        })
        .flat_map(|(_, ids)| ids.iter().copied())
        .filter(|&tab_id| can_hibernate_tab(app, tab_id, true))
        .collect()
}

/// Hibernates eligible live browser tabs belonging to `(server, sid)` and its subagent family
/// (matching official `pane-machine.ts` `session.presence { listed: false }` -> `release-pages`),
/// skipping any child subagent whose own tab or family route is still open on `server`.
/// Preserves `BrowserTab` metadata and strip entries so `reopen_tab` and Undo Archive restore them.
pub fn hibernate_browser_tabs_for_session(app: &mut dyn BrowserSurfaceHost, server: &ServerKey, sid: &str) {
    let ids = eligible_browser_tabs_to_hibernate(app, server, sid);
    hibernate_browser_tab_ids(app, &ids);
}

/// Called from `App::rest`: hibernates any remaining live browser tabs whose owning session
/// is neither open in `app.tabs` nor currently routed (catches tabs that were busy/loading
/// when their session tab closed and later became idle).
pub fn hibernate_orphaned_browser_tabs(app: &mut dyn BrowserSurfaceHost) {
    let host = &app.browser().host;
    if !host.has_live_sidecar() || !host.engine_tab_hibernation() {
        return;
    }
    let candidates: Vec<u64> = app.browser().session_tabs
        .iter()
        .filter(|((srv, owner), _)| !app.is_browser_owner_open_or_routed(srv, owner))
        .flat_map(|(_, ids)| ids.iter().copied())
        .collect();
    for tab_id in candidates {
        if can_hibernate_tab(app, tab_id, true) {
            hibernate_browser_tab(app, tab_id);
        }
    }
}

/// Returns `false` when `tab_id` is a remote/artifact preview whose owning server is offline
/// or signed out so callers never spawn a CEF browser into a sticky 403.
pub(super) fn preview_server_ready_for_wake(app: &dyn BrowserSurfaceHost, tab_id: u64) -> bool {
    let needs_server = app.browser().host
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
    let (owner, sid) = browser_tab_owner(app, tab_id).unzip();
    preview_server_for_owner(app, owner, sid).is_some()
}

/// Re-establishes `PreviewTabBinding` if a live preview tab lost its binding (e.g. after
/// server sign-out/reconnect) before issuing a user reload.
pub fn ensure_preview_binding(app: &mut dyn BrowserSurfaceHost, tab_id: u64) {
    let needs_bind = app.browser().host
        .tab(tab_id)
        .is_some_and(|t| t.preview_spec.is_some())
        && !app.browser().preview_bindings.contains_key(&tab_id);
    if needs_bind {
        let owner = browser_tab_owner(app, tab_id).map(|(k, s)| (k.clone(), s.to_owned()));
        bind_preview_tab_for(app, tab_id, owner.as_ref().map(|(k, _)| k), owner.as_ref().map(|(_, s)| s.as_str()));
    }
}

/// Wakes a hibernated browser tab at its preserved URL and context, re-establishing any
/// `PreviewTabBinding` for isolated preview/artifact tabs first. Fails closed without spawning
/// a CEF browser when a remote/artifact preview's owning server is signed out or offline.
pub fn wake_browser_tab(app: &mut dyn BrowserSurfaceHost, tab_id: u64, focused: bool) -> bool {
    let (is_preview, remote_grant) = app.browser().host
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
        if !preview_server_ready_for_wake(app, tab_id) {
            return false;
        }
        let owner = browser_tab_owner(app, tab_id).map(|(k, s)| (k.clone(), s.to_owned()));
        bind_preview_tab_for(app, tab_id, owner.as_ref().map(|(k, _)| k), owner.as_ref().map(|(_, s)| s.as_str()));
    }
    if let Some(url) = remote_grant {
        let owner = browser_tab_owner(app, tab_id).map(|(k, s)| (k.clone(), s.to_owned()));
        app.rpc_grant_remote_navigation_for( owner.as_ref().map(|(k, _)| k), owner.as_ref().map(|(_, s)| s.as_str()), &url,
        );
    }
    let woke = app.browser_mut().host.wake_tab(tab_id, focused);
    if !woke && is_preview {
        revoke_preview_binding(app, tab_id);
    }
    woke
}

/// Wakes a hibernated preview tab at `display_url` and `spec`, preserving the
/// server-readiness gate and `PreviewTabBinding` lifecycle of [`wake_browser_tab`].
pub fn wake_browser_tab_to_preview(
    app: &mut dyn BrowserSurfaceHost,
    tab_id: u64,
    display_url: &str,
    spec: PreviewSpec,
    focused: bool,
) -> bool {
    let can_wake = app.browser().host.tab(tab_id).is_some_and(|t| {
        t.residency().is_hibernated()
            && !t.has_engine_tab()
            && t.preview_spec.as_ref().is_some_and(|cur| cur.tag() == spec.tag())
    });
    if !can_wake || !preview_server_ready_for_wake(app, tab_id) {
        return false;
    }
    let owner = browser_tab_owner(app, tab_id).map(|(k, s)| (k.clone(), s.to_owned()));
    bind_preview_tab_for(
        app,
        tab_id,
        owner.as_ref().map(|(k, _)| k),
        owner.as_ref().map(|(_, s)| s.as_str()),
    );
    let woke = app.browser_mut().host.wake_tab_to_preview(tab_id, display_url, spec, focused);
    if !woke {
        revoke_preview_binding(app, tab_id);
    }
    woke
}

/// Wakes a hibernated non-preview browser tab directly to `url` in `context`.
pub fn wake_browser_tab_to_url(
    app: &mut dyn BrowserSurfaceHost,
    tab_id: u64,
    url: &str,
    context: ContextKind,
    focused: bool,
) -> bool {
    app.browser_mut().host.wake_tab_to_url(tab_id, url, context, focused)
}

fn lookup_residency_cache(app: &dyn BrowserRpcHost, now: Instant, connected: bool) -> ResidencyCacheLookup {
    let browser = app.browser_untracked();
    let host = &browser.host;
    let can_manage_tiers = connected && host.engine_tab_hibernation();
    if host.tabs().is_empty() || (!can_manage_tiers && !host.has_retained_hidden_surfaces()) {
        return ResidencyCacheLookup::Skip;
    }
    let reviews_empty = browser.active_app_reviews.borrow().is_empty();
    let stamp = reviews_empty.then(|| super::poll_fast::residency_wake_stamp(app, connected));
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
pub fn tick_browser_residency_at(app: &mut dyn BrowserRpcHost, now: Instant, connected: bool) {
    let ResidencyCacheLookup::Miss(stamp) = lookup_residency_cache(&*app, now, connected) else { return };
    let browser = app.browser_untracked();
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
            && can_drop_hidden_surface(&*app, t.id)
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
                if can_hibernate_tab(&*app, t.id, false) {
                    to_hibernate.push(t.id);
                    continue;
                }
            } else if stamp.is_some()
                && to_drop_surface.is_empty()
                && to_hibernate.is_empty()
                && to_freeze.is_empty()
            {
                let at = (since + HIBERNATE_AFTER).max(floor);
                if earliest.is_none_or(|cur| at < cur) && can_hibernate_tab(&*app, t.id, false) {
                    earliest = Some(at);
                }
            }
        }
        if let Some(since) = t.residency().hidden_since() {
            if now.saturating_duration_since(since) >= FREEZE_AFTER {
                if can_freeze_tab(&*app, t.id) {
                    to_freeze.push(t.id);
                }
            } else if stamp.is_some()
                && to_drop_surface.is_empty()
                && to_hibernate.is_empty()
                && to_freeze.is_empty()
            {
                let at = (since + FREEZE_AFTER).max(floor);
                if earliest.is_none_or(|cur| at < cur) && can_freeze_tab(&*app, t.id) {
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
        app.browser_mut().host.drop_hidden_surface(tab_id);
    }
    for tab_id in to_hibernate {
        // Re-check right before hibernating so the last live tab of an open `RemoteServer`
        // context is preserved even if multiple tabs cross `HIBERNATE_AFTER` on the same tick.
        if can_hibernate_tab(&*app, tab_id, false) {
            hibernate_browser_tab(app, tab_id);
        }
    }
    for tab_id in to_freeze {
        app.browser_mut().host.freeze_tab(tab_id, true);
    }
}

/// Earliest deadline at which a hidden/frozen browser tab reaches [`DROP_HIDDEN_SURFACE_AFTER`],
/// [`FREEZE_AFTER`], or [`HIBERNATE_AFTER`].
pub fn browser_residency_wake_at(app: &dyn BrowserRpcHost, now: Instant, connected: bool) -> Option<Instant> {
    let stamp = match lookup_residency_cache(app, now, connected) {
        ResidencyCacheLookup::Skip => return None,
        ResidencyCacheLookup::Hit(wake) => return wake,
        ResidencyCacheLookup::Miss(stamp) => stamp,
    };
    let browser = app.browser_untracked();
    let host = &browser.host;
    let can_manage_tiers = connected && host.engine_tab_hibernation();
    let floor = now + Duration::from_secs(1);
    let mut earliest: Option<Instant> = None;
    for t in host.tabs() {
        if let TabResidency::Hidden {
            since,
            snapshot: browser_pane::residency::HiddenSnapshot::Retained,
        } = t.residency()
            && can_drop_hidden_surface(app, t.id)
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
            if earliest.is_none_or(|cur| at < cur) && can_freeze_tab(app, t.id) {
                earliest = Some(at);
            }
        }
        if let Some(since) = t.residency().inactive_since() {
            let at = (since + HIBERNATE_AFTER).max(floor);
            if earliest.is_none_or(|cur| at < cur) && can_hibernate_tab(app, t.id, false) {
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
pub fn drain_extension_wake_tabs(app: &mut dyn BrowserSurfaceHost) -> bool {
    if !app.browser().host.has_pending_ext_wakes() {
        return false;
    }
    let wakes: Vec<_> = app.browser_mut().host.drain_extension_wake_tabs()
        .collect();
    let mut changed = false;
    for req in wakes {
        let state = app.browser().host.tab(req.tab_id).and_then(|t| {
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
                wake_browser_tab_to_url(app, req.tab_id, &url, ctx, req.focus);
            } else {
                wake_browser_tab(app, req.tab_id, req.focus);
            }
        } else {
            if let Some(url) = req.url {
                app.browser_mut().host.navigate_with_policy(req.tab_id, &url, false);
            } else if req.reload {
                app.browser_mut().host.reload(req.tab_id);
            }
            if req.focus {
                app.browser_mut().host.focus_tab(req.tab_id);
            }
        }
        changed = true;
    }
    changed
}
