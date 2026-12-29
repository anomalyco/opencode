//! UI-thread execution of `/in-app` relay RPC commands (`tabs.open`, `tabs.close`, `tabs.release`,
//! `tabs.focus`, `cdp.send`) against the window's [`browser_pane::BrowserHost`] and `preview.rs`.

use std::time::Duration;

use browser_pane::policy::preview::{
    is_preview_scheme, is_workspace_scheme, relative_to_root, root_is_windows,
};
use browser_pane::{EngineStatus, PreviewSpec};
use opencode_kit::servers::ServerKey;
use rune::Tx;
use rune::time::Instant;
use serde_json::{Value, json};

use super::relay::{WindowMail, global_hub};
use super::{BrowseHost, BrowseWindowState};
use crate::host::{AgentTabTarget, BrowserSurfaceHost};
use crate::preview::{
    PreviewTarget, browser_preview_supported, browser_session_directory_for,
    resolve_preview_target_for, resolve_workspace_file_target_with_suffix,
    session_server_is_local_for,
};

const OPEN_TIMEOUT: Duration = Duration::from_secs(50);
const CDP_TIMEOUT: Duration = Duration::from_secs(28);
const MAX_PENDING_OPENS: usize = 32;
const MAX_PENDING_CDP: usize = 256;
const MAX_CDP_EVENTS_PER_POLL: usize = 256;

/// Metadata tracked for each tab currently owned by the `/in-app` bridge in this window.
#[derive(Clone)]
pub(super) struct OwnedTab {
    pub target_id: String,
    pub server_key: ServerKey,
    pub session_id: String,
    pub root_sid: String,
    pub directory: String,
    pub crashed: bool,
}

pub(super) struct PendingOpen {
    pub rpc_id: u64,
    pub server_key: ServerKey,
    pub session_id: String,
    pub root_sid: String,
    pub directory: String,
    pub target: Option<AgentTabTarget>,
    pub opened_tab_id: Option<u64>,
    pub deadline: Instant,
}

pub(super) enum PendingCdpKind {
    /// Waiting for a hibernated tab to finish waking before dispatching `send_typed_cdp`.
    Waking {
        method: String,
        params: Value,
        session_id: Option<String>,
    },
    /// Dispatched to `BrowserHost`; awaiting `take_cdp_response(request_id)`.
    InFlight { request_id: u64 },
}

pub(super) struct PendingCdp {
    pub rpc_id: u64,
    pub tab_id: u64,
    pub kind: PendingCdpKind,
    pub deadline: Instant,
}

enum ClassifiedNav {
    Web(String),
    Preview { display_url: String, spec: PreviewSpec },
}

pub(super) fn handle_mail(app: &mut dyn BrowseHost, mail: WindowMail, now: Instant, tx: &mut Tx) -> bool {
    let hub = global_hub();
    match mail {
        WindowMail::BinaryReady(bin) => {
            if app.browse_enabled() {
                super::pairing::maybe_check(app, &bin);
            }
            false
        }
        WindowMail::InstallUnavailable => {
            super::pairing::on_install_unavailable(app);
            false
        }
        WindowMail::PopupOpened { opener_tab_id, new_tab_id, target_id } => {
            if let Some(mut meta) = app.browse_untracked().owned_tabs.get(&opener_tab_id).cloned() {
                meta.target_id = target_id;
                meta.crashed = false;
                app.browse_mut().owned_tabs.insert(new_tab_id, meta);
            }
            false
        }
        WindowMail::RelayDisconnected => {
            clear_window_bindings(app);
            false
        }
        WindowMail::OpenTab { rpc_id, params, remaining } => {
            handle_open_tab(app, rpc_id, params, remaining, now)
        }
        WindowMail::CloseTab { rpc_id, target_id, tab_id, caller_session_id } => {
            let Some(owned) = app.browse_untracked().owned_tabs.get(&tab_id).filter(|o| o.target_id == target_id).cloned() else {
                hub.reply_err(rpc_id, "missing_tab", "In-app browser tab is no longer open.");
                return false;
            };
            if let Err(msg) = verify_caller(app, &owned, caller_session_id.as_deref()) {
                hub.reply_err(rpc_id, "refused", msg);
                return false;
            }
            let wid = app.browse_untracked().window_id;
            let _ = hub.unregister_tab(wid, tab_id);
            app.browse_mut().owned_tabs.remove(&tab_id);
            fail_pending_cdp_for_tab(app, tab_id, "closed", "In-app browser tab was closed.");
            app.close_browse_tab(&owned.server_key, &owned.root_sid, tab_id, tx);
            hub.reply_ok(rpc_id, json!({}));
            true
        }
        WindowMail::ReleaseTab { rpc_id, target_id, tab_id } => {
            let wid = app.browse_untracked().window_id;
            let _ = hub.unregister_tab(wid, tab_id);
            let removed = app.browse_mut().owned_tabs.remove(&tab_id);
            fail_pending_cdp_for_tab(app, tab_id, "detached", "In-app browser tab was released.");
            if removed.is_some_and(|o| o.target_id == target_id) {
                hub.reply_ok(rpc_id, json!({}));
            } else {
                hub.reply_err(rpc_id, "missing_tab", "In-app browser tab is no longer open.");
            }
            false
        }
        WindowMail::FocusTab { rpc_id, target_id, tab_id, caller_session_id } => {
            let Some(owned) = app.browse_untracked().owned_tabs.get(&tab_id).filter(|o| o.target_id == target_id).cloned() else {
                hub.reply_err(rpc_id, "missing_tab", "In-app browser tab is no longer open.");
                return false;
            };
            if let Err(msg) = verify_caller(app, &owned, caller_session_id.as_deref()) {
                hub.reply_err(rpc_id, "refused", msg);
                return false;
            }
            if app.browser_untracked().host.tab(tab_id).is_none() {
                hub.reply_err(rpc_id, "missing_tab", "In-app browser tab is no longer open.");
                return false;
            }
            app.reveal_tab_in_pane(&owned.server_key, &owned.root_sid, tab_id, tx);
            app.focus_browser_page(tab_id);
            hub.reply_ok(rpc_id, json!({}));
            true
        }
        WindowMail::CdpSend { rpc_id, target_id, tab_id, method, params, session_id, caller_session_id } => {
            handle_cdp_send(app, rpc_id, &target_id, tab_id, method, params, session_id, caller_session_id.as_deref(), now)
        }
    }
}

/// Checks `callerSessionId` matches `owned`'s open Desktop root session (subagents included).
/// `None` is allowed only for relay-internal lifecycle calls; the relay rejects MCP tool calls
/// targeting `in-app` without `OpenCode-Browser-Session`.
fn verify_caller(app: &dyn BrowseHost, owned: &OwnedTab, caller: Option<&str>) -> Result<(), &'static str> {
    let Some(caller_sid) = caller else { return Ok(()) };
    if caller_sid.is_empty() {
        return Err("This session isn't open in OpenCode Desktop.");
    }
    let Some((srv, root, _)) = app.find_session_owner(caller_sid) else {
        return Err("This session isn't open in OpenCode Desktop.");
    };
    if srv == owned.server_key && root == owned.root_sid {
        Ok(())
    } else {
        Err("This browser tab belongs to a different OpenCode Desktop session.")
    }
}

fn handle_open_tab(
    app: &mut dyn BrowseHost,
    rpc_id: u64,
    params: Value,
    remaining: Vec<u64>,
    now: Instant,
) -> bool {
    let hub = global_hub();
    let Some(sid) = params.get("sessionId").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
        hub.reply_err(rpc_id, "refused", "A sessionId is required to open an in-app browser tab.");
        return false;
    };
    let Some((server_key, root_sid, directory)) = app.find_session_owner(sid) else {
        hub.forward_open_to_next(rpc_id, params, remaining);
        return false;
    };
    let session_id = sid.to_owned();

    if app.browse_untracked().pending_opens.len() >= MAX_PENDING_OPENS {
        hub.reply_err(rpc_id, "overloaded", "Too many in-app browser tabs are opening at once.");
        return false;
    }

    let raw_url = params
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .unwrap_or("about:blank");

    let target = match classify_agent_nav(app, &server_key, &session_id, &directory, raw_url) {
        Ok(ClassifiedNav::Web(url)) => AgentTabTarget::Web(url),
        Ok(ClassifiedNav::Preview { display_url, spec }) => {
            if !browser_preview_supported(app) {
                hub.reply_err(rpc_id, "unsupported", "Previews require an updated browser engine.");
                return false;
            }
            AgentTabTarget::Preview { display_url, spec }
        }
        Err(msg) => {
            hub.reply_err(rpc_id, "refused", &msg);
            return false;
        }
    };

    let status = app.browser_untracked().host.status();
    match status {
        EngineStatus::Unsupported => {
            hub.reply_err(rpc_id, "unsupported", "In-app browser is not supported in this build.");
            return false;
        }
        EngineStatus::Unchecked
        | EngineStatus::NotInstalled
        | EngineStatus::Paused(_)
        | EngineStatus::Failed(_) => {
            app.start_browser_install();
        }
        EngineStatus::Downloading { .. }
        | EngineStatus::Verifying
        | EngineStatus::Installed
        | EngineStatus::Connecting
        | EngineStatus::Ready => {}
    }

    app.browse_mut().pending_opens.push(PendingOpen {
        rpc_id,
        server_key,
        session_id,
        root_sid,
        directory,
        target: Some(target),
        opened_tab_id: None,
        deadline: now + OPEN_TIMEOUT,
    });
    step_pending_opens(app, now, None)
}

pub(super) fn step_pending_opens(app: &mut dyn BrowseHost, now: Instant, mut tx: Option<&mut Tx>) -> bool {
    if app.browse_untracked().pending_opens.is_empty() {
        return false;
    }
    let hub = global_hub();
    let wid = app.browse_untracked().window_id;
    let mut pending = std::mem::take(&mut app.browse_mut().pending_opens);
    let mut keep = Vec::with_capacity(pending.len());
    let mut changed = false;

    for mut item in pending.drain(..) {
        let status = app.browser_untracked().host.status();
        if matches!(status, EngineStatus::Unsupported) {
            hub.reply_err(item.rpc_id, "unsupported", "In-app browser is not supported in this build.");
            continue;
        }
        if let EngineStatus::Failed(ref fail) = status
            && item.opened_tab_id.is_some()
        {
            hub.reply_err(item.rpc_id, "crashed", &format!("In-app browser engine failed: {:?}", fail.fault));
            if let (Some(tid), Some(tx_ref)) = (item.opened_tab_id, tx.as_deref_mut()) {
                app.close_browse_tab(&item.server_key, &item.root_sid, tid, tx_ref);
            }
            continue;
        }

        // Open the tab once the engine is installed/connecting/ready (never while downloading).
        if item.opened_tab_id.is_none()
            && (app.use_mock_browser()
                || matches!(status, EngineStatus::Installed | EngineStatus::Connecting | EngineStatus::Ready))
        {
            if let Some(target) = item.target.take() {
                if !session_server_is_local_for(app, Some(&item.server_key), Some(&item.session_id)) {
                    app.ensure_remote_tunnel(&item.server_key);
                    if let AgentTabTarget::Web(ref url) = target {
                        app.grant_remote_navigation(&item.server_key, Some(&item.session_id), url);
                    }
                }
                match app.open_browse_tab(&item.server_key, &item.session_id, target, false) {
                    Some(tid) => {
                        item.opened_tab_id = Some(tid);
                        changed = true;
                    }
                    None => {
                        hub.reply_err(item.rpc_id, "refused", "Could not open in-app browser tab.");
                        continue;
                    }
                }
            }
        }

        if let Some(tid) = item.opened_tab_id {
            let tab_state = app.browser_untracked().host.tab(tid).map(|t| {
                (
                    app.use_mock_browser() || (t.has_engine_tab() && t.engine_confirmed()),
                    t.refusal.clone(),
                )
            });
            match tab_state {
                None => {
                    hub.reply_err(item.rpc_id, "closed", "In-app browser tab closed before opening.");
                    continue;
                }
                Some((_, Some(code))) => {
                    if let Some(tx_ref) = tx.as_deref_mut() {
                        app.close_browse_tab(&item.server_key, &item.root_sid, tid, tx_ref);
                    }
                    hub.reply_err(item.rpc_id, "refused", &format!("In-app browser refused tab ({code})."));
                    continue;
                }
                Some((true, None)) if app.use_mock_browser() || matches!(app.browser_untracked().host.status(), EngineStatus::Ready) => {
                    let target_id = hub.register_tab(wid, tid);
                    app.browse_mut().owned_tabs.insert(
                        tid,
                        OwnedTab {
                            target_id: target_id.clone(),
                            server_key: item.server_key,
                            session_id: item.session_id,
                            root_sid: item.root_sid,
                            directory: item.directory,
                            crashed: false,
                        },
                    );
                    hub.reply_ok(item.rpc_id, json!({ "targetId": target_id }));
                    continue;
                }
                Some(_) => {}
            }
        }

        if now >= item.deadline {
            if let (Some(tid), Some(tx_ref)) = (item.opened_tab_id, tx.as_deref_mut()) {
                app.close_browse_tab(&item.server_key, &item.root_sid, tid, tx_ref);
            }
            if matches!(status, EngineStatus::Downloading { .. } | EngineStatus::Verifying) {
                hub.reply_err(
                    item.rpc_id,
                    "overloaded",
                    "In-app browser engine is downloading; retry shortly.",
                );
            } else {
                hub.reply_err(
                    item.rpc_id,
                    "timeout",
                    "Timed out waiting for the in-app browser engine to start.",
                );
            }
            continue;
        }
        keep.push(item);
    }

    app.browse_mut().pending_opens.extend(keep);
    changed
}

#[allow(clippy::too_many_arguments)]
fn handle_cdp_send(
    app: &mut dyn BrowseHost,
    rpc_id: u64,
    target_id: &str,
    tab_id: u64,
    method: String,
    params: Value,
    session_id: Option<String>,
    caller_session_id: Option<&str>,
    now: Instant,
) -> bool {
    let hub = global_hub();
    let Some(owned) = app.browse_untracked().owned_tabs.get(&tab_id).filter(|o| o.target_id == target_id).cloned() else {
        hub.reply_err(rpc_id, "missing_tab", "In-app browser tab is no longer open.");
        return false;
    };
    if let Err(msg) = verify_caller(app, &owned, caller_session_id) {
        hub.reply_err(rpc_id, "refused", msg);
        return false;
    }
    let Some((hibernated, is_preview)) = app
        .browser_untracked()
        .host
        .tab(tab_id)
        .map(|t| (t.residency().is_hibernated(), t.preview.is_some()))
    else {
        hub.reply_err(rpc_id, "missing_tab", "In-app browser tab is no longer open.");
        return false;
    };

    // The CEF sidecar owns OOPIF auto-attach, resume (after installing passkey/media/clipboard
    // gates), and `Runtime.enable` context tracking; ack as no-ops so `browse-cdp` proceeds.
    if matches!(
        method.as_str(),
        "Target.setAutoAttach" | "Runtime.runIfWaitingForDebugger" | "Runtime.disable"
    ) {
        hub.reply_ok(rpc_id, json!({}));
        return false;
    }
    if method == "Page.setInterceptFileChooserDialog"
        && params.get("enabled").and_then(Value::as_bool) == Some(false)
    {
        hub.reply_ok(rpc_id, json!({}));
        return false;
    }

    // Intercept `Page.navigate` to enforce `preview.rs` confinement (`file://`, `artifact://`,
    // same-server artifact URLs, rejecting direct `oc-preview://` and `workspace://`) and grant
    // remote tunnel egress before Chromium connects.
    let mut dispatch_params = params;
    if method == "Page.navigate" && session_id.is_none() {
        let Some(raw_url) = dispatch_params.get("url").and_then(Value::as_str) else {
            hub.reply_err(rpc_id, "protocol", "Page.navigate requires a string url.");
            return false;
        };
        match classify_agent_nav(app, &owned.server_key, &owned.session_id, &owned.directory, raw_url) {
            Ok(ClassifiedNav::Preview { display_url, spec }) => {
                if !browser_preview_supported(app) {
                    hub.reply_err(rpc_id, "unsupported", "Previews require an updated browser engine.");
                    return false;
                }
                app.reopen_resolved_preview_tab_for(
                    tab_id,
                    Some(&owned.server_key),
                    Some(&owned.session_id),
                    &display_url,
                    spec,
                );
                hub.reply_ok(rpc_id, json!({ "frameId": "" }));
                return true;
            }
            Ok(ClassifiedNav::Web(url)) => {
                if !session_server_is_local_for(app, Some(&owned.server_key), Some(&owned.session_id)) {
                    app.ensure_remote_tunnel(&owned.server_key);
                    app.grant_remote_navigation(&owned.server_key, Some(&owned.session_id), &url);
                }
                if is_preview {
                    // Leaving an isolated `oc-preview://` context requires switching tab context.
                    app.navigate_browser_tab_with_agent(tab_id, &url, true);
                    hub.reply_ok(rpc_id, json!({ "frameId": "" }));
                    return true;
                }
                if let Some(obj) = dispatch_params.as_object_mut() {
                    obj.insert("url".into(), Value::String(url));
                }
            }
            Err(msg) => {
                hub.reply_err(rpc_id, "refused", &msg);
                return false;
            }
        }
    }

    if app.browse_untracked().pending_cdp.len() >= MAX_PENDING_CDP {
        hub.reply_err(rpc_id, "overloaded", "Too many concurrent CDP requests on this window.");
        return false;
    }

    if hibernated {
        if !app.wake_browser_tab(tab_id, false) {
            hub.reply_err(rpc_id, "crashed", "Could not wake hibernated in-app browser tab.");
            return false;
        }
        app.browse_mut().pending_cdp.push(PendingCdp {
            rpc_id,
            tab_id,
            kind: PendingCdpKind::Waking { method, params: dispatch_params, session_id },
            deadline: now + CDP_TIMEOUT,
        });
        return true;
    }

    dispatch_typed_cdp(app, rpc_id, tab_id, method, dispatch_params, session_id, now + CDP_TIMEOUT);
    false
}

fn dispatch_typed_cdp(
    app: &mut dyn BrowseHost,
    rpc_id: u64,
    tab_id: u64,
    method: String,
    params: Value,
    session_id: Option<String>,
    deadline: Instant,
) {
    let hub = global_hub();
    match app.browser_mut().host.send_typed_cdp(tab_id, method, params, session_id) {
        Ok(request_id) => {
            app.browse_mut().pending_cdp.push(PendingCdp {
                rpc_id,
                tab_id,
                kind: PendingCdpKind::InFlight { request_id },
                deadline,
            });
        }
        Err(msg) => {
            hub.reply_err(rpc_id, "refused", &msg);
        }
    }
}

pub(super) fn step_pending_cdp(app: &mut dyn BrowseHost, now: Instant) {
    if app.browse_untracked().pending_cdp.is_empty() {
        return;
    }
    let hub = global_hub();
    let mut pending = std::mem::take(&mut app.browse_mut().pending_cdp);
    let mut keep = Vec::with_capacity(pending.len());

    for item in pending.drain(..) {
        match item.kind {
            PendingCdpKind::Waking { method, params, session_id } => {
                let ready = app.browser_untracked().host.tab(item.tab_id).map(|t| {
                    t.has_engine_tab() && t.engine_confirmed() && !t.residency().is_hibernated()
                });
                match ready {
                    None => {
                        hub.reply_err(item.rpc_id, "missing_tab", "In-app browser tab is no longer open.");
                    }
                    Some(true) if matches!(app.browser_untracked().host.status(), EngineStatus::Ready) => {
                        dispatch_typed_cdp(app, item.rpc_id, item.tab_id, method, params, session_id, item.deadline);
                    }
                    Some(_) if now >= item.deadline => {
                        hub.reply_err(item.rpc_id, "timeout", "Timed out waking in-app browser tab.");
                    }
                    Some(_) => {
                        keep.push(PendingCdp {
                            rpc_id: item.rpc_id,
                            tab_id: item.tab_id,
                            kind: PendingCdpKind::Waking { method, params, session_id },
                            deadline: item.deadline,
                        });
                    }
                }
            }
            PendingCdpKind::InFlight { request_id } => {
                if let Some(res) = app.browser_mut().host.take_cdp_response(request_id) {
                    match res {
                        Ok(val) => hub.reply_ok(item.rpc_id, val),
                        Err(err) => {
                            let msg = err
                                .get("message")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                                .unwrap_or_else(|| err.to_string());
                            hub.reply_err(item.rpc_id, "protocol", &msg);
                        }
                    }
                } else if now >= item.deadline {
                    app.browser_mut().host.cancel_cdp(request_id);
                    hub.reply_err(item.rpc_id, "timeout", "CDP command timed out.");
                } else {
                    keep.push(PendingCdp {
                        rpc_id: item.rpc_id,
                        tab_id: item.tab_id,
                        kind: PendingCdpKind::InFlight { request_id },
                        deadline: item.deadline,
                    });
                }
            }
        }
    }

    app.browse_mut().pending_cdp.extend(keep);
}

/// Drains `BrowserHost::cdp_events` when the legacy `browser_rpc` driver has no active sessions
/// (when `browser_rpc` IS active, `rpc/router.rs` fans each popped event to `on_cdp_event`).
pub(super) fn drain_cdp_events_if_unowned(app: &mut dyn BrowseHost) -> bool {
    if app.has_legacy_rpc_sessions() || !app.browser_untracked().host.has_cdp_events() {
        return false;
    }
    let wid = app.browse_untracked().window_id;
    let hub = global_hub();
    let pre_ver = app.browser_cell().1;
    let mut more = false;
    for idx in 0..MAX_CDP_EVENTS_PER_POLL {
        let Some(ev) = app.browser_mut().host.pop_cdp_event() else {
            break;
        };
        hub.emit_cdp_event(wid, &ev);
        if idx + 1 == MAX_CDP_EVENTS_PER_POLL && app.browser_untracked().host.has_cdp_events() {
            more = true;
        }
    }
    let post_ver = app.browser_cell().1;
    app.absorb_non_semantic_bump(pre_ver, post_ver);
    more
}

/// Checks owned tabs for closure or `load_error == "page_crashed"` transitions.
pub(super) fn sync_owned_tab_health(app: &mut dyn BrowseHost) {
    if app.browse_untracked().owned_tabs.is_empty() {
        return;
    }
    let wid = app.browse_untracked().window_id;
    let hub = global_hub();
    let mut closed = Vec::new();
    let mut crashed = Vec::new();
    let mut recovered = Vec::new();
    {
        let host = &app.browser_untracked().host;
        for (&tid, owned) in &app.browse_untracked().owned_tabs {
            match host.tab(tid) {
                None => closed.push(tid),
                Some(t) => {
                    let is_crashed = t.load_error.as_deref() == Some("page_crashed");
                    if is_crashed && !owned.crashed {
                        crashed.push((tid, owned.target_id.clone()));
                    } else if !is_crashed && owned.crashed {
                        recovered.push(tid);
                    }
                }
            }
        }
    }
    for tid in closed {
        app.browse_mut().owned_tabs.remove(&tid);
        fail_pending_cdp_for_tab(app, tid, "closed", "In-app browser tab was closed.");
        if let Some(target_id) = hub.unregister_tab(wid, tid) {
            hub.emit_event("tabs.closed", json!({ "targetId": target_id }));
        }
    }
    for (tid, target_id) in crashed {
        if let Some(owned) = app.browse_mut().owned_tabs.get_mut(&tid) {
            owned.crashed = true;
        }
        hub.emit_event("tabs.crashed", json!({ "targetId": target_id }));
    }
    for tid in recovered {
        if let Some(owned) = app.browse_mut().owned_tabs.get_mut(&tid) {
            owned.crashed = false;
        }
    }
}

fn fail_pending_cdp_for_tab(app: &mut dyn BrowseHost, tab_id: u64, code: &str, msg: &str) {
    if !app.browse_untracked().pending_cdp.iter().any(|p| p.tab_id == tab_id) {
        return;
    }
    let hub = global_hub();
    let mut cancel_ids = Vec::new();
    app.browse_mut().pending_cdp.retain(|p| {
        if p.tab_id != tab_id {
            return true;
        }
        if let PendingCdpKind::InFlight { request_id } = p.kind {
            cancel_ids.push(request_id);
        }
        hub.reply_err(p.rpc_id, code, msg);
        false
    });
    for req_id in cancel_ids {
        app.browser_mut().host.cancel_cdp(req_id);
    }
}

pub(super) fn clear_window_bindings(app: &mut dyn BrowseHost) {
    let cancel_ids: Vec<u64> = {
        let st: &mut BrowseWindowState = app.browse_mut();
        st.owned_tabs.clear();
        st.pending_opens.clear();
        st.pending_cdp
            .drain(..)
            .filter_map(|p| match p.kind {
                PendingCdpKind::InFlight { request_id } => Some(request_id),
                PendingCdpKind::Waking { .. } => None,
            })
            .collect()
    };
    for req_id in cancel_ids {
        app.browser_mut().host.cancel_cdp(req_id);
    }
}

/// Classifies an agent navigation URL (`tabs.open.url` or `Page.navigate`) with strict
/// `preview.rs` confinement. Never reads the local laptop's disk for remote sessions.
fn classify_agent_nav(
    app: &dyn BrowserSurfaceHost,
    owner: &ServerKey,
    sid: &str,
    fallback_dir: &str,
    raw: &str,
) -> Result<ClassifiedNav, String> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok(ClassifiedNav::Web("about:blank".into()));
    }
    if is_preview_scheme(trimmed) || is_workspace_scheme(trimmed) {
        return Err("Direct oc-preview:// and workspace:// URLs are not allowed.".into());
    }
    if browser_pane::policy::extension_origin(trimmed) {
        return Err(browser_pane::policy::extension_page_refusal(trimmed));
    }

    let is_local = session_server_is_local_for(app, Some(owner), Some(sid));
    let fb = (!fallback_dir.is_empty()).then_some(fallback_dir);

    if browser_pane::policy::is_file_scheme(trimmed) && !is_local {
        let root = browser_session_directory_for(app, Some(owner), sid, fb);
        let is_win = root_is_windows(&root);
        let Some(target_path) = parse_remote_file_url_path(trimmed, is_win) else {
            return Err("Invalid file:// URL for remote workspace preview.".into());
        };
        let Some(rel) = relative_to_root(&target_path, &root) else {
            return Err("file:// URL is outside the remote session's workspace.".into());
        };
        let suffix = trimmed.find(['?', '#']).map_or("", |i| &trimmed[i..]);
        return match resolve_workspace_file_target_with_suffix(app, Some(owner), sid, fb, &rel, suffix, true) {
            PreviewTarget::Preview { display_url, spec } => Ok(ClassifiedNav::Preview { display_url, spec }),
            PreviewTarget::Refused(code) => Err(refusal_message(app, owner, sid, fb, code)),
            PreviewTarget::NotPreview => Err("file:// URL is not allowed.".into()),
        };
    }

    let candidate = browser_pane::with_scheme(trimmed);
    match resolve_preview_target_for(app, Some(owner), Some(sid), fb, &candidate, true) {
        PreviewTarget::Preview { display_url, spec } => Ok(ClassifiedNav::Preview { display_url, spec }),
        PreviewTarget::Refused(code) => Err(refusal_message(app, owner, sid, fb, code)),
        PreviewTarget::NotPreview => {
            let normalized = browser_pane::normalize_url(&candidate, &[])?;
            Ok(ClassifiedNav::Web(normalized))
        }
    }
}

fn refusal_message(
    app: &dyn BrowserSurfaceHost,
    owner: &ServerKey,
    sid: &str,
    fb: Option<&str>,
    code: &str,
) -> String {
    let has_roots = !app.browser_file_roots_for(Some(owner), Some(sid), fb).is_empty();
    let why = match code {
        "browser.address.credentials" => browser_pane::policy::Refusal::Credentials,
        "browser.address.home" => browser_pane::policy::Refusal::HomeWorkspace,
        "browser.address.broad_workspace" => browser_pane::policy::Refusal::BroadWorkspace,
        "browser.address.workspace" => browser_pane::policy::Refusal::Workspace,
        _ => browser_pane::policy::Refusal::Web,
    };
    why.agent_message(has_roots).to_owned()
}

/// Pure-string `file:///<path>` decoder for remote workspaces (never touches the local filesystem).
fn parse_remote_file_url_path(input: &str, is_win: bool) -> Option<String> {
    if input.len() < 8 || !input.as_bytes()[..7].eq_ignore_ascii_case(b"file://") {
        return None;
    }
    let after = &input[7..];
    let raw_path = after.split(['?', '#']).next().unwrap_or(after);
    if !raw_path.starts_with('/') || raw_path.starts_with("//") {
        return None;
    }
    let bytes = raw_path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = (*bytes.get(i + 1)? as char).to_digit(16)?;
            let lo = (*bytes.get(i + 2)? as char).to_digit(16)?;
            let byte = ((hi << 4) | lo) as u8;
            // Reject encoded path separators and NUL to prevent traversal smuggling.
            if matches!(byte, 0 | b'/' | b'\\') {
                return None;
            }
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).ok()?;
    if decoded.chars().any(char::is_control) {
        return None;
    }
    let norm = decoded.replace('\\', "/");
    if is_win
        && let Some(stripped) = norm.strip_prefix('/')
        && stripped.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && stripped.as_bytes().get(1) == Some(&b':')
    {
        return Some(stripped.to_owned());
    }
    Some(norm)
}
