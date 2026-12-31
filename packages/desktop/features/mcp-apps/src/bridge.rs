//! JSON-RPC 2.0 request and notification dispatch between loopback MCP App wrapper pages and the
//! OpenCode server (`POST /api/experimental/mcp/:server/app/{resource,call}`).

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use opencode_kit::servers::ServerKey;
use rune::Tx;
use rune::time::Instant;
use serde_json::{Map, Value, json};

use super::host::McpAppsHost;
use super::machine::{Placement, TabEvent, step_tab};
use super::protocol::{
    MCP_APP_MAX_HEIGHT, MCP_APP_PROTOCOL, RpcId, RpcMessage, clamp_height,
    decode_model_context_update, decode_rpc, decode_user_message_request, rpc_error,
    rpc_notification, rpc_result, strip_resource_types, validate_external_link,
};
use super::reveal::size_hidden_view;
use super::server::{InboundPacket, McpAppHttpServer};
use super::model_context::set_model_context;
use super::state::{McpAppEntry, ViewKey};

pub(super) fn handle_inbound(
    host: &mut dyn McpAppsHost,
    pkt: InboundPacket,
    dark: bool,
    locale: &'static str,
    touched_sessions: &mut HashSet<(ServerKey, String)>,
    tx: &mut Tx,
) -> bool {
    let Some(msg) = decode_rpc(&pkt.message) else {
        return false;
    };
    let Some(key) = host
        .mcp_apps_untracked()
        .token_to_key
        .get(&pkt.token)
        .cloned()
    else {
        return false;
    };
    let Some(srv) = McpAppHttpServer::try_global() else {
        return false;
    };
    match msg.id {
        None => handle_notification(host, &key, &pkt.token, &msg, &srv, touched_sessions),
        Some(ref id) => handle_request(
            host,
            &key,
            &pkt.token,
            id,
            &msg,
            &pkt.time_zone,
            dark,
            locale,
            &srv,
            touched_sessions,
            tx,
        ),
    }
}

fn handle_notification(
    host: &mut dyn McpAppsHost,
    key: &ViewKey,
    token: &str,
    msg: &RpcMessage,
    srv: &McpAppHttpServer,
    touched_sessions: &mut HashSet<(ServerKey, String)>,
) -> bool {
    match msg.method.as_str() {
        "ui/notifications/initialized" => {
            let payload = {
                let state = host.mcp_apps_mut();
                let Some(entry) = state.entries.get_mut(key) else {
                    return false;
                };
                if let Some(ready) = entry.ready_mut() {
                    step_tab(&mut ready.tab, TabEvent::Initialized(Instant::now()));
                }
                (Rc::clone(&entry.input), entry.call.tool_result_json())
            };
            srv.push_rpc(
                token,
                &rpc_notification(
                    "ui/notifications/tool-input",
                    json!({ "arguments": &*payload.0 }),
                ),
            );
            srv.push_rpc(
                token,
                &rpc_notification("ui/notifications/tool-result", payload.1),
            );
            true
        }
        "ui/notifications/size-changed" => {
            let Some(next_h) = msg
                .params
                .as_ref()
                .and_then(|p| p.get("height"))
                .and_then(Value::as_f64)
                .and_then(clamp_height)
            else {
                return false;
            };
            let state = host.mcp_apps_mut();
            let Some(entry) = state.entries.get_mut(key) else {
                return false;
            };
            // While filling the side panel, `documentElement.scrollHeight` tracks the panel's
            // viewport height; keep the saved inline height intact for when the view returns.
            if entry.placement == Placement::SidePanel {
                return false;
            }
            let Some(ready) = entry.ready_mut() else {
                return false;
            };
            if (ready.height - next_h).abs() <= 0.5 {
                return false;
            }
            ready.height = next_h;
            step_tab(&mut ready.tab, TabEvent::Resized(Instant::now()));
            size_hidden_view(host, key);
            touched_sessions.insert((key.server.clone(), key.session.clone()));
            true
        }
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_request(
    host: &mut dyn McpAppsHost,
    key: &ViewKey,
    token: &str,
    id: &RpcId,
    msg: &RpcMessage,
    time_zone: &str,
    dark: bool,
    locale: &'static str,
    srv: &Arc<McpAppHttpServer>,
    touched_sessions: &mut HashSet<(ServerKey, String)>,
    tx: &mut Tx,
) -> bool {
    let params = msg.params.as_ref();
    match msg.method.as_str() {
        "ui/initialize" => {
            let proto = params
                .and_then(|p| p.get("protocolVersion"))
                .and_then(Value::as_str)
                .unwrap_or(MCP_APP_PROTOCOL);
            let csp = host
                .mcp_apps_untracked()
                .entries
                .get(key)
                .and_then(McpAppEntry::ready)
                .map(|r| r.document.csp.to_json())
                .unwrap_or_else(|| json!({}));
            let version = host.app_version();
            let result = json!({
                "protocolVersion": proto,
                "hostInfo": { "name": "opencode", "version": version },
                "hostCapabilities": {
                    "openLinks": {},
                    "serverTools": {},
                    "serverResources": {},
                    "logging": {},
                    "message": {},
                    "updateModelContext": {},
                    "sandbox": { "csp": csp, "permissions": {} },
                },
                "hostContext": {
                    "theme": if dark { "dark" } else { "light" },
                    "locale": locale,
                    "timeZone": time_zone,
                    "displayMode": "inline",
                    "availableDisplayModes": ["inline"],
                    "containerDimensions": { "maxHeight": MCP_APP_MAX_HEIGHT as u32 },
                    "platform": "desktop",
                },
            });
            srv.push_rpc(token, &rpc_result(id, result));
            false
        }
        "ping" => {
            srv.push_rpc(token, &rpc_result(id, json!({})));
            false
        }
        "tools/call" => {
            dispatch_tool_call(host, key, token, id, params, srv);
            false
        }
        "resources/read" => {
            dispatch_resource_read(host, key, token, id, params, srv);
            false
        }
        "ui/open-link" => {
            let valid = params
                .and_then(|p| p.get("url"))
                .and_then(Value::as_str)
                .and_then(validate_external_link);
            let Some(url) = valid else {
                srv.push_rpc(token, &rpc_error(id, -32602, "Invalid URL"));
                return false;
            };
            host.open_external_url(tx, &url);
            srv.push_rpc(token, &rpc_result(id, json!({})));
            false
        }
        "ui/request-display-mode" => {
            srv.push_rpc(token, &rpc_result(id, json!({ "mode": "inline" })));
            false
        }
        "ui/update-model-context" => {
            handle_update_model_context(host, key, token, id, params, srv, touched_sessions)
        }
        "ui/message" => handle_user_message(host, key, token, id, params, srv, tx),
        _ => {
            srv.push_rpc(
                token,
                &rpc_error(id, -32601, format!("Method not found: {}", msg.method)),
            );
            false
        }
    }
}

fn handle_update_model_context(
    host: &mut dyn McpAppsHost,
    key: &ViewKey,
    token: &str,
    id: &RpcId,
    params: Option<&Value>,
    srv: &McpAppHttpServer,
    touched_sessions: &mut HashSet<(ServerKey, String)>,
) -> bool {
    let update = match decode_model_context_update(params) {
        Ok(update) => update,
        Err(reason) => {
            srv.push_rpc(token, &rpc_error(id, -32602, reason));
            return false;
        }
    };
    let changed = set_model_context(host, key, update);
    if changed {
        touched_sessions.insert((key.server.clone(), key.session.clone()));
    }
    srv.push_rpc(token, &rpc_result(id, json!({})));
    changed
}

fn handle_user_message(
    host: &mut dyn McpAppsHost,
    key: &ViewKey,
    token: &str,
    id: &RpcId,
    params: Option<&Value>,
    srv: &McpAppHttpServer,
    tx: &mut Tx,
) -> bool {
    let request = match decode_user_message_request(params) {
        Ok(request) => request,
        Err(reason) => {
            srv.push_rpc(token, &rpc_error(id, -32602, reason));
            return false;
        }
    };
    let message_text = request.render_text();
    match host.submit_mcp_app_message(&key.server, &key.session, &message_text, tx) {
        Ok(()) => {
            srv.push_rpc(token, &rpc_result(id, json!({})));
            true
        }
        Err(reason) => {
            srv.push_rpc(token, &rpc_error(id, -32000, reason));
            false
        }
    }
}

fn dispatch_tool_call(
    host: &dyn McpAppsHost,
    key: &ViewKey,
    token: &str,
    id: &RpcId,
    params: Option<&Value>,
    srv: &Arc<McpAppHttpServer>,
) {
    let Some(name) = params.and_then(|p| p.get("name")).and_then(Value::as_str) else {
        srv.push_rpc(
            token,
            &rpc_error(id, -32602, "tools/call needs a tool name"),
        );
        return;
    };
    let args = params
        .and_then(|p| p.get("arguments"))
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let Some((client, mcp_server, dir)) = rpc_target(host, key) else {
        srv.push_rpc(token, &rpc_error(id, -32000, "Server is not connected"));
        return;
    };
    let (srv_ref, tok, rid, sid, tool_name) = (
        Arc::clone(srv),
        token.to_owned(),
        id.clone(),
        key.session.clone(),
        name.to_owned(),
    );
    if let Err(err) = std::thread::Builder::new()
        .name("mcp-app-call".into())
        .spawn(move || {
            let reply = match opencode_kit::async_task::block_on_fast(client.mcp_app_call(
                &mcp_server,
                dir.as_deref(),
                &sid,
                &tool_name,
                args,
            )) {
                Ok(data) => rpc_result(&rid, data),
                Err(err) => rpc_error(&rid, -32000, err),
            };
            srv_ref.push_rpc(&tok, &reply);
        })
    {
        srv.push_rpc(
            token,
            &rpc_error(id, -32000, format!("Failed to spawn tool call: {err}")),
        );
    }
}

fn dispatch_resource_read(
    host: &dyn McpAppsHost,
    key: &ViewKey,
    token: &str,
    id: &RpcId,
    params: Option<&Value>,
    srv: &Arc<McpAppHttpServer>,
) {
    let Some(uri) = params.and_then(|p| p.get("uri")).and_then(Value::as_str) else {
        srv.push_rpc(token, &rpc_error(id, -32602, "resources/read needs a uri"));
        return;
    };
    let Some((client, mcp_server, dir)) = rpc_target(host, key) else {
        srv.push_rpc(token, &rpc_error(id, -32000, "Server is not connected"));
        return;
    };
    let (srv_ref, tok, rid, sid, res_uri) = (
        Arc::clone(srv),
        token.to_owned(),
        id.clone(),
        key.session.clone(),
        uri.to_owned(),
    );
    if let Err(err) = std::thread::Builder::new()
        .name("mcp-app-read".into())
        .spawn(move || {
            let reply = match opencode_kit::async_task::block_on_fast(client.mcp_app_resource(
                &mcp_server,
                dir.as_deref(),
                &sid,
                &res_uri,
            )) {
                Ok(data) => rpc_result(&rid, strip_resource_types(data)),
                Err(err) => rpc_error(&rid, -32000, err),
            };
            srv_ref.push_rpc(&tok, &reply);
        })
    {
        srv.push_rpc(
            token,
            &rpc_error(id, -32000, format!("Failed to spawn resource read: {err}")),
        );
    }
}

fn rpc_target(
    host: &dyn McpAppsHost,
    key: &ViewKey,
) -> Option<(opencode_kit::client::Server, String, Option<String>)> {
    let client = host.live_server_for_key(&key.server)?;
    let mcp_server = host
        .mcp_apps_untracked()
        .entries
        .get(key)?
        .call
        .server
        .clone();
    let dir = host.session_dir(&key.server, &key.session);
    Some((client, mcp_server, dir))
}
