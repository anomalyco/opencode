//! Tab eligibility guards, `close_on_fail` ownership revalidation, and silent strip/host closure
//! (no Recently Closed entry, no keyboard focus movement).

use browser_pane::prompts::PermissionScope;
use browser_pane::{
    BrowserHost, BrowserTab, ContextKind, DownloadState, PermissionKind, SiteSetting, TabDriver,
    destination_origin,
};
use opencode_kit::servers::ServerKey;
use rune::Tx;

use super::super::exec::settle::{CommitBaseline, FramesNow, TabNow, is_committed};
use super::super::frames::TabFrameState;
use super::super::session::SessionAttachment;
use super::super::super::host::{BrowserPane, BrowserRpcHost};

/// Deferred `close_on_fail` metadata preserved across command cancellation and attachment disposal
/// so ownership, takeover, commit, and prompt guards are revalidated right before closing.
#[derive(Clone, Debug)]
pub(in super::super) struct PendingCloseTab {
    pub host_id: u64,
    pub opened_takeovers: u64,
    pub opened_in_background: bool,
    pub commit_base: CommitBaseline,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TabDisposition {
    Close,
    DeferWork,
    Keep,
}

fn tab_has_media_grant(host: &BrowserHost, t: &BrowserTab) -> bool {
    let visit_allowed = t.prompts.visit_permissions.iter().any(|((_, kind), setting)| {
        *setting == SiteSetting::Allow
            && matches!(kind, PermissionKind::Camera | PermissionKind::Microphone)
    });
    if visit_allowed {
        return true;
    }
    let perms = host.site_permissions();
    let any_cam = perms.has_any_allowed(PermissionKind::Camera);
    let any_mic = perms.has_any_allowed(PermissionKind::Microphone);
    if !any_cam && !any_mic {
        return false;
    }
    let Some(origin) = destination_origin(&t.url) else {
        return false;
    };
    let scope = PermissionScope::from_context(&t.context);
    (any_cam && perms.get_scoped(&scope, &origin, PermissionKind::Camera) == Some(SiteSetting::Allow))
        || (any_mic
            && perms.get_scoped(&scope, &origin, PermissionKind::Microphone)
                == Some(SiteSetting::Allow))
}

pub(super) fn tab_has_active_rpc_work(att: &SessionAttachment, tab_id: u64) -> bool {
    att.active_commands.iter().any(|c| c.target_host_tab() == tab_id)
        || att
            .trace_recording
            .as_ref()
            .is_some_and(|r| r.host_id == tab_id && r.auto_stopped.is_none())
        || att
            .cpu_started
            .get(&tab_id)
            .is_some_and(|r| r.auto_stopped.is_none())
        || att.heap_chunks.contains_key(&tab_id)
}

pub(super) fn tab_waiting_on_user(
    browser: &BrowserPane,
    host: &BrowserHost,
    t: &BrowserTab,
    tab_id: u64,
) -> bool {
    t.prompts.waiting_on_user()
        || t.prompts.agent_auth_required.is_some()
        || t.files.iter().any(|f| f.state == DownloadState::Pending)
        || browser.save_dialog_open
        || host.has_download_save_requests()
        || browser.active_app_reviews.borrow().contains_key(&tab_id)
        || host.has_extension_popup_for(tab_id)
}

fn tab_viewed_in_pane(
    app: &dyn BrowserRpcHost,
    browser: &BrowserPane,
    host: &BrowserHost,
    tab_id: u64,
) -> bool {
    host.visible_tabs().contains(&tab_id)
        || browser.visibility.occluded_pane_tabs.contains(&tab_id)
        || app.is_browser_tab_selected_in_open_pane(browser, tab_id)
        || app.is_browser_side_tab_visible(tab_id)
}

pub(super) fn classify_tab(app: &dyn BrowserRpcHost, tab_id: u64) -> TabDisposition {
    let st = app.rpc_untracked();
    let Some(&opened_takeovers) = st.agent_tabs.opened.get(&tab_id) else {
        return TabDisposition::Keep;
    };
    let browser = app.browser_untracked();
    let host = &browser.host;
    let Some(t) = host.tab(tab_id) else {
        return TabDisposition::Keep;
    };

    if t.prompts.driver != Some(TabDriver::Agent)
        || t.prompts.user_takeovers != opened_takeovers
        || st.agent_tabs.is_user_claimed(tab_id)
        || tab_viewed_in_pane(app, browser, host, tab_id)
        || browser.overlay.active_for(tab_id)
        || t.inspecting
        || t.audible
    {
        return TabDisposition::Keep;
    }

    if t.preview.is_some()
        || t.preview_spec.is_some()
        || matches!(
            t.context,
            ContextKind::Preview { .. } | ContextKind::Artifact { .. } | ContextKind::Private
        )
        || app.is_embed_tab(tab_id)
        || tab_waiting_on_user(browser, host, t, tab_id)
        || host.tab_has_notification_grant(tab_id)
        || tab_has_media_grant(host, t)
    {
        return TabDisposition::Keep;
    }

    if let ContextKind::RemoteServer { server_id, .. } = &t.context
        && t.has_engine_tab()
        && !t.residency().is_hibernated()
    {
        let has_other_live = host.tabs().iter().any(|other| {
            other.id != tab_id
                && other.has_engine_tab()
                && !other.residency().is_hibernated()
                && matches!(&other.context, ContextKind::RemoteServer { server_id: oid, .. } if oid == server_id)
        });
        if !has_other_live {
            return TabDisposition::Keep;
        }
    }

    if st.active_trace_host == Some(tab_id)
        || browser.devtools.values().any(|p| p.tab_id == tab_id)
        || st.sessions.values().any(|att| tab_has_active_rpc_work(att, tab_id))
    {
        return TabDisposition::DeferWork;
    }

    TabDisposition::Close
}

/// Drains `att.pending_close_tabs` queued during cancellation, revalidating each tab's ownership
/// before closing. Returns `true` if any tab was closed.
pub(in super::super) fn drain_pending_close_tabs(
    att: &mut SessionAttachment,
    app: &mut dyn BrowserRpcHost,
    tx: &mut Tx,
) -> bool {
    if att.pending_close_tabs.is_empty() {
        return false;
    }
    let server = att.server_key.clone();
    let sid = att.session_id.clone();
    let mut closed = false;
    for item in std::mem::take(&mut att.pending_close_tabs) {
        closed |= close_failed_open_if_eligible(
            app,
            &server,
            &sid,
            att.frames.get(&item.host_id),
            &item,
            Some("cancelled"),
            Some(&mut *tx),
        );
    }
    closed
}

/// Revalidates ownership, takeover, user selection/focus, document commit, and user-prompt guards
/// before closing a `close_on_fail` tab. Returns `true` when the tab was closed.
pub(in super::super) fn close_failed_open_if_eligible(
    app: &mut dyn BrowserRpcHost,
    server: &ServerKey,
    sid: &str,
    frames: Option<&TabFrameState>,
    item: &PendingCloseTab,
    reason: Option<&str>,
    tx: Option<&mut Tx>,
) -> bool {
    if !can_close_failed_open(app, server, sid, frames, item) {
        return false;
    }
    if let Some(r) = reason {
        opencode_kernel::diag_eprintln!(
            "browser tab closed: its open failed (session={sid}, tab={}, reason={r})",
            item.host_id
        );
    }
    close_silent_agent_tab(app, server, sid, item.host_id, tx);
    true
}

fn can_close_failed_open(
    app: &dyn BrowserRpcHost,
    server: &ServerKey,
    sid: &str,
    frames: Option<&TabFrameState>,
    item: &PendingCloseTab,
) -> bool {
    let tab_id = item.host_id;
    if app.browser_tab_owner(tab_id) != Some((server, sid)) {
        return false;
    }
    let st = app.rpc_untracked();
    if st.agent_tabs.is_user_claimed(tab_id) {
        return false;
    }
    let browser = app.browser_untracked();
    let host = &browser.host;
    let Some(t) = host.tab(tab_id) else {
        return false;
    };
    if t.prompts.driver != Some(TabDriver::Agent)
        || t.prompts.user_takeovers != item.opened_takeovers
        || t.inspecting
        || browser.overlay.active_for(tab_id)
        || (item.opened_in_background && tab_viewed_in_pane(app, browser, host, tab_id))
        || matches!(t.context, ContextKind::Private)
        || app.is_embed_tab(tab_id)
        || tab_waiting_on_user(browser, host, t, tab_id)
    {
        return false;
    }
    let tab_now = TabNow { url: &t.url, loading: t.loading, document: t.prompts.document };
    let frames_now = frames.map(|f| FramesNow {
        contexts_cleared: f.main_contexts_cleared,
        frame_navigations: f.main_frame_navigations,
        same_document: f.main_same_document_navigations,
        main_context: f.main_frame_id.as_ref().is_some_and(|id| f.main_contexts.contains_key(id)),
    });
    !is_committed(&item.commit_base, tab_now, frames_now)
}

/// Closes `tab_id` from its strip and browser host without recording a Recently Closed (`⇧⌘T`)
/// entry and without moving keyboard focus.
pub(super) fn close_silent_agent_tab(
    app: &mut dyn BrowserRpcHost,
    server: &ServerKey,
    sid: &str,
    tab_id: u64,
    tx: Option<&mut Tx>,
) {
    app.close_silent_strip_tab(server, sid, tab_id, tx);
}
