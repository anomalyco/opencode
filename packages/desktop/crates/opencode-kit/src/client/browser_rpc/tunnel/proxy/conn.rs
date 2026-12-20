//! The accept loop and one client connection's request loop (plain HTTP, `CONNECT` and WebSocket).

use std::io::{BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Arc;

use rune_core::time::Instant;

use super::guard::{AdmitError, ConnGuard};
use super::{HEADER_TIMEOUT, KEEP_ALIVE_IDLE_TIMEOUT, PROXY_REALM, ProxyCtx};
use crate::client::browser_rpc::framing::{
    HeadReadErr, ParsedHead, ProxyUrl, build_forwarded_head, parse_connect_authority,
    parse_content_length, parse_proxy_url, read_http_head, write_status,
};
use crate::client::browser_rpc::http::AbortHandle;
use crate::client::browser_rpc::types::TunnelTarget;
use super::super::diag::{ProxyMethod, ProxyRejectCause};
use super::super::pool::{ForwardOutcome, forward_http_pooled};
use super::super::pump::{
    ClientReadWait, WsHandshake, await_ws_upgrade, drain_remote_to_client,
    pump_bidirectional_stream,
};

pub(super) fn accept_loop(listener: TcpListener, ctx: Arc<ProxyCtx>) {
    for incoming in listener.incoming() {
        let Ok(mut stream) = incoming else { break };
        match ctx.track_unauth(&stream) {
            Ok(guard) => {
                let ctx = ctx.clone();
                std::thread::Builder::new()
                    .name("browser-tunnel-conn".into())
                    .spawn(move || handle_client(stream, ctx, guard))
                    .ok();
            }
            Err(err @ (AdmitError::AtCapacity | AdmitError::Suspended)) => {
                ctx.reject_admit(&mut stream, ProxyMethod::Unknown, err);
                stream.shutdown(Shutdown::Write).ok();
            }
            Err(AdmitError::Closed) => {
                stream.shutdown(Shutdown::Both).ok();
                break;
            }
        }
    }
}

fn validate_request_target(
    req: &ParsedHead,
    has_buffered: bool,
    is_connect: bool,
    is_ws: bool,
) -> Result<(u64, ProxyUrl, TunnelTarget), &'static str> {
    let upgrade_hdr = req.header("upgrade");
    if is_ws && (!req.method.eq_ignore_ascii_case("GET") || req.version != "HTTP/1.1") {
        return Err("400 Bad Request");
    }
    if !is_connect && upgrade_hdr.is_some() && !is_ws {
        return Err("400 Bad Request");
    }
    if req.has_header("transfer-encoding") {
        return Err("501 Not Implemented");
    }
    if req.has_header("expect") {
        return Err("417 Expectation Failed");
    }
    let content_length = parse_content_length(req, is_connect || is_ws)?;
    if (is_connect || is_ws) && has_buffered {
        return Err("400 Bad Request");
    }
    let parsed = if is_connect {
        parse_connect_authority(&req.target)
    } else {
        parse_proxy_url(&req.target).filter(|u| {
            if is_ws { matches!(u.scheme.as_str(), "http" | "ws") } else { u.scheme == "http" }
        })
    };
    let url = parsed.ok_or("400 Bad Request")?;
    let target = TunnelTarget::parse(&url.host, url.port).ok_or("400 Bad Request")?;
    Ok((content_length, url, target))
}

fn handle_client(stream: TcpStream, ctx: Arc<ProxyCtx>, mut guard: ConnGuard) {
    stream.set_nodelay(true).ok();
    let mut reader = BufReader::new(stream);
    let mut keep_alive_iter = 0u32;
    let mut http_abort: Option<AbortHandle> = None;

    loop {
        let timeout = if keep_alive_iter == 0 { HEADER_TIMEOUT } else { KEEP_ALIVE_IDLE_TIMEOUT };
        let head_deadline = Instant::now() + timeout;
        reader.get_ref().set_read_timeout(Some(timeout)).ok();
        let req = match read_http_head(&mut reader, head_deadline) {
            Ok(r) => r,
            Err(HeadReadErr::CleanEof) => return,
            Err(HeadReadErr::Status(status)) => {
                write_status(reader.get_mut(), status).ok();
                return;
            }
        };
        if !ctx.authorized(req.header("proxy-authorization")) {
            let resp = format!(
                "HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"{PROXY_REALM}\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            reader.get_mut().write_all(resp.as_bytes()).ok();
            return;
        }
        let is_connect = req.method.eq_ignore_ascii_case("CONNECT");
        let is_ws = !is_connect && req.header("upgrade").is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
        let method_tag = if is_connect {
            ProxyMethod::Connect
        } else if is_ws {
            ProxyMethod::WebSocket
        } else {
            ProxyMethod::Http
        };
        if !guard.authenticated && let Err(err) = guard.promote_authenticated() {
            ctx.reject_admit(reader.get_mut(), method_tag, err);
            return;
        } else if !ctx.admits() {
            ctx.emit_reject(503, method_tag, None, ProxyRejectCause::Suspended);
            write_status(reader.get_mut(), "503 Service Unavailable").ok();
            return;
        } else {
            guard.reset_aborts();
        }

        let (content_length, url, target) = match validate_request_target(&req, !reader.buffer().is_empty(), is_connect, is_ws) {
            Ok(v) => v,
            Err(status) => {
                write_status(reader.get_mut(), status).ok();
                return;
            }
        };

        let client_id = guard.client_id;
        let io_abort = if !is_connect && !is_ws {
            http_abort.get_or_insert_with(AbortHandle::new).clone()
        } else {
            http_abort.take().unwrap_or_else(AbortHandle::new)
        };
        if !guard.track_abort(&io_abort) {
            return;
        }

        if !is_connect && !is_ws {
            let prebuffered = reader.buffer().to_vec();
            let had_pipelined = prebuffered.len() as u64 > content_length;
            let mut client = reader.into_inner();
            match forward_http_pooled(
                &ctx, client_id, &req, &url, &target, content_length, &prebuffered, &mut client, &io_abort,
            ) {
                ForwardOutcome::Done { keep_client_alive }
                    if keep_client_alive && !had_pipelined && ctx.admits() =>
                {
                    keep_alive_iter = keep_alive_iter.saturating_add(1);
                    reader = BufReader::new(client);
                    continue;
                }
                ForwardOutcome::Done { .. } | ForwardOutcome::MidStreamClosed => {
                    client.shutdown(Shutdown::Both).ok();
                    return;
                }
                ForwardOutcome::BadGateway(msg) => {
                    ctx.reject_502(&mut client, ProxyMethod::Http, &target, &msg);
                    client.shutdown(Shutdown::Both).ok();
                    return;
                }
            }
        }

        let upstream = match ctx.transport.open_stream(&target, &io_abort) {
            Ok(s) => s,
            Err(msg) => {
                ctx.reject_502(reader.get_mut(), method_tag, &target, &msg);
                return;
            }
        };
        if !ctx.admits() {
            upstream.close_or_reset();
            return;
        }
        if is_connect {
            if reader.get_mut().write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").is_err() {
                upstream.close_or_reset();
                return;
            }
        } else {
            let head = build_forwarded_head(&req, &url, true, 0, false);
            if upstream.write_all(head.as_bytes(), &io_abort).is_err() {
                ctx.emit_reject(502, method_tag, Some(&target), ProxyRejectCause::UpstreamWriteFailed);
                write_status(reader.get_mut(), "502 Bad Gateway").ok();
                upstream.close_or_reset();
                return;
            }
        }

        let client_read = reader.into_inner();
        let Ok(mut client_write) = client_read.try_clone() else {
            upstream.close_or_reset();
            return;
        };
        let read_abort = AbortHandle::new();
        if !guard.track_abort(&read_abort) {
            upstream.close_or_reset();
            return;
        }
        if is_ws {
            match await_ws_upgrade(&upstream, &read_abort, &mut client_write) {
                WsHandshake::Upgraded => {}
                WsHandshake::RejectedNot101 => {
                    upstream.finish_write(&io_abort).ok();
                    drain_remote_to_client(&ctx, client_id, &upstream, &read_abort, &mut client_write);
                    client_read.shutdown(Shutdown::Both).ok();
                    upstream.close_or_reset();
                    return;
                }
                WsHandshake::Closed => {
                    client_read.shutdown(Shutdown::Both).ok();
                    upstream.close_or_reset();
                    return;
                }
            }
        }

        let Some(read_wait) = ClientReadWait::enter(&client_read, &io_abort, false) else {
            read_abort.abort();
            client_read.shutdown(Shutdown::Both).ok();
            upstream.close_or_reset();
            return;
        };
        let (ctx_down, up_down, abort_down) = (ctx.clone(), upstream.clone(), read_abort.clone());
        let down_thread = std::thread::Builder::new()
            .name("browser-tunnel-down".into())
            .spawn(move || drain_remote_to_client(&ctx_down, client_id, &up_down, &abort_down, &mut client_write))
            .ok();

        let clean_eof = pump_bidirectional_stream(&ctx, client_id, &upstream, &[], read_wait, &io_abort);
        if !clean_eof {
            read_abort.abort();
            client_read.shutdown(Shutdown::Both).ok();
            upstream.close_or_reset();
        }
        if let Some(t) = down_thread {
            t.join().ok();
        }
        if clean_eof {
            client_read.shutdown(Shutdown::Both).ok();
            upstream.close_or_reset();
        }
        break;
    }
}
