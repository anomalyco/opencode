//! `WebSocket.Connect`: service registration, close validation, and per-socket setup.

use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Val};
use rune_psychoscript::{JsError, JsFn, JsResult, JsVal};

#[cfg(not(target_arch = "wasm32"))]
use super::OutboundCmd;
use super::{Control, WebSockets, WsEntry, WsEvent, WsPhase};
use crate::bindings::{HostHandle, records::web_socket_handle as ws_keys, services::web_socket as binding};
use crate::js::{arg_opt_i64, arg_opt_str, arg_val, call_fn_val, method};

/// Bounded outbound frames per socket.
#[cfg(not(target_arch = "wasm32"))]
const MAX_OUTBOUND: usize = 256;

static NEXT_WS: AtomicU64 = AtomicU64::new(1);

/// Validates an RFC 6455 close code (1000 or 3000..=4999) and reason byte length (<= 123).
fn validate_close(code: Option<i64>, reason: Option<String>) -> JsResult<(u16, String)> {
    let code = match code {
        None => 1000u16,
        Some(n) if n == 1000 || (3000..=4999).contains(&n) => n as u16,
        Some(n) => {
            return Err(JsError::runtime(format!(
                "WebSocketHandle.Close invalid status code {n} (expected 1000 or 3000-4999)"
            )));
        }
    };
    let reason = reason.unwrap_or_default();
    if reason.len() > 123 {
        return Err(JsError::runtime(
            "WebSocketHandle.Close reason exceeds 123 bytes (RFC 6455)",
        ));
    }
    Ok((code, reason))
}

struct WebSocketHost<F> {
    sockets: Rc<WebSockets>,
    get_vm: F,
    script_signal: JsFn,
    get_waker: fn() -> Option<rune::Waker>,
}

impl<F: Fn() -> u64 + 'static> binding::Service for WebSocketHost<F> {
    fn connect(
        &self,
        ctx: &mut HostCtx<'_>,
        url: String,
        opts: Option<spec::WsConnectOptions>,
    ) -> JsResult<HostHandle<spec::WebSocketHandle>> {
        connect(
            ctx,
            &self.sockets,
            (self.get_vm)(),
            &self.script_signal,
            self.get_waker,
            url,
            opts.unwrap_or_default(),
        )
        .map(HostHandle::new)
    }
}

/// Populates the `WebSocket` service object (`Connect`) for the given plugin `half`.
pub fn build(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    half: spec::Half,
    sockets: Rc<WebSockets>,
    get_vm: impl Fn() -> u64 + 'static,
    script_signal: JsFn,
    get_waker: fn() -> Option<rune::Waker>,
) -> JsResult<()> {
    binding::register(ctx, obj, half, Rc::new(WebSocketHost { sockets, get_vm, script_signal, get_waker }))
}

fn connect(
    ctx: &mut HostCtx<'_>,
    sockets: &Rc<WebSockets>,
    vm: u64,
    script_signal: &JsFn,
    get_waker: fn() -> Option<rune::Waker>,
    url: String,
    opts: spec::WsConnectOptions,
) -> JsResult<Val> {
    let sig_fn = script_signal.val(ctx);
    let opened_val = call_fn_val(ctx, sig_fn, Val::UNDEFINED, &[])?;
    let message_val = call_fn_val(ctx, sig_fn, Val::UNDEFINED, &[])?;
    let closed_val = call_fn_val(ctx, sig_fn, Val::UNDEFINED, &[])?;
    let error_val = call_fn_val(ctx, sig_fn, Val::UNDEFINED, &[])?;
    let opened = JsVal::pin(ctx, opened_val)
        .ok_or_else(|| JsError::runtime("WebSocket.Connect: failed to pin Opened signal"))?;
    let message = JsVal::pin(ctx, message_val)
        .ok_or_else(|| JsError::runtime("WebSocket.Connect: failed to pin Message signal"))?;
    let closed = JsVal::pin(ctx, closed_val)
        .ok_or_else(|| JsError::runtime("WebSocket.Connect: failed to pin Closed signal"))?;
    let error = JsVal::pin(ctx, error_val)
        .ok_or_else(|| JsError::runtime("WebSocket.Connect: failed to pin Error signal"))?;

    let id = NEXT_WS.fetch_add(1, Ordering::Relaxed);
    let phase = Arc::new(Mutex::new(WsPhase::Connecting));
    let waker = get_waker();

    #[cfg(not(target_arch = "wasm32"))]
    let (tx, rx) = std::sync::mpsc::sync_channel::<OutboundCmd>(MAX_OUTBOUND);

    let control = Control {
        phase,
        #[cfg(not(target_arch = "wasm32"))]
        tx,
        #[cfg(not(target_arch = "wasm32"))]
        pending_close: Arc::new(Mutex::new(None)),
        inbox: sockets.inbox.clone(),
        id,
        waker,
    };

    let h = ctx.new_object(7);
    ctx.obj_set(h, ws_keys::KEY_OPENED, opened_val);
    ctx.obj_set(h, ws_keys::KEY_MESSAGE, message_val);
    ctx.obj_set(h, ws_keys::KEY_CLOSED, closed_val);
    ctx.obj_set(h, ws_keys::KEY_ERROR, error_val);

    let c = control.clone();
    method(ctx, h, ws_keys::KEY_SEND.as_str(), move |ctx, args| {
        let data = arg_val(args, 0);
        if let Some(bytes) = ctx.as_bytes(data) {
            #[cfg(not(target_arch = "wasm32"))]
            {
                return Ok(Val::bool(c.send(OutboundCmd::Binary(bytes.to_vec()))));
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = (&c, bytes);
                return Ok(Val::bool(false));
            }
        }
        if let Some(text) = ctx.as_str(data) {
            #[cfg(not(target_arch = "wasm32"))]
            {
                return Ok(Val::bool(c.send(OutboundCmd::Text(text))));
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = (&c, text);
                return Ok(Val::bool(false));
            }
        }
        Err(JsError::type_error("WebSocketHandle.Send expects a string or Uint8Array"))
    });

    let c = control.clone();
    method(ctx, h, ws_keys::KEY_CLOSE.as_str(), move |ctx, args| {
        let code = arg_opt_i64(args, 0)?;
        let reason = arg_opt_str(ctx, args, 1)?;
        let (code, reason) = validate_close(code, reason)?;
        c.close(code, reason);
        Ok(Val::UNDEFINED)
    });

    let c = control.clone();
    method(ctx, h, ws_keys::KEY_STATE.as_str(), move |ctx, _| Ok(ctx.new_str(c.state().as_str())));

    // Register entry BEFORE spawning the worker so no thread can ever outlive or leak on error.
    sockets.conns.borrow_mut().insert(
        id,
        WsEntry {
            vm,
            control: control.clone(),
            opened,
            message,
            closed,
            error,
        },
    );

    #[cfg(not(target_arch = "wasm32"))]
    {
        let worker = control.clone();
        let headers = opts.headers.unwrap_or_default();
        let protocols = opts.protocols.unwrap_or_default();
        let spawned = std::thread::Builder::new()
            .name(format!("plugin-ws-{id}"))
            .spawn(move || super::native::run(worker, url, headers, protocols, rx));
        if let Err(e) = spawned {
            control.apply_event(WsEvent::Failed(format!("failed to start WebSocket worker: {e}")));
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (url, opts);
        control.apply_event(WsEvent::Failed("WebSocket service is not available on wasm32".into()));
    }

    Ok(h)
}
