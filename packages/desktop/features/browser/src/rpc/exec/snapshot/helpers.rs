//! Shared tab, ref and CDP-cancel combinators for the `rpc/exec/*` executors.

use opencode_kit::browser_rpc::{Command, Outcome, Tab, failure_code};
use serde_json::Value;

use super::super::super::session::SessionAttachment;
use super::super::check_page_guards;
use super::super::super::super::host::BrowserRpcHost;

/// Resolved `(backendDOMNodeId, oopif_cdp_session, frame_id)` tuple for an element ref.
pub(in super::super) type ResolvedRef = (i64, Option<String>, Option<String>);

pub(in super::super) fn op_fail(msg: impl Into<String>) -> Outcome {
    Outcome::fail(failure_code::OPERATION_FAILED, msg)
}

pub(in super::super) fn cancel_cdp_pending(app: &mut dyn BrowserRpcHost, pending: &mut Vec<(u64, Option<String>)>) {
    for (req_id, _) in pending.drain(..) {
        app.browser_mut().host.cancel_cdp(req_id);
    }
}

pub(in super::super) fn cmd_tab_id(cmd: &Command) -> Result<&str, Outcome> {
    cmd.tab_id().ok_or_else(|| op_fail("Missing tabID."))
}

pub(in super::super) fn require_str_arg<'a>(cmd: &'a Command, field: &str, missing: &str) -> Result<&'a str, Outcome> {
    cmd.action.get(field).and_then(Value::as_str).ok_or_else(|| op_fail(missing))
}

pub(in super::super) fn resolve_tab_id<'a>(
    att: &SessionAttachment,
    app: &dyn BrowserRpcHost,
    cmd: &'a Command,
) -> Result<(&'a str, u64), Outcome> {
    let wire_id = cmd_tab_id(cmd)?;
    let host_id = att.resolve_tab(app, wire_id).map_err(op_fail)?;
    Ok((wire_id, host_id))
}

pub(in super::super) fn resolve_tab_and_guard(
    att: &SessionAttachment,
    app: &dyn BrowserRpcHost,
    wire_id: &str,
    action: &str,
) -> Result<u64, Outcome> {
    let host_id = att.resolve_tab(app, wire_id).map_err(op_fail)?;
    check_page_guards(app, host_id, action)?;
    Ok(host_id)
}

pub(in super::super) fn resolve_guarded_tab<'a>(
    att: &SessionAttachment,
    app: &dyn BrowserRpcHost,
    cmd: &'a Command,
    action: &str,
) -> Result<(&'a str, u64), Outcome> {
    let wire_id = cmd_tab_id(cmd)?;
    let host_id = resolve_tab_and_guard(att, app, wire_id, action)?;
    Ok((wire_id, host_id))
}

pub(in super::super) fn resolve_guarded_wire_tab(
    att: &SessionAttachment,
    app: &dyn BrowserRpcHost,
    cmd: &Command,
    action: &str,
) -> Result<(u64, Tab), Outcome> {
    let (_, host_id) = resolve_guarded_tab(att, app, cmd, action)?;
    let tab = att.wire_tab(app, host_id).ok_or_else(|| op_fail("Tab unavailable."))?;
    Ok((host_id, tab))
}

pub(in super::super) fn resolve_agent_tab(
    att: &SessionAttachment,
    app: &dyn BrowserRpcHost,
    cmd: &Command,
    action: &str,
) -> Result<u64, Outcome> {
    let (_, host_id) = resolve_guarded_tab(att, app, cmd, action)?;
    if !app.browser().host.engine_agent_tools() {
        return Err(Outcome::fail(
            failure_code::UNSUPPORTED,
            "Acting on pages requires an updated browser engine.",
        ));
    }
    Ok(host_id)
}

pub(in super::super) fn resolve_ref_str(
    att: &SessionAttachment,
    host_id: u64,
    raw_ref: &str,
) -> Result<ResolvedRef, Outcome> {
    att.refs
        .get(&host_id)
        .and_then(|r| r.resolve(raw_ref).map(|(bid, sid)| (bid, sid, r.frame_of(raw_ref))))
        .ok_or_else(|| {
            Outcome::fail(
                failure_code::STALE_REF,
                format!("Element ref {raw_ref} is stale or absent. Refresh the snapshot first."),
            )
        })
}

pub(in super::super) fn resolve_cmd_ref(
    att: &SessionAttachment,
    host_id: u64,
    cmd: &Command,
    field: &str,
) -> Result<ResolvedRef, Outcome> {
    let raw_ref = cmd
        .action
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| op_fail(format!("Missing {field}.")))?;
    resolve_ref_str(att, host_id, raw_ref)
}
