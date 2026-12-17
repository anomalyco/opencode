use opencode_kit::client::Server;
use opencode_kit::integration::{McpServer, McpStatus, MethodKind};

use super::{McpReply, McpRequest, ToggleOutcome, sign_in};

/// Executes [`McpRequest::ListServers`] without pulling toggle or OAuth request code.
/// Returns `Err(request)` for dialog and mutation requests handled by [`execute_request`].
pub fn execute_list_request(srv: &Server, request: McpRequest) -> Result<McpReply, McpRequest> {
    match request {
        McpRequest::ListServers { dir } => {
            let result = srv.mcp_servers((!dir.is_empty()).then_some(dir.as_str()));
            Ok(McpReply::ServersListed { dir, result })
        }
        other => Err(other),
    }
}

/// Executes an [`McpRequest`] off the UI thread against the live [`Server`].
pub fn execute_request(srv: &Server, request: McpRequest) -> McpReply {
    match request {
        McpRequest::ListServers { dir } => {
            let result = srv.mcp_servers((!dir.is_empty()).then_some(dir.as_str()));
            McpReply::ServersListed { dir, result }
        }
        McpRequest::Toggle { toggle, enabled } => {
            let at = (!toggle.dir.is_empty()).then_some(toggle.dir.as_str());
            let outcome = match toggle_on_server(srv, at, &toggle.name, enabled) {
                Ok(outcome) => outcome,
                Err(e) => ToggleOutcome::Threw(e),
            };
            McpReply::ToggleSettled { toggle, outcome }
        }
        McpRequest::OauthStatus { dir, integration, attempt, poll } => {
            let at = (!dir.is_empty()).then_some(dir.as_str());
            let outcome = match srv.oauth_status(&integration, &attempt, at) {
                Ok(opencode_kit::integration::AttemptStatus::Pending(_)) => sign_in::PollOutcome::Pending,
                Ok(opencode_kit::integration::AttemptStatus::Complete) => sign_in::PollOutcome::Complete,
                Ok(opencode_kit::integration::AttemptStatus::Failed(m)) => sign_in::PollOutcome::Failed(m),
                Ok(opencode_kit::integration::AttemptStatus::Expired) => sign_in::PollOutcome::Expired,
                Err(e) => sign_in::PollOutcome::Unreachable(e),
            };
            McpReply::SignInPolled { attempt, poll, outcome }
        }
        McpRequest::OauthComplete { dir, integration, attempt, submit, code } => {
            let at = (!dir.is_empty()).then_some(dir.as_str());
            let result = srv.oauth_complete(&integration, &attempt, at, &code);
            McpReply::SignInSubmitted { attempt, submit, result }
        }
        McpRequest::SyncAfterSignIn { dir, attempt, sync } => {
            let at = (!dir.is_empty()).then_some(dir.as_str());
            let result = srv.mcp_servers(at);
            McpReply::SignInSynced { dir, attempt, sync, result }
        }
        McpRequest::OauthCancel { dir, integration, attempt } => {
            let at = (!dir.is_empty()).then_some(dir.as_str());
            drop(srv.oauth_cancel(&integration, &attempt, at));
            McpReply::None
        }
    }
}

fn toggle_on_server(srv: &Server, at: Option<&str>, name: &str, enabled: bool) -> Result<ToggleOutcome, String> {
    let found = srv.mcp_servers(at)?.into_iter().find(|s| s.name == name);
    let Some(found) = found else {
        return Ok(ToggleOutcome::Listed { list: srv.mcp_servers(at)?, started: None });
    };
    if !enabled || !matches!(found.status, McpStatus::NeedsAuth(_)) {
        srv.mcp_toggle(name, at, enabled)?;
    }
    let list = srv.mcp_servers(at)?;
    let current = list.iter().find(|s| s.name == name);
    // A server that needs to sign in starts its browser sign-in.
    let started = match current {
        Some(McpServer { status: McpStatus::NeedsAuth(_), integration: Some(id), .. }) if enabled => {
            let integration = srv.integration(id, at)?;
            let method = integration
                .methods
                .iter()
                .find(|m| m.kind == MethodKind::Oauth && m.form.is_empty())
                .ok_or_else(|| format!("MCP server {name} requires an interactive authentication form"))?;
            Some((id.clone(), srv.oauth_connect(id, at, method.id.as_deref().unwrap_or_default(), None)?))
        }
        _ => None,
    };
    Ok(ToggleOutcome::Listed { list, started })
}
