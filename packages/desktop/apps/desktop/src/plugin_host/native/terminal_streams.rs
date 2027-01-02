//! `Terminal.OpenStream`: the plugin-owned terminal streams one half holds.
//!
//! A stream is a headless terminal worker whose screen `ui.terminalSurface` draws and whose
//! surface events — the encoded input and the grid resizes — arrive here. [`PluginStreams`] pins
//! the `Input`/`Resized` signals per stream, drains the events into the plugin's VM, and reaps
//! what the half's teardown leaves. The tab lives in a workspace keyed by the stream's namespaced
//! id and flagged `plugin_stream`, which keeps it out of the session listings, the strip and
//! persistence; LRU eviction never touches it either.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;

use opencode_plugin_runtime::bindings::{
    HostHandle, records::pty_session as session_keys, records::terminal_stream as stream_keys,
};
use opencode_plugin_runtime::js::{
    HostCtx, JsError, JsResult, Val, arg_opt_i64, arg_str, call_fn_val, method,
};
use opencode_plugin_spec as spec;
use rune::Tx;
use rune_psychoscript::JsVal;
use terminal::{StreamEvent, StreamHandle, spawn_stream_with_events};

use super::super::cx::{self, Dep};
use super::super::services::with_app;
use super::super::vm::Vmx;
use super::set_str_field;
use super::terminal::title_impl;
use crate::App;
use crate::plugin_host::runtime::plugin::Half;

/// Most streams one plugin half may hold open at once.
pub const MAX_PLUGIN_STREAMS_PER_HALF: usize = 16;

/// The id namespace plugin streams live in; a server terminal id never carries it.
pub const STREAM_ID_PREFIX: &str = "plugin";

static NEXT_STREAM: AtomicU64 = AtomicU64::new(1);

/// One open stream, as its owning half's [`PluginStreams`] holds it.
pub struct StreamEntry {
    /// `plugin:<plugin-id>:<n>` — the session handle's `Id`, the workspace's tab id, and what
    /// finds the stream's tab again (each stream owns its workspace).
    pub id: Rc<str>,
    /// The VM that opened the stream; its events fire only while that VM runs.
    pub vm: u64,
    /// The session the stream was opened for (`spec.session_id`, else the routed session at
    /// OpenStream time): when that session is removed for good, [`reap_for_sessions`] drops the
    /// stream and its tab with it. `OpenStream` refuses a stream without one, so it is always
    /// `Some` in practice.
    pub owner_sid: Option<String>,
    /// The worker's handle: `Feed` and `Exit` go through it.
    pub handle: StreamHandle,
    /// The surface's events, from the worker.
    pub events: mpsc::Receiver<StreamEvent>,
    /// The pinned `Input` and `Resized` signals of the stream object.
    pub input: JsVal,
    pub resized: JsVal,
    /// The pinned `Exited` and `TitleChanged` signals of the session handle.
    pub exited_pin: JsVal,
    pub title_pin: JsVal,
    /// The stream's event channel sender: `SetTitle` enqueues its `TitleChanged` here, on the
    /// same FIFO the drain reads the worker's events from.
    pub events_tx: mpsc::Sender<StreamEvent>,
    /// `Running` reads it; `Exit` sets it.
    pub exited: Cell<bool>,
    /// The stream's title until the tab lands, and the tab's title after.
    pub title: RefCell<String>,
}

/// What a drained surface event carries to the plugin.
pub enum StreamPayload {
    /// Terminal input the focused surface encoded, as a PTY would receive it.
    Input(String),
    /// The surface's grid resized.
    Resized { cols: u16, rows: u16 },
    /// The stream ended; the code it exited with, if any.
    Exited { code: Option<u32> },
    /// The stream's title changed.
    TitleChanged(String),
}

/// The streams one plugin half holds, keyed by namespaced id.
#[derive(Default)]
pub struct PluginStreams {
    map: RefCell<HashMap<String, Rc<StreamEntry>>>,
}

impl PluginStreams {
    /// The next stream id for plugin `plugin`, or `None` when the half holds the maximum.
    pub fn next_id(&self, plugin: &str) -> Option<String> {
        if self.map.borrow().len() >= MAX_PLUGIN_STREAMS_PER_HALF {
            return None;
        }
        Some(format!(
            "{STREAM_ID_PREFIX}:{plugin}:{}",
            NEXT_STREAM.fetch_add(1, Ordering::Relaxed)
        ))
    }

    pub fn insert(&self, entry: Rc<StreamEntry>) {
        self.map.borrow_mut().insert(entry.id.to_string(), entry);
    }

    /// The half's streams whose events reach `vm`'s listeners, drained up to a bounded count;
    /// `true` says events may remain, so the caller wakes the half again.
    pub fn drain(&self, vm: u64) -> (Vec<(JsVal, StreamPayload)>, bool) {
        const MAX_EVENTS: usize = 64;
        let (mut out, mut more) = (Vec::new(), false);
        let map = self.map.borrow();
        for entry in map.values() {
            if entry.vm != vm {
                continue;
            }
            loop {
                if out.len() >= MAX_EVENTS {
                    more = true;
                    break;
                }
                match entry.events.try_recv() {
                    Ok(StreamEvent::Input(bytes)) => out.push((
                        entry.input.clone(),
                        StreamPayload::Input(String::from_utf8_lossy(&bytes).into_owned()),
                    )),
                    Ok(StreamEvent::Resized { cols, rows }) => {
                        out.push((entry.resized.clone(), StreamPayload::Resized { cols, rows }));
                    }
                    Ok(StreamEvent::Exited { code }) => {
                        out.push((entry.exited_pin.clone(), StreamPayload::Exited { code }));
                    }
                    Ok(StreamEvent::TitleChanged { title }) => {
                        out.push((entry.title_pin.clone(), StreamPayload::TitleChanged(title)));
                    }
                    Err(_) => break,
                }
            }
            if more {
                break;
            }
        }
        (out, more)
    }

    /// Drops the streams that are not `keep_vm`'s and returns them, so the caller can remove
    /// their tabs.
    pub fn reap(&self, keep_vm: Option<u64>) -> Vec<Rc<StreamEntry>> {
        let mut map = self.map.borrow_mut();
        let gone: Vec<String> = map
            .iter()
            .filter(|(_, entry)| Some(entry.vm) != keep_vm)
            .map(|(key, _)| key.clone())
            .collect();
        gone.into_iter()
            .filter_map(|key| map.remove(&key))
            .collect()
    }

    /// Drops the streams opened for sessions in `gone` and returns them, so the caller can
    /// remove their tabs: a session removed for good takes the streams opened for it with it.
    pub fn reap_sessions(&self, gone: &[String]) -> Vec<Rc<StreamEntry>> {
        let mut map = self.map.borrow_mut();
        let hit: Vec<String> = map
            .iter()
            .filter(|(_, entry)| {
                entry
                    .owner_sid
                    .as_deref()
                    .is_some_and(|sid| gone.iter().any(|g| g == sid))
            })
            .map(|(key, _)| key.clone())
            .collect();
        hit.into_iter()
            .filter_map(|key| map.remove(&key))
            .collect()
    }
}

/// Drains `half`'s streams for `vm`, for the lifecycle's work dispatch.
pub fn drain(half: &Half, vm: u64) -> (Vec<(JsVal, StreamPayload)>, bool) {
    half.streams.drain(vm)
}

/// Drops `half`'s reaped streams and removes their tabs from the terminal pane. Called where a
/// half's surfaces are reaped (reload, stop, disable).
pub fn reap_plugin(app: &mut App, half: &Half, keep_vm: Option<u64>) {
    for entry in half.streams.reap(keep_vm) {
        crate::terminal::ops::remove_plugin_stream(app, &entry.id);
    }
}

/// Drops every half's streams opened for sessions in `gone` and removes their tabs from the
/// terminal pane, the way [`reap_plugin`] does for a half's teardown. Called where a session is
/// removed for good: the delete confirm, a remote `session.deleted`, a 404 lookup — all through
/// `App::prune_deleted_session_tabs`. Dropping the entry drops the event receiver and the pinned
/// signals; removing the workspace drops the worker with it. A surface still rendering the tab
/// degrades to its `Missing` state on the next frame, never panics.
pub fn reap_for_sessions(app: &mut App, gone: &[String]) {
    if gone.is_empty() {
        return;
    }
    for index in 0..app.plugins.list.len() {
        let half = app.plugins.list[index].half.clone();
        for entry in half.streams.reap_sessions(gone) {
            crate::terminal::ops::remove_plugin_stream(app, &entry.id);
        }
    }
}

/// `Terminal.OpenStream`: a terminal the plugin owns. The host draws its screen and encodes its
/// input; the plugin owns the bytes (`Feed`), the title and the end (`Exit`). No process runs
/// behind it, and the stream never joins a session's terminals: its tab lives in a workspace
/// keyed by its namespaced id and flagged `plugin_stream` (see [`StreamEntry`]), which keeps it
/// out of `Terminal.List`, the strip and persistence, and reaps it with the half.
pub(super) fn open_stream(
    vmx: &Rc<Vmx>,
    ctx: &mut HostCtx<'_>,
    spec: spec::TerminalStreamSpec,
) -> JsResult<HostHandle<spec::TerminalStream>> {
    use terminal::TerminalConfig;

    // The session the stream belongs to: the spec's, else the routed one. It rides into the
    // entry as `owner_sid`, so the session's removal reaps the stream with it.
    let (waker, title, owner_sid) = with_app("Terminal.OpenStream", |app| {
        let sid = spec
            .session_id
            .as_deref()
            .or_else(|| app.active_session_id())
            .ok_or_else(|| {
                JsError::runtime("Terminal.OpenStream needs a session: this window shows none")
            })?;
        let m = crate::terminal::split::ready_module(app).ok_or_else(|| {
            JsError::runtime("Terminal.OpenStream: the terminal engine is not ready")
        })?;
        Ok(((m.terminal_waker)(app), spec.title.clone(), sid.to_owned()))
    })?;

    let Some(id) = vmx.half.streams.next_id(&vmx.half.id) else {
        return Err(JsError::runtime(format!(
            "Terminal.OpenStream: at most {MAX_PLUGIN_STREAMS_PER_HALF} streams per plugin"
        )));
    };

    // The stream's signals, pinned so the drain can fire them into the opening VM.
    let sig_fn = vmx.script_signal.val(ctx);
    let input_val = call_fn_val(ctx, sig_fn, Val::UNDEFINED, &[])?;
    let resized_val = call_fn_val(ctx, sig_fn, Val::UNDEFINED, &[])?;
    let exited_val = call_fn_val(ctx, sig_fn, Val::UNDEFINED, &[])?;
    let title_val = call_fn_val(ctx, sig_fn, Val::UNDEFINED, &[])?;
    let input = JsVal::pin(ctx, input_val)
        .ok_or_else(|| JsError::runtime("Terminal.OpenStream: failed to pin the Input signal"))?;
    let resized = JsVal::pin(ctx, resized_val)
        .ok_or_else(|| JsError::runtime("Terminal.OpenStream: failed to pin the Resized signal"))?;
    let exited_pin = JsVal::pin(ctx, exited_val)
        .ok_or_else(|| JsError::runtime("Terminal.OpenStream: failed to pin the Exited signal"))?;
    let title_pin = JsVal::pin(ctx, title_val)
        .ok_or_else(|| JsError::runtime("Terminal.OpenStream: failed to pin the TitleChanged signal"))?;

    // The worker and its screen: spawned now, so `Feed` works before the tab lands.
    let (session, handle, events, events_tx) = spawn_stream_with_events(
        TerminalConfig {
            scrollback_lines: 2_000,
            ..TerminalConfig::default()
        },
        None,
        waker,
    )
    .map_err(JsError::runtime)?;

    let initial_title = title.unwrap_or_default();
    let entry = Rc::new(StreamEntry {
        id: id.as_str().into(),
        vm: vmx.vm.get(),
        owner_sid: Some(owner_sid),
        handle: handle.clone(),
        events,
        events_tx,
        input,
        resized,
        exited_pin,
        title_pin,
        exited: Cell::new(false),
        title: RefCell::new(initial_title.clone()),
    });
    vmx.half.streams.insert(Rc::clone(&entry));

    // `Session`: a `PtySession`-shaped handle over the stream — `Write` feeds output,
    // `Close` ends it, `Id` is the namespaced id `ui.terminalSurface` draws it under, and
    // `Exited`/`TitleChanged` are the contract's signals: the drain fires them from the
    // worker's events and the `SetTitle` enqueue.
    let session_obj = ctx.new_object(8);
    set_str_field(ctx, session_obj, "Id", &id);
    set_str_field(ctx, session_obj, "sessionId", &id);
    ctx.obj_set(session_obj, session_keys::KEY_EXITED, exited_val);
    ctx.obj_set(session_obj, session_keys::KEY_TITLE_CHANGED, title_val);

    let (s_title, e_title) = (id.clone(), Rc::clone(&entry));
    method(ctx, session_obj, "Title", move |ctx, _| {
        cx::read(Dep::Terminals(s_title.clone()));
        let title = with_app("PtySession.Title", |app| {
            Ok(title_impl(app, &s_title, &s_title))
        })?;
        let title = if title.is_empty() {
            e_title.title.borrow().clone()
        } else {
            title
        };
        Ok(ctx.new_str(&title))
    });

    let e_run = Rc::clone(&entry);
    method(ctx, session_obj, "Running", move |_, _| {
        Ok(Val::bool(!e_run.exited.get()))
    });

    let e_write = Rc::clone(&entry);
    method(ctx, session_obj, "Write", move |ctx, args| {
        let text = arg_str(ctx, args, 0)?;
        e_write.handle.feed(text.as_bytes());
        Ok(Val::UNDEFINED)
    });

    let e_close = Rc::clone(&entry);
    method(ctx, session_obj, "Close", move |_, _| {
        // The first end fires `Session.Exited` through the drain; a later one is a no-op, so a
        // plugin that closes after exiting does not fire the signal twice.
        if !e_close.exited.get() {
            e_close.handle.exit(None);
            e_close.exited.set(true);
        }
        Ok(Val::UNDEFINED)
    });

    // The stream object: the session handle, the methods, and the two signals.
    let obj = ctx.new_object(6);
    ctx.obj_set(obj, stream_keys::KEY_SESSION, session_obj);
    ctx.obj_set(obj, stream_keys::KEY_INPUT, input_val);
    ctx.obj_set(obj, stream_keys::KEY_RESIZED, resized_val);

    let e_feed = Rc::clone(&entry);
    method(
        ctx,
        obj,
        stream_keys::KEY_FEED.as_str(),
        move |ctx, args| {
            let data = arg_str(ctx, args, 0)?;
            e_feed.handle.feed(data.as_bytes());
            Ok(Val::UNDEFINED)
        },
    );

    let e_set = Rc::clone(&entry);
    method(
        ctx,
        obj,
        stream_keys::KEY_SET_TITLE.as_str(),
        move |ctx, args| {
            let title = arg_str(ctx, args, 0)?.to_owned();
            *e_set.title.borrow_mut() = title.clone();
            let s_id = e_set.id.to_string();
            with_app("TerminalStream.SetTitle", |app| {
                let title = title.clone();
                app.later(Box::new(move |s: &mut App, _: &mut Tx| {
                    let pane = s.kernel.slots.get_mut(&crate::terminal::TERMINAL);
                    for ws in pane.workspaces.values_mut() {
                        if let Some(tab) = ws.tabs.iter_mut().find(|t| t.id == s_id) {
                            tab.title = title;
                            break;
                        }
                    }
                }));
                Ok(())
            })?;
            // The drain fires `Session.TitleChanged` with the new title, on the same FIFO as the
            // worker's events: a title set before an exit fires before it.
            let _ = e_set.events_tx.send(StreamEvent::TitleChanged { title });
            Ok(Val::UNDEFINED)
        },
    );

    let e_exit = Rc::clone(&entry);
    method(ctx, obj, stream_keys::KEY_EXIT.as_str(), move |_, args| {
        // The first end fires `Session.Exited` through the drain; a later one is a no-op, so a
        // plugin that exits twice does not fire the signal twice.
        if !e_exit.exited.get() {
            let code = arg_opt_i64(args, 0)?;
            e_exit.handle.exit(code.and_then(|c| u32::try_from(c).ok()));
            e_exit.exited.set(true);
        }
        Ok(Val::UNDEFINED)
    });

    // The tab lands next frame; until then `Feed` already works and `SetTitle` waits in the
    // entry's title. The closure captures only `Send` pieces: the tab's namespaced id finds
    // its workspace again, so the entry needs no writeback.
    let (s_id, s_title) = (id, initial_title);
    with_app("Terminal.OpenStream", |app| {
        app.later(Box::new(move |s: &mut App, _: &mut Tx| {
            crate::terminal::split::insert_plugin_stream(s, session, handle, &s_id, &s_title);
        }));
        Ok(())
    })?;

    Ok(HostHandle::new(obj))
}
