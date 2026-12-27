//! Split-aware background job dispatch for Connect and MCP requests.
//!
//! Frame-0 catalog/picker reads (`SyncCatalogs`, `PickerRead`) and MCP server listing
//! (`McpRequest::ListServers`) run directly in `main.wasm`. Connect dialog and credential-mutation
//! jobs wait for the lazy `connect` chunk; MCP dialog, toggle, and sign-in jobs wait for `connect_aux`.

use std::time::Duration;

use opencode_feature_connect::{
    CatalogReply, CatalogRequest, ConnectJob, ConnectReply, apply_reply_on as connect_apply_reply_on,
    execute_request as connect_execute_request, run,
};
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use opencode_feature_mcp::execute_request as mcp_execute_request;
use opencode_feature_mcp::{McpJob, McpReply, McpRequest, execute_list_request};
use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;
use rune::Tx;

use super::pending::{PendingConnectAction, capture_server_token};
use super::split;
use crate::App;
use crate::jobs::Apply;

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn catalog_apply(target: ServerKey, reply: CatalogReply) -> Apply {
    Box::new(move |s: &mut App, tx: &mut Tx| apply_catalog_reply_split(s, &target, reply, tx))
}

fn apply_catalog_reply_split(s: &mut App, target: &ServerKey, reply: CatalogReply, tx: &mut Tx) {
    let Some(remaining) = run::apply_catalog_reply_on(s, target, reply, tx) else { return };
    let reply = remaining.into_connect();
    if let Some(m) = split::ready_or_loaded(s) {
        (m.apply_connect_reply_on)(s, target, reply, tx);
    } else {
        let server_token = capture_server_token(s, target);
        split::enqueue_deferred(s, PendingConnectAction::ConnectReply { server: target.clone(), server_token, reply });
    }
}

fn spawn_catalog_request(s: &mut App, target: ServerKey, delay: Duration, request: CatalogRequest) {
    let key = target.clone();
    crate::servers::runtime::with_server_no_snap(s, &key, |s| {
        s.job_after_async(delay, move |srv| async move {
            let reply = run::execute_catalog_request(&srv, request).await;
            catalog_apply(target, reply)
        });
    });
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn connect_apply_loaded(target: ServerKey, reply: ConnectReply) -> Apply {
    Box::new(move |s: &mut App, tx: &mut Tx| connect_apply_reply_on(s, &target, reply, tx))
}

/// Dispatches a non-catalog [`ConnectJob`] once the `connect` split chunk is loaded, keeping the
/// full `ConnectRequest`/`ConnectReply` async state machine and apply closure out of `main.wasm`.
#[inline(never)]
pub(super) fn spawn_connect_job_loaded(s: &mut App, target: ServerKey, job: ConnectJob) {
    match job {
        ConnectJob::Server { delay, request } => {
            let key = target.clone();
            crate::servers::runtime::with_server_no_snap(s, &key, |s| {
                s.job_after_async(delay, move |srv| async move {
                    let reply = connect_execute_request(&srv, request).await;
                    connect_apply_loaded(target, reply)
                });
            });
        }
        ConnectJob::Timer { delay, reply } => {
            let key = target.clone();
            crate::servers::runtime::with_server_no_snap(s, &key, |s| {
                s.job_after(delay, move |_| connect_apply_loaded(target, reply));
            });
        }
        ConnectJob::Defer { reply } => {
            let Some(token) = crate::servers::runtime::with_server_no_snap(s, &target, |s| s.server_jobs_token()) else {
                return;
            };
            s.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                if token.strong_count() == 0 { return; }
                crate::servers::runtime::with_server(s, &target, |s| connect_apply_reply_on(s, &target, reply, tx));
            }) as Apply);
        }
    }
}

pub(crate) fn spawn_connect_job_on(s: &mut App, server: &ServerKey, job: ConnectJob) {
    let Some(target) = s.checkout.resolve_server(server) else { return };
    let job = match job {
        ConnectJob::Server { delay, request } => match CatalogRequest::from_connect(request) {
            Ok(catalog) => {
                spawn_catalog_request(s, target, delay, catalog);
                return;
            }
            Err(request) => ConnectJob::Server { delay, request },
        },
        ConnectJob::Timer { reply: ConnectReply::None, .. }
        | ConnectJob::Defer { reply: ConnectReply::None } => return,
        other => other,
    };
    if let Some(m) = split::ready_or_loaded(s) {
        (m.spawn_connect_job_on)(s, target, job);
    } else {
        let server_token = capture_server_token(s, &target);
        split::enqueue_deferred(s, PendingConnectAction::ConnectJob { server: target, server_token, job });
    }
}

fn mcp_job_needs_module(job: &McpJob) -> bool {
    !matches!(
        job,
        McpJob::Server { request: McpRequest::ListServers { .. }, .. }
            | McpJob::Timer { reply: McpReply::None, .. }
            | McpJob::Defer { reply: McpReply::None }
    )
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn start_loaded_mcp(
    srv: &Server,
    request: McpRequest,
) -> Result<opencode_kit::async_task::BoxFuture<'_, McpReply>, McpRequest> {
    match split::aux_loaded_module() {
        Some(m) => Ok((m.execute_mcp_request)(srv, request)),
        None => Err(request),
    }
}

async fn execute_mcp_request_split(srv: &Server, request: McpRequest) -> McpReply {
    let other = match execute_list_request(srv, request).await {
        Ok(reply) => return reply,
        Err(other) => other,
    };
    match start_loaded_mcp(srv, other) {
        Ok(fut) => fut.await,
        Err(other) => {
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            { mcp_execute_request(srv, other).await }
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            { drop(other); McpReply::None }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
fn mcp_apply(target: ServerKey, reply: McpReply) -> Apply {
    Box::new(move |s: &mut App, tx: &mut Tx| apply_mcp_reply_split(s, &target, reply, tx))
}

fn apply_mcp_reply_split(s: &mut App, target: &ServerKey, reply: McpReply, tx: &mut Tx) {
    let remaining = match reply {
        McpReply::ServersListed { dir, result } => {
            let Ok(list) = result else { return };
            let open_detail = s
                .kernel
                .slots
                .try_untracked(&crate::mcp::MCP)
                .is_some_and(|m| m.has_open_detail(target, &dir));
            if open_detail {
                McpReply::ServersListed { dir, result: Ok(list) }
            } else {
                s.kernel.slots.get_mut(&crate::mcp::MCP).insert_list(target, dir, list, tx);
                return;
            }
        }
        McpReply::None => return,
        other => other,
    };
    if let Some(m) = split::aux_ready_or_loaded(s) {
        (m.apply_mcp_reply_on)(s, target, remaining, tx);
    } else {
        let server_token = capture_server_token(s, target);
        split::enqueue_deferred_aux(s, PendingConnectAction::McpReply { server: target.clone(), server_token, reply: remaining });
    }
}

pub(crate) fn spawn_mcp_job_on(s: &mut App, server: &ServerKey, job: McpJob) {
    if mcp_job_needs_module(&job) && split::aux_ready_or_loaded(s).is_none() {
        let server_token = capture_server_token(s, server);
        split::enqueue_deferred_aux(s, PendingConnectAction::McpJob { server: server.clone(), server_token, job });
        return;
    }
    let target = server.clone();
    match job {
        McpJob::Server { delay, request } => {
            crate::servers::runtime::with_server_no_snap(s, server, |s| {
                s.job_after_async(delay, move |srv| async move {
                    let reply = execute_mcp_request_split(&srv, request).await;
                    mcp_apply(target, reply)
                });
            });
        }
        McpJob::Timer { delay, reply } => {
            crate::servers::runtime::with_server_no_snap(s, server, |s| {
                s.job_after(delay, move |_| mcp_apply(target, reply));
            });
        }
        McpJob::Defer { reply } => {
            s.later(Box::new(move |s: &mut App, tx: &mut Tx| {
                crate::servers::runtime::with_server(s, &target, |s| apply_mcp_reply_split(s, &target, reply, tx));
            }) as Apply);
        }
    }
}