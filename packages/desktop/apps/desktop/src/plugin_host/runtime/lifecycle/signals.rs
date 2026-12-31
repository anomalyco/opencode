//! Host-to-VM signal firing and per-VM event/process/watcher/WebSocket/media dispatch for
//! [`super::poll`], operating exclusively through [`PluginLifecycleHost`] /
//! [`PluginLifecycleVmHost`].

#![forbid(unsafe_code)]

use opencode_plugin_runtime::audio::CaptureLevel;
use opencode_plugin_runtime::json_to_val;
use rune::Tx;
use rune_psychoscript::bridge::{HostCtx, Key, Val};
use rune_psychoscript::{Data, JsVal};
use serde_json::Value;

#[cfg(not(target_arch = "wasm32"))]
use crate::App;
#[cfg(not(target_arch = "wasm32"))]
use crate::plugin_host::native::terminal_streams::StreamPayload;

use super::host::{
    EmbedMessage, PerfSpan, PluginLifecycleHost, PluginLifecycleVmHost, RoAction as R, ServerEvent,
    SpanRecorder, VmOptU64, VmQuery as VQ,
};

const KEY_EVENT_TYPE: Key = Key::new("type");
const KEY_EVENT_DATA: Key = Key::new("data");
#[cfg(not(target_arch = "wasm32"))]
const KEY_STREAM_COLS: Key = Key::new("cols");
#[cfg(not(target_arch = "wasm32"))]
const KEY_STREAM_ROWS: Key = Key::new("rows");
const KEY_EVENT_SERVER_ID: Key = Key::new("serverId");
const KEY_EVENT_SERVER: Key = Key::new("server");

/// Fires `signal` on plugin `i`'s running VM, letting `push` append JS arguments after `signal`.
fn fire_with_args(
    host: &dyn PluginLifecycleVmHost,
    i: usize,
    signal: JsVal,
    push: impl FnOnce(&mut HostCtx<'_>, &mut Vec<Val>),
) -> bool {
    let mut push = Some(push);
    host.spawn_plugin_signal(i, signal, &mut |ctx, vals| {
        if let Some(f) = push.take() {
            f(ctx, vals);
        }
    })
}

/// Fires `signal` of plugin `i`'s running VM with `args` (a list is spread).
fn fire_value(host: &dyn PluginLifecycleVmHost, i: usize, signal: JsVal, args: Data) -> bool {
    let items = match args {
        Data::List(items) => items,
        other => vec![other],
    };
    fire_with_args(host, i, signal, |ctx, vals| {
        vals.reserve(items.len());
        vals.extend(items.iter().map(|item| item.to_val(ctx)));
    })
}

/// Fires one drained terminal stream event: `Input`'s text, `Resized`'s `{ cols, rows }`,
/// `Exited`'s code (or undefined when it reported none), or `TitleChanged`'s title.
#[cfg(not(target_arch = "wasm32"))]
fn fire_stream(
    host: &dyn PluginLifecycleVmHost,
    i: usize,
    signal: JsVal,
    payload: StreamPayload,
) -> bool {
    match payload {
        StreamPayload::Input(text) => fire_with_args(host, i, signal, |ctx, vals| {
            vals.push(ctx.new_str(&text));
        }),
        StreamPayload::Resized { cols, rows } => fire_with_args(host, i, signal, |ctx, vals| {
            let size = ctx.new_object(2);
            ctx.obj_set(size, KEY_STREAM_COLS, Val::from(i64::from(cols)));
            ctx.obj_set(size, KEY_STREAM_ROWS, Val::from(i64::from(rows)));
            vals.push(size);
        }),
        StreamPayload::Exited { code } => fire_with_args(host, i, signal, |_ctx, vals| {
            vals.push(code.map_or(Val::UNDEFINED, |c| Val::from(i64::from(c))));
        }),
        StreamPayload::TitleChanged(title) => fire_with_args(host, i, signal, |ctx, vals| {
            vals.push(ctx.new_str(&title));
        }),
    }
}

/// Drains every plugin half's terminal streams on a poll tick. Streams carry no pending-work
/// flag of their own — the plugin dispatch runs only when something wakes it — so the terminal
/// poll, which ticks every frame the app draws, is where their events meet the plugin.
#[cfg(not(target_arch = "wasm32"))]
pub fn poll_streams(app: &mut App) -> bool {
    let mut ran = false;
    for i in 0..app.plugins.list.len() {
        let Some(vm) = app.plugins.list[i].script().and_then(|s| s.vm_id()) else {
            continue;
        };
        let (events, more) = app.drain_streams(i, vm);
        for (signal, payload) in events {
            ran |= fire_stream(app, i, signal, payload);
        }
        if more {
            app.run_ro(R::WakePlugin);
        }
    }
    ran
}

/// Fires plugin `i`'s host signal `name` with `payload`, if its running VM made it.
pub(super) fn fire_named(
    host: &dyn PluginLifecycleHost,
    i: usize,
    name: &str,
    payload: Data,
) -> bool {
    host.fire_named_engine(i, name, payload)
}

pub(super) fn fire_named_impl(
    host: &dyn PluginLifecycleVmHost,
    i: usize,
    name: &str,
    payload: Data,
) -> bool {
    let Some(vm) = host.vm_opt_u64(VmOptU64::ScriptVmId(i)) else {
        return false;
    };
    let Some(signal) = host.half_signal(i, vm, name) else {
        return false;
    };
    fire_value(host, i, signal, payload)
}

#[inline]
fn event_listener_matches(
    listener_vm: u64,
    prefix: &str,
    server: Option<&str>,
    vm: u64,
    srv: &str,
    ty: &str,
    active_srv: Option<&str>,
) -> bool {
    listener_vm == vm
        && ty.starts_with(prefix)
        && match server {
            Some("*") => true,
            Some(f) => f == srv,
            None => active_srv == Some(srv),
        }
}

/// Whether plugin `i`'s half has at least one `Server.OnEvent` listener on `vm` matching any
/// queued event in `events` (identical VM, prefix, wildcard, and server-scoping rules to
/// `dispatch_vm_work`).
pub(super) fn half_matches_any_event(
    host: &dyn PluginLifecycleVmHost,
    i: usize,
    vm: u64,
    events: &[ServerEvent],
    active_srv: Option<&str>,
) -> bool {
    if events.is_empty() {
        return false;
    }
    host.visit_half_event_listeners(i, &mut |listener_vm, prefix, server, _| {
        events
            .iter()
            .any(|(srv, ty, _)| event_listener_matches(listener_vm, prefix, server, vm, srv, ty, active_srv))
    })
}

fn build_event_val(hctx: &mut HostCtx<'_>, srv: &str, ty: &str, data: &Value) -> Val {
    let event = hctx.new_object(4);
    let ty_val = hctx.new_str(ty);
    hctx.obj_set(event, KEY_EVENT_TYPE, ty_val);
    if !data.is_null() {
        let data_val = json_to_val(hctx, data);
        hctx.obj_set(event, KEY_EVENT_DATA, data_val);
    }
    let srv_val = hctx.new_str(srv);
    hctx.obj_set(event, KEY_EVENT_SERVER_ID, srv_val);
    hctx.obj_set(event, KEY_EVENT_SERVER, srv_val);
    event
}

pub(super) struct VmDispatchCtx<'a> {
    pub(super) perf_spans: &'a SpanRecorder,
    pub(super) label: Option<&'static str>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) proc_limit: Option<usize>,
    pub(super) active_srv: Option<&'a str>,
    pub(super) events: &'a [ServerEvent],
    pub(super) video_changes: &'a [(String, u32)],
    pub(super) audio_levels: &'a [CaptureLevel],
    pub(super) embed_messages: &'a [EmbedMessage],
}

/// Drains process, watcher, WebSocket, SSE/catch-up, media, embed, and watched-signal work
/// into plugin `i`'s running VM `vm`.
pub(super) fn dispatch_vm_work(
    host: &mut dyn PluginLifecycleVmHost,
    i: usize,
    vm: u64,
    run_watches: bool,
    has_catch_up: bool,
    ctx: &VmDispatchCtx<'_>,
    tx: &mut Tx,
) -> bool {
    #[cfg(target_arch = "wasm32")]
    let _ = tx;
    let half_id = host.half_id(i).to_owned();
    ctx.perf_spans.record(PerfSpan::Events, ctx.label, || {
        let mut ran = false;
        #[cfg(not(target_arch = "wasm32"))]
        let proc_more = {
            let (proc_events, proc_more) = host.drain_procs(i, vm, ctx.proc_limit);
            for (signal, args) in proc_events {
                ran |= fire_value(host, i, signal, args);
            }
            proc_more
        };
        let (watch_events, watch_more) = host.drain_watchers(i, vm);
        for (signal, args) in watch_events {
            ran |= fire_value(host, i, signal, args);
        }
        let (ws_events, ws_more) = host.drain_websockets(i, vm);
        for (signal, payload) in ws_events {
            ran |= fire_with_args(host, i, signal, |hctx, vals| {
                vals.extend(payload.into_js_args(hctx));
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        let (stream_events, stream_more) = host.drain_streams(i, vm);
        #[cfg(not(target_arch = "wasm32"))]
        for (signal, payload) in stream_events {
            ran |= fire_stream(host, i, signal, payload);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if proc_more {
            tx.wake_after(std::time::Duration::ZERO);
        }
        if watch_more || ws_more {
            host.run_ro(R::WakePlugin);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if stream_more {
            host.run_ro(R::WakePlugin);
        }
        // Taken only when there is some: a write to the host rebuilds every region showing it.
        let caught = if has_catch_up { host.take_catch_up(&half_id) } else { Vec::new() };
        if host.vm_query(VQ::HasEventListeners(i)) && (!caught.is_empty() || !ctx.events.is_empty()) {
            let mut listeners: Vec<JsVal> = Vec::new();
            for (srv, ty, data) in caught.iter().chain(ctx.events) {
                listeners.clear();
                host.visit_half_event_listeners(i, &mut |listener_vm, prefix, server, sig| {
                    if event_listener_matches(listener_vm, prefix, server, vm, srv, ty, ctx.active_srv) {
                        listeners.push(sig.clone());
                    }
                    false
                });
                for signal in listeners.drain(..) {
                    ran |= fire_with_args(host, i, signal, |hctx, vals| {
                        vals.push(build_event_val(hctx, srv, ty, data));
                    });
                }
            }
        }
        for (_, _, data) in caught {
            host.run_ro(R::DropEventValue(data));
        }
        for (plugin_id, handle_id) in ctx.video_changes {
            if *plugin_id == half_id {
                ran |= fire_named(host.as_lifecycle(), i, "Video.Changed", Data::Integer(i64::from(*handle_id)));
            }
        }
        for lv in ctx.audio_levels {
            if lv.plugin == half_id && lv.vm == Some(vm) {
                ran |= fire_named(
                    host.as_lifecycle(),
                    i,
                    &format!("Audio.Capture.{}.Level", lv.capture_id),
                    Data::Number(lv.level),
                );
            }
        }
        for (plugin_id, msg_vm, embed_id, payload) in ctx.embed_messages {
            if plugin_id.as_ref() == half_id.as_str() && *msg_vm == Some(vm) {
                ran |= fire_named(
                    host.as_lifecycle(),
                    i,
                    "Embeds.Message",
                    Data::List(vec![Data::String(embed_id.clone()), payload.clone()]),
                );
            }
        }
        if run_watches || (ran && host.vm_query(VQ::HasSignalForVm(i, vm))) {
            ran |= host.fire_watched(i, vm);
        }
        ran
    })
}
