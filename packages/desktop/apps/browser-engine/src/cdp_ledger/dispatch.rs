//! Outbound typed CDP and site-cookie dispatch for one tab.

use std::sync::atomic::{AtomicI32, Ordering};

use cef::{ImplBrowser, ImplBrowserHost};
use serde_json::{Value, json};

use crate::frame_authority::{Dispatch, Post};
use crate::output::Output;
use crate::wire::EngineMsg;

use super::{
    CdpPending, EXTENSION_SURFACE, grant_gated, granted_origin, max_cdp_response_bytes,
    send_cdp_err, send_cdp_reply,
};

#[allow(clippy::too_many_arguments)]
fn send_cdp_or_reject(
    tab_id: u64,
    request_id: u64,
    t: &crate::engine::ManagedTab,
    next_cdp_id: &AtomicI32,
    out_tx: &Output,
    pending: CdpPending,
    method: &str,
    params: Value,
    session_id: Option<String>,
) -> bool {
    let msg_id = next_cdp_id.fetch_add(1, Ordering::Relaxed);
    t.cdp_id_map.lock().unwrap().insert(msg_id, pending);
    let mut payload = json!({ "id": msg_id, "method": method, "params": params });
    if let Some(sid) = session_id {
        payload["sessionId"] = Value::String(sid);
    }
    let raw = payload.to_string();
    if t.host.send_dev_tools_message(Some(raw.as_bytes())) != 1 {
        t.cdp_id_map.lock().unwrap().remove(&msg_id);
        send_cdp_err(out_tx, tab_id, request_id, "send_dev_tools_message rejected");
        return false;
    }
    true
}

/// Validates and dispatches one `HostMsg::TypedCdpCall`: whole extension tabs are refused,
/// `Input.*` routes through the serialized per-tab [`crate::input_guard::InputGuard`],
/// `Page.handleJavaScriptDialog` refuses while a user prompt/leave dialog is active, profiling is
/// refused while extensions are active (a recorded difference), and the ledger decides the rest.
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_typed_cdp_call(
    tab_id: u64,
    request_id: u64,
    not_ready_reason: Option<&str>,
    t: &crate::engine::ManagedTab,
    prompt_shared: &crate::prompts::PromptShared,
    permissions: &crate::permissions::PermissionTracker,
    next_cdp_id: &AtomicI32,
    out_tx: &Output,
    extensions_active: bool,
    method: String,
    mut params: Value,
    session_id: Option<String>,
    frame_id: Option<String>,
) {
    let surface =
        crate::engine::classify_surface(Some(&t.browser), t.is_popup, &t.snap, &t.prompts, &t.cdp_ledger);
    let profiling = ["HeapProfiler.", "Profiler.", "Tracing."].iter().any(|p| method.starts_with(p));
    let reach = grant_gated(t).then(|| {
        t.cdp_ledger.lock().unwrap().reach(&method, session_id.as_deref(), frame_id.as_deref(), &params)
    });
    let oopif_inherited_blocked = reach.as_ref().is_some_and(|r| granted_origin(t, permissions, r).is_some());
    if method == "Page.handleJavaScriptDialog" {
        if t.prompts.has_leave_dialog() || t.prompts.has_non_js_prompt() {
            return send_cdp_err(
                out_tx,
                tab_id,
                request_id,
                "The user is answering a prompt over this page. Wait for them, or use another tab.",
            );
        }
        if not_ready_reason.is_none()
            && !oopif_inherited_blocked
            && surface != crate::engine::Surface::WholeTab
            && session_id.is_none()
        {
            let accept = params.get("accept").and_then(Value::as_bool).unwrap_or(false);
            let prompt_text = params.get("promptText").and_then(Value::as_str).unwrap_or("");
            if let Some(now_empty) = t.prompts.answer_next_js_dialog(accept, prompt_text) {
                if now_empty {
                    let _ = out_tx.send(EngineMsg::DialogsReset { tab_id });
                }
                let _ = out_tx.send(EngineMsg::CdpEvent {
                    tab_id,
                    method: "Page.javascriptDialogClosed".into(),
                    params: json!({ "result": accept, "userInput": prompt_text }),
                    session_id: None,
                });
                return send_cdp_reply(out_tx, tab_id, request_id, true, json!({}));
            }
        }
    }
    if method.starts_with("Input.") {
        let pre = if let Some(reason) = not_ready_reason {
            Err(reason.to_owned())
        } else if oopif_inherited_blocked {
            Err(crate::permissions::INHERITED_PERMISSION_MSG.into())
        } else if session_id.is_some() {
            Err("Input DevTools calls must target the page root session.".into())
        } else {
            browser_policy::check_typed_cdp(&method, &params, true)
        };
        if let Err(msg) = pre {
            return send_cdp_err(out_tx, tab_id, request_id, msg);
        }
        t.cdp_ledger.lock().unwrap().app_attached = true;
        if t.render_mode.is_awake() {
            crate::input_fps::boost(tab_id, &t.host);
        }
        if let Err(msg) = t
            .input_guard
            .lock()
            .unwrap()
            .enqueue(crate::input_guard::InputCall::single(request_id, method, params))
        {
            return send_cdp_err(out_tx, tab_id, request_id, msg);
        }
        crate::input_guard::pump(
            tab_id, &t.input_guard, &t.browser, &t.host, t.is_popup, t.isolated, t.preview.is_some(),
            &t.snap, &t.prompts, permissions, &t.cdp_ledger, &t.emulation_scale, &t.cdp_id_map,
            next_cdp_id, out_tx,
        );
        return;
    }
    let trace_start_pid = if method == "Tracing.start" {
        let pid = t.prompts.committed_main_renderer_pid(Some(&t.browser));
        if pid == 0 && let Some(f) = t.browser.main_frame() {
            crate::tab_client::ping_renderer_pid(&f);
        }
        pid
    } else {
        0
    };
    let checked = if let Some(reason) = not_ready_reason {
        Err(reason.to_owned())
    } else if oopif_inherited_blocked {
        Err(crate::permissions::INHERITED_PERMISSION_MSG.into())
    } else if surface == crate::engine::Surface::WholeTab {
        Err(EXTENSION_SURFACE.into())
    } else if profiling && extensions_active {
        Err("Agent browser tools cannot profile pages while browser extensions are active.".into())
    } else if profiling && session_id.is_some() {
        Err("Agent profiling commands only target the tab's own main renderer process.".into())
    } else if method == "Tracing.start" && params.get("transferMode").and_then(Value::as_str) != Some("ReportEvents") {
        Err("Tracing.start only permits transferMode 'ReportEvents'.".into())
    } else if method == "Tracing.start" && trace_start_pid == 0 {
        Err("Tab renderer process ID is not ready yet; wait for the page to load and retry browser.trace.start.".into())
    } else if method == "Tracing.end" && !prompt_shared.is_trace_owner(tab_id) {
        Err("No active performance trace is owned by this tab.".into())
    } else if let Err(e) = browser_policy::check_typed_cdp(&method, &params, true) {
        Err(e)
    } else {
        t.cdp_ledger.lock().unwrap().verify_typed_call(&method, &mut params, session_id.as_deref(), frame_id.as_deref())
    };
    let post = match checked {
        Err(err) => return send_cdp_err(out_tx, tab_id, request_id, err),
        Ok(Dispatch::ReplayWebTargets { replay }) => {
            for (params, session_id) in replay {
                let _ = out_tx.send(EngineMsg::CdpEvent {
                    tab_id,
                    method: "Target.attachedToTarget".into(),
                    params,
                    session_id,
                });
            }
            return send_cdp_reply(out_tx, tab_id, request_id, true, json!({}));
        }
        Ok(Dispatch::ReEnable) => {
            let disable = t.cdp_ledger.lock().unwrap().runtime_disable(session_id.as_deref());
            t.host.send_dev_tools_message(Some(disable.as_bytes()));
            for binding in [
                t.passkeys.binding_msg(session_id.as_deref()),
                Some(t.media_gate.binding_msg(session_id.as_deref())),
                t.clipboard_gate.binding_msg(session_id.as_deref()),
            ]
            .into_iter()
            .flatten()
            {
                t.host.send_dev_tools_message(Some(binding.as_bytes()));
            }
            Post::None
        }
        Ok(Dispatch::Send(post)) => post,
    };
    let started_trace = method == "Tracing.start";
    if started_trace {
        if let Err(owner) = prompt_shared.try_claim_trace(tab_id) {
            let msg = if owner == tab_id {
                "A performance trace is already active in this tab. Use browser.trace.stop({tabID}) to finish it before starting another."
            } else {
                "Another tab owns the active performance trace. Wait for its owner to finish; do not stop or replace another tab's recording."
            };
            return send_cdp_err(out_tx, tab_id, request_id, msg);
        }
        t.prompts.trace_pid.store(trace_start_pid, Ordering::Release);
    }
    let pending = CdpPending::Raw {
        request_id,
        max_bytes: max_cdp_response_bytes(&method),
        typed: Some((post, session_id.clone())),
        reach,
        is_tracing_start: started_trace,
    };
    if method == "Network.emulateNetworkConditionsByRule"
        && params.get("offline").and_then(Value::as_bool) == Some(true)
        && let Some(sid) = session_id.as_deref()
    {
        let enable = t.cdp_ledger.lock().unwrap().worker_network_enable(sid);
        if let Some(enable) = enable {
            t.host.send_dev_tools_message(Some(enable.as_bytes()));
        }
    }
    if !send_cdp_or_reject(tab_id, request_id, t, next_cdp_id, out_tx, pending, &method, params, session_id)
        && started_trace
    {
        t.prompts.trace_pid.store(0, Ordering::Release);
        prompt_shared.release_trace(tab_id);
    }
}

/// Navigates an existing isolated preview tab in place via CDP `Page.navigate` when `spec` stays
/// inside its current `PreviewGrant`, keeping back/forward history intact.
pub(crate) fn handle_navigate_preview(
    tab_id: u64,
    request_id: u64,
    not_ready_reason: Option<&str>,
    t: &crate::engine::ManagedTab,
    next_cdp_id: &AtomicI32,
    out_tx: &Output,
    spec: &crate::wire::PreviewSpec,
) {
    if let Some(reason) = not_ready_reason {
        return send_cdp_err(out_tx, tab_id, request_id, reason);
    }
    let Some(internal_url) = t.preview.as_ref().and_then(|g| g.same_grant_url(spec)) else {
        return send_cdp_err(out_tx, tab_id, request_id, "Preview navigation is outside the tab's current grant.");
    };
    t.cdp_ledger.lock().unwrap().app_attached = true;
    t.prompts.set_pending_top_url(Some(internal_url.clone()));
    let pending = CdpPending::Raw {
        request_id,
        max_bytes: max_cdp_response_bytes("Page.navigate"),
        typed: Some((Post::None, None)),
        reach: None,
        is_tracing_start: false,
    };
    send_cdp_or_reject(tab_id, request_id, t, next_cdp_id, out_tx, pending, "Page.navigate", json!({ "url": internal_url }), None);
}

pub(crate) fn handle_site_cookies(
    tab_id: u64,
    request_id: u64,
    not_ready_reason: Option<&str>,
    t: &crate::engine::ManagedTab,
    next_cdp_id: &AtomicI32,
    out_tx: &Output,
) {
    if let Some(reason) = not_ready_reason {
        return send_cdp_err(out_tx, tab_id, request_id, reason);
    }
    let url = t.snap.lock().unwrap().url.clone();
    if browser_policy::destination_origin(&url).is_none() {
        return send_cdp_reply(out_tx, tab_id, request_id, true, json!({ "cookies": 0 }));
    }
    send_cdp_or_reject(
        tab_id,
        request_id,
        t,
        next_cdp_id,
        out_tx,
        CdpPending::CookieCount(request_id),
        "Network.getCookies",
        json!({ "urls": [url] }),
        None,
    );
}