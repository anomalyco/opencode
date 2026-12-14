//! Host-to-VM signal firing and per-VM event/process/watcher/WebSocket/media dispatch for
//! [`super::poll`].

use rune::Tx;
use rune_psychoscript::bridge::{HostCtx, Val};
use rune_psychoscript::{Data, JsVal, Script};

use super::super::{plugin, poll_state};
use crate::App;
use crate::plugin_host::{cx, services};
use crate::shell::perf::spans;

const KEY_EVENT_TYPE: services::Key = services::Key::new("type");
const KEY_EVENT_DATA: services::Key = services::Key::new("data");
const KEY_EVENT_SERVER_ID: services::Key = services::Key::new("serverId");

pub(super) fn fire_disposing(
    app: &App,
    half: &plugin::Half,
    script: &Script,
    reason: opencode_plugin_spec::DisposeReason,
) {
    let Some(vm) = script.vm_id() else { return };
    let Some(signal) = half.signal(vm, "ctx.Disposing") else {
        return;
    };
    let reason_str = reason.as_str();
    fire_signal_on(app, half, script, signal, |ctx, vals| {
        vals.push(ctx.new_str(reason_str));
    });
}

fn fire_signal_on(
    app: &App,
    half: &plugin::Half,
    script: &Script,
    signal: JsVal,
    push: impl FnOnce(&mut HostCtx<'_>, &mut Vec<Val>),
) -> bool {
    let Some(vm) = script.vm_id() else { return false };
    let Some(fire) = half.fire.borrow().get(&vm).cloned() else { return false };
    poll_state::mark_dirty(app);
    cx::enter(app, || {
        script
            .spawn_fn_with(
                &fire,
                move |ctx| {
                    let mut vals = vec![signal.val(ctx)];
                    push(ctx, &mut vals);
                    vals
                },
                None,
            )
            .is_ok()
    })
}

/// Fires `signal` on plugin `i`'s running VM, letting `push` append JS arguments after `signal`.
fn fire_with_args(
    app: &App,
    i: usize,
    signal: JsVal,
    push: impl FnOnce(&mut HostCtx<'_>, &mut Vec<Val>),
) -> bool {
    let p = &app.plugins.list[i];
    p.script()
        .is_some_and(|script| fire_signal_on(app, &p.half, script, signal, push))
}

/// Fires `signal` of plugin `i`'s running VM with `args` (a list is spread).
fn fire_value(app: &App, i: usize, signal: JsVal, args: Data) -> bool {
    let items = match args {
        Data::List(items) => items,
        other => vec![other],
    };
    fire_with_args(app, i, signal, |ctx, vals| {
        vals.reserve(items.len());
        vals.extend(items.iter().map(|item| item.to_val(ctx)));
    })
}

/// Fires plugin `i`'s host signal `name` with `payload`, if its running VM made it.
pub fn fire_named(app: &App, i: usize, name: &str, payload: Data) -> bool {
    let p = &app.plugins.list[i];
    let Some(vm) = p.script().and_then(Script::vm_id) else { return false };
    let Some(signal) = p.half.signal(vm, name) else {
        return false;
    };
    fire_value(app, i, signal, payload)
}

#[inline]
fn event_listener_matches(
    (listener_vm, prefix, server, _): &(u64, String, Option<String>, JsVal),
    vm: u64,
    srv: &str,
    ty: &str,
    active_srv: Option<&str>,
) -> bool {
    *listener_vm == vm
        && ty.starts_with(prefix.as_str())
        && match server.as_deref() {
            Some("*") => true,
            Some(f) => f == srv,
            None => active_srv == Some(srv),
        }
}

/// Whether `half` has at least one `Server.OnEvent` listener on `vm` matching any queued event
/// in `events` (identical VM, prefix, wildcard, and server-scoping rules to `dispatch_vm_work`).
pub(super) fn half_matches_any_event(
    half: &plugin::Half,
    vm: u64,
    events: &[(String, String, std::sync::Arc<serde_json::Value>)],
    active_srv: Option<&str>,
) -> bool {
    if events.is_empty() {
        return false;
    }
    let listeners = half.events.borrow();
    if listeners.is_empty() {
        return false;
    }
    events.iter().any(|(srv, ty, _)| {
        listeners.iter().any(|entry| event_listener_matches(entry, vm, srv, ty, active_srv))
    })
}

fn build_event_val(hctx: &mut HostCtx<'_>, srv: &str, ty: &str, data: &serde_json::Value) -> Val {
    let event = hctx.new_object(3);
    let ty_val = hctx.new_str(ty);
    hctx.obj_set(event, KEY_EVENT_TYPE, ty_val);
    if !data.is_null() {
        let data_val = services::json_to_val(hctx, data);
        hctx.obj_set(event, KEY_EVENT_DATA, data_val);
    }
    let srv_val = hctx.new_str(srv);
    hctx.obj_set(event, KEY_EVENT_SERVER_ID, srv_val);
    event
}

pub(super) struct VmDispatchCtx<'a> {
    pub(super) perf_spans: Option<&'a spans::HostSpanHandle>,
    pub(super) label: Option<&'static str>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) proc_limit: Option<usize>,
    pub(super) active_srv: Option<&'a str>,
    pub(super) events: &'a [(String, String, std::sync::Arc<serde_json::Value>)],
    pub(super) video_changes: &'a [(String, u32)],
    pub(super) audio_levels: &'a [opencode_plugin_runtime::audio::CaptureLevel],
    pub(super) embed_messages: &'a [(std::rc::Rc<str>, Option<u64>, String, Data)],
}

/// Drains process, watcher, WebSocket, SSE/catch-up, media, embed, and watched-signal work
/// into plugin `i`'s running VM `vm`.
pub(super) fn dispatch_vm_work(
    app: &mut App,
    i: usize,
    vm: u64,
    run_watches: bool,
    has_catch_up: bool,
    ctx: &VmDispatchCtx<'_>,
    tx: &mut Tx,
) -> bool {
    #[cfg(target_arch = "wasm32")]
    let _ = tx;
    let half = app.plugins.list[i].half.clone();
    spans::record_opt(ctx.perf_spans, spans::POLL_PLUGINS_EVENTS, ctx.label, || {
        let mut ran = false;
        #[cfg(not(target_arch = "wasm32"))]
        let proc_more = {
            let (proc_events, proc_more) = services::process::drain_bounded(&half, vm, ctx.proc_limit);
            for (signal, args) in proc_events {
                ran |= fire_value(app, i, signal, args);
            }
            proc_more
        };
        let (watch_events, watch_more) = services::workspace::drain(&half, vm);
        for (signal, args) in watch_events {
            ran |= fire_value(app, i, signal, args);
        }
        let (ws_events, ws_more) = services::websocket::drain(&half, vm);
        for (signal, payload) in ws_events {
            ran |= fire_with_args(app, i, signal, |hctx, vals| {
                vals.extend(payload.into_js_args(hctx));
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        if proc_more {
            tx.wake_after(std::time::Duration::ZERO);
        }
        if (watch_more || ws_more)
            && let Some(w) = &app.plugins.waker
        {
            w();
        }
        // Taken only when there is some: a write to the host rebuilds every region showing it.
        let caught = if has_catch_up {
            app.plugins.dormant.catch_up.remove(&*half.id).unwrap_or_default()
        } else {
            Vec::new()
        };
        if !half.events.borrow().is_empty() && (!caught.is_empty() || !ctx.events.is_empty()) {
            let mut listeners: Vec<JsVal> = Vec::new();
            for (srv, ty, data) in caught.iter().chain(ctx.events) {
                listeners.clear();
                {
                    let registered = half.events.borrow();
                    for entry in registered.iter() {
                        if event_listener_matches(entry, vm, srv, ty, ctx.active_srv) {
                            listeners.push(entry.3.clone());
                        }
                    }
                }
                if listeners.is_empty() {
                    continue;
                }
                if listeners.len() == 1 {
                    if let Some(signal) = listeners.pop() {
                        ran |= fire_with_args(app, i, signal, |hctx, vals| {
                            vals.push(build_event_val(hctx, srv, ty, data));
                        });
                    }
                    continue;
                }
                // All matching listeners live in the same VM and read `event` without mutating it,
                // so marshal the JSON payload once and share the pinned JS event object.
                let shared_event = rune::Tracked::untracked(&app.plugins).list[i]
                    .script()
                    .filter(|script| script.vm_id() == Some(vm))
                    .and_then(|script| {
                        script.with_ctx(|hctx| JsVal::pin(hctx, build_event_val(hctx, srv, ty, data)))?
                    });
                for signal in listeners.drain(..) {
                    if app.plugins.list[i].script().and_then(Script::vm_id) != Some(vm) {
                        break;
                    }
                    if let Some(event_val) = shared_event.as_ref() {
                        ran |= fire_with_args(app, i, signal, |hctx, vals| {
                            vals.push(event_val.val(hctx));
                        });
                    } else {
                        ran |= fire_with_args(app, i, signal, |hctx, vals| {
                            vals.push(build_event_val(hctx, srv, ty, data));
                        });
                    }
                }
            }
        }
        for (_, _, data) in caught {
            crate::plugin_host::drop_arc_value_off_ui(data);
        }
        for (plugin_id, handle_id) in ctx.video_changes {
            if *plugin_id == *half.id {
                ran |= fire_named(app, i, "Video.Changed", Data::Integer(i64::from(*handle_id)));
            }
        }
        for lv in ctx.audio_levels {
            if lv.plugin == *half.id && lv.vm == Some(vm) {
                ran |= fire_named(
                    app,
                    i,
                    &format!("Audio.Capture.{}.Level", lv.capture_id),
                    Data::Number(lv.level),
                );
            }
        }
        for (plugin_id, msg_vm, embed_id, payload) in ctx.embed_messages {
            if *plugin_id == half.id && *msg_vm == Some(vm) {
                ran |= fire_named(
                    app,
                    i,
                    "Embeds.Message",
                    Data::List(vec![Data::String(embed_id.clone()), payload.clone()]),
                );
            }
        }
        if run_watches || (ran && half.signals.borrow().contains_key(&vm)) {
            ran |= services::fire_watched(app, i, vm);
        }
        ran
    })
}