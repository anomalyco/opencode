use serde_json::Value;

use super::super::types::{
    AttachOutcome, RpcCallError, TunnelUpgradeError, TunnelUpgradeFailureKind,
};
use crate::wire_error::{WireError, WireKind};

fn parse_error_envelope(body: &[u8]) -> Option<Value> {
    crate::json::from_slice(body).ok()
}

fn envelope_str<'a>(parsed: &'a Option<Value>, key: &str) -> Option<&'a str> {
    parsed.as_ref().and_then(|v| v.get(key)).and_then(Value::as_str)
}

/// Classifies a non-2xx HTTP RPC response (`packages/server/src/handlers/rpc.ts`,
/// `packages/gui-plugins/src/browser/pane-machine.ts:184-193`).
/// Parses structured `_tag` / `type` before falling back to untagged `404 | 405 | 501`
/// `Unsupported` so domain 404s (`SessionNotFoundError`, `LocationNotFoundError`) are preserved.
pub fn classify_error(method: &str, path: &str, status: u16, body: &[u8]) -> RpcCallError {
    let parsed = parse_error_envelope(body);
    let (tag, err_type) = (envelope_str(&parsed, "_tag"), envelope_str(&parsed, "type"));
    let msg = envelope_str(&parsed, "message").map_or_else(|| format!("HTTP {status}"), str::to_owned);
    if tag == Some("SessionNotFoundError") {
        return RpcCallError::missing(msg);
    }
    if tag == Some("LocationNotFoundError") {
        return RpcCallError::transport(WireError::new("POST", path, WireKind::Status { status, tag: tag.map(str::to_owned), message: Some(msg) }));
    }
    match err_type {
        Some("rpc.unavailable") => return RpcCallError::unavailable(msg),
        Some("rpc.not_found" | "rpc.method_not_found") => return RpcCallError::unsupported(msg),
        Some("rpc.invalid_input") => return RpcCallError::invalid_input(msg),
        Some("unavailable") if msg == "Session not found." => return RpcCallError::missing(msg),
        Some("unavailable") => return RpcCallError::unavailable(msg),
        Some("rpc.internal" | "rpc.invalid_output") => return RpcCallError::internal(msg),
        _ => {}
    }
    if matches!(status, 404 | 405 | 501) {
        return RpcCallError::unsupported(format!("Server returned HTTP {status} for {method}."));
    }
    RpcCallError::transport(WireError::new("POST", path, WireKind::Status { status, tag: tag.map(str::to_owned), message: Some(msg) }))
}

/// Maps an `attach` HTTP error body into [`AttachOutcome`], distinguishing `rpc.unavailable`
/// (browser plugin not registered yet -> `PRE-08` retry) from handler-level `"unavailable"`
/// (missing session -> `Missing`; other -> backoff) and domain 404 `_tag` errors.
pub fn classify_attach_error(status: u16, body: &[u8]) -> AttachOutcome {
    if matches!(status, 401 | 403) {
        return AttachOutcome::Unavailable;
    }
    let parsed = parse_error_envelope(body);
    match (envelope_str(&parsed, "_tag"), envelope_str(&parsed, "type"), envelope_str(&parsed, "message")) {
        (Some("SessionNotFoundError"), _, _) | (_, Some("unavailable"), Some("Session not found.")) => AttachOutcome::Missing,
        (Some("LocationNotFoundError"), _, _) | (_, Some("unavailable"), _) => AttachOutcome::Closed,
        (_, Some("rpc.unavailable"), _) => AttachOutcome::Unavailable,
        (_, Some("rpc.not_found" | "rpc.method_not_found" | "rpc.invalid_input"), _) => AttachOutcome::Unsupported,
        _ if matches!(status, 404 | 405 | 501) => AttachOutcome::Unsupported,
        _ => AttachOutcome::Transport(format!("HTTP {status}")),
    }
}

pub(super) fn classify_ticket_error(message: &str, status: Option<u16>) -> TunnelUpgradeError {
    let mk = |kind, msg| match status {
        Some(s) => TunnelUpgradeError::with_status(kind, msg, s),
        None => TunnelUpgradeError::new(kind, msg),
    };
    let lower = message.to_ascii_lowercase();
    let has_any = |pats: &[&str]| pats.iter().any(|p| lower.contains(p));
    if matches!(status, Some(401 | 403)) || has_any(&["401", "403", "unauthor", "forbid"]) {
        return mk(TunnelUpgradeFailureKind::Auth, format!("Browser stream ticket request failed authentication: {message}"));
    }
    if matches!(status, Some(404 | 405 | 501)) || has_any(&["rpc.not_found", "sessionnotfound", "session not found", "stream tunnel is disabled"]) {
        return mk(TunnelUpgradeFailureKind::Protocol, format!("Browser stream ticket is not supported for this attachment: {message}"));
    }
    if !has_any(&["connection reset", "unexpected eof", "broken pipe", "timed out"])
        && has_any(&["cert", "self-signed", "self_signed", "unable to verify", "unknown issuer", "hostname mismatch"])
    {
        return TunnelUpgradeError::new(TunnelUpgradeFailureKind::Tls, format!("Browser stream ticket request failed TLS verification: {message}"));
    }
    mk(TunnelUpgradeFailureKind::Ticket, format!("Could not obtain browser stream upgrade ticket: {message}"))
}
