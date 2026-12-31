//! UI-thread execution of `/in-app` relay RPC commands (`tabs.open`, `tabs.close`, `tabs.release`,
//! `tabs.focus`, `cdp.send`) against the window's [`browser_pane::BrowserHost`] and `preview.rs`.

use std::time::Duration;

use browser_pane::EngineStatus;
use opencode_kit::servers::ServerKey;
use rune::Tx;
use rune::time::Instant;
use serde_json::{Value, json};

use super::hold;
use super::nav::{BeyondViewportShot, ClassifiedNav, EnabledDomains, ReopenNav, classify_agent_nav, try_navigate_preview_in_place};
use super::relay::{WindowMail, global_hub};
use super::{BrowseHost, BrowseWindowState};
use crate::host::AgentTabTarget;
use crate::preview::{browser_preview_supported, session_server_is_local_for};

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
    pub keep_visible: bool,
    pub domains: EnabledDomains,
    pub crashed: bool,
}

pub(super) struct PendingOpen {
    pub rpc_id: u64,
    pub server_key: ServerKey,
    pub session_id: String,
    pub root_sid: String,
    pub directory: String,
    pub keep_visible: bool,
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
    /// Completing a `Page.navigate` that reopened the tab across preview/web contexts.
    Reopen(Box<ReopenNav>),
    /// Completing a `captureBeyondViewport`/clipped screenshot and restoring CEF OSR metrics.
    BeyondShot(Box<BeyondViewportShot>),
}

impl PendingCdpKind {
    fn in_flight_request_id(&self) -> Option<u64> {
        match self {
            Self::InFlight { request_id } => Some(*request_id),
            Self::Reopen(nav) => nav.in_flight_request_id(),
            Self::BeyondShot(shot) => shot.in_flight_request_id(),
            Self::Waking { .. } => None,
        }
    }
}

pub(super) struct PendingCdp {
    pub rpc_id: u64,
    pub tab_id: u64,
    pub kind: PendingCdpKind,
    pub deadline: Instant,
}

impl PendingCdp {
    pub(super) fn next_wake(&self) -> Instant {
        match &self.kind {
            PendingCdpKind::Reopen(nav) => nav.next_wake(self.deadline),
            PendingCdpKind::BeyondShot(shot) => shot.next_wake(self.deadline),
            PendingCdpKind::Waking { .. } | PendingCdpKind::InFlight { .. } => self.deadline,
        }
    }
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
                meta.domains = EnabledDomains::default();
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
            hold::release_now(app, tab_id);
            fail_pending_cdp_for_tab(app, tab_id, "missing_tab", "In-app browser tab was closed.");
            app.close_browse_tab(&owned.server_key, &owned.root_sid, tab_id, tx);
            hub.reply_ok(rpc_id, json!({}));
            true
        }
        WindowMail::ReleaseTab { rpc_id, target_id, tab_id, caller_session_id } => {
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
            hold::release_now(app, tab_id);
            fail_pending_cdp_for_tab(app, tab_id, "detached", "In-app browser tab was released.");
            hub.reply_ok(rpc_id, json!({}));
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

    let keep_visible = params
        .get("options")
        .and_then(|o| o.get("keepVisible"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    app.browse_mut().pending_opens.push(PendingOpen {
        rpc_id,
        server_key,
        session_id,
        root_sid,
        directory,
        keep_visible,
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
            && let Some(target) = item.target.take()
        {
            if !session_server_is_local_for(app, Some(&item.server_key), Some(&item.session_id)) {
                app.ensure_remote_tunnel(&item.server_key);
                if let AgentTabTarget::Web(ref url) = target {
                    app.grant_remote_navigation(&item.server_key, Some(&item.session_id), url);
                }
            }
            match app.open_browse_tab(&item.server_key, &item.session_id, target, false) {
                Some(tid) => {
                    hold::acquire_now(app, tid);
                    item.opened_tab_id = Some(tid);
                    changed = true;
                }
                None => {
                    hub.reply_err(item.rpc_id, "refused", "Could not open in-app browser tab.");
                    continue;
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
                    hub.reply_err(item.rpc_id, "missing_tab", "In-app browser tab closed before opening.");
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
                            keep_visible: item.keep_visible,
                            domains: EnabledDomains::default(),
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

    // Keep background CEF OSR tabs awake ahead of CDP calls (e.g. `Input.dispatchMouseEvent`).
    hold::acquire_now(app, tab_id);
    if session_id.is_none()
        && let Some(entry) = app.browse_mut().owned_tabs.get_mut(&tab_id)
    {
        entry.domains.observe(&method, &params);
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
                if app.browse_untracked().pending_cdp.len() >= MAX_PENDING_CDP {
                    hub.reply_err(rpc_id, "overloaded", "Too many concurrent CDP requests on this window.");
                    return false;
                }
                if let Some(request_id) = try_navigate_preview_in_place(app, tab_id, hibernated, &spec) {
                    app.browse_mut().pending_cdp.push(PendingCdp {
                        rpc_id, tab_id, kind: PendingCdpKind::InFlight { request_id }, deadline: now + CDP_TIMEOUT,
                    });
                    return false;
                }
                app.reopen_resolved_preview_tab_for(tab_id, Some(&owned.server_key), Some(&owned.session_id), &display_url, spec);
                enqueue_reopen_nav(app, rpc_id, tab_id, owned.target_id, owned.domains, true, now);
                return true;
            }
            Ok(ClassifiedNav::Web(url)) => {
                if !session_server_is_local_for(app, Some(&owned.server_key), Some(&owned.session_id)) {
                    app.ensure_remote_tunnel(&owned.server_key);
                    app.grant_remote_navigation(&owned.server_key, Some(&owned.session_id), &url);
                }
                if is_preview {
                    if app.browse_untracked().pending_cdp.len() >= MAX_PENDING_CDP {
                        hub.reply_err(rpc_id, "overloaded", "Too many concurrent CDP requests on this window.");
                        return false;
                    }
                    let expect_non_blank = !url.eq_ignore_ascii_case("about:blank");
                    // Leaving an isolated `oc-preview://` context requires switching tab context.
                    app.navigate_browser_tab_with_agent(tab_id, &url, true);
                    enqueue_reopen_nav(app, rpc_id, tab_id, owned.target_id, owned.domains, expect_non_blank, now);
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

fn enqueue_reopen_nav(
    app: &mut dyn BrowseHost,
    rpc_id: u64,
    tab_id: u64,
    target_id: String,
    domains: EnabledDomains,
    expect_non_blank: bool,
    now: Instant,
) {
    if app.use_mock_browser() {
        global_hub().reply_ok(rpc_id, json!({ "frameId": "" }));
        return;
    }
    app.browse_mut().pending_cdp.push(PendingCdp {
        rpc_id,
        tab_id,
        kind: PendingCdpKind::Reopen(Box::new(ReopenNav::new(target_id, domains, expect_non_blank))),
        deadline: now + CDP_TIMEOUT,
    });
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
    if method == "Page.captureScreenshot" && session_id.is_none() {
        let is_beyond = params.get("captureBeyondViewport").and_then(Value::as_bool) == Some(true)
            || params.get("clip").is_some_and(|v| !v.is_null());
        let is_nudge = params.get("format").and_then(Value::as_str) == Some("jpeg")
            && params.get("quality").and_then(Value::as_i64) == Some(1);
        if is_nudge
            && app.browse_untracked().pending_cdp.iter().any(|p| {
                p.tab_id == tab_id && matches!(p.kind, PendingCdpKind::BeyondShot(_))
            })
        {
            // Avoid letting a concurrent clipped nudge overwrite Chromium's saved emulation params.
            hub.reply_err(rpc_id, "overloaded", "Full-page screenshot already in progress.");
            return;
        }
        if is_beyond && !app.use_mock_browser() {
            let saved = app.browse_untracked().owned_tabs.get(&tab_id).and_then(|o| o.domains.device_metrics.clone());
            match BeyondViewportShot::start(app, tab_id, params, saved) {
                Ok(shot) => app.browse_mut().pending_cdp.push(PendingCdp {
                    rpc_id, tab_id, kind: PendingCdpKind::BeyondShot(Box::new(shot)), deadline,
                }),
                Err(msg) => hub.reply_err(rpc_id, "refused", &msg),
            }
            return;
        }
    }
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
            PendingCdpKind::Reopen(mut nav) => {
                if !nav.step(app, item.rpc_id, item.tab_id, item.deadline, now) {
                    keep.push(PendingCdp {
                        rpc_id: item.rpc_id,
                        tab_id: item.tab_id,
                        kind: PendingCdpKind::Reopen(nav),
                        deadline: item.deadline,
                    });
                }
            }
            PendingCdpKind::BeyondShot(mut shot) => {
                if !shot.step(app, item.rpc_id, item.tab_id, item.deadline, now) {
                    keep.push(PendingCdp {
                        rpc_id: item.rpc_id, tab_id: item.tab_id,
                        kind: PendingCdpKind::BeyondShot(shot), deadline: item.deadline,
                    });
                }
            }
        }
    }

    app.browse_mut().pending_cdp.extend(keep);
}

/// Drains a bounded batch of `BrowserHost::cdp_events` and forwards events for owned tabs to the
/// `/in-app` relay. Returns `true` if more events remain queued for the next tick.
pub(super) fn drain_cdp_events(app: &mut dyn BrowseHost) -> bool {
    if !app.browser_untracked().host.has_cdp_events() {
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
        hold::release_now(app, tid);
        fail_pending_cdp_for_tab(app, tid, "missing_tab", "In-app browser tab was closed.");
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
        if let Some(request_id) = p.kind.in_flight_request_id() {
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
    hold::clear_all(app);
    let cancel_ids: Vec<u64> = {
        let st: &mut BrowseWindowState = app.browse_mut();
        st.owned_tabs.clear();
        st.pending_opens.clear();
        st.pending_cdp
            .drain(..)
            .filter_map(|p| p.kind.in_flight_request_id())
            .collect()
    };
    for req_id in cancel_ids {
        app.browser_mut().host.cancel_cdp(req_id);
    }
}
