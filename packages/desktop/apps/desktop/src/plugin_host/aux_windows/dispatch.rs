//! Auxiliary-window JS callback trampoline: routes UI event handlers (`onPress`, `onChange`,
//! `onHover`, `onMiddlePress`, `onSubmit`, `onScroll`, `onKey`, `onSelect`, `onContextMenu`,
//! `onVisibleRows`, pointer/key surface handlers, and virtualized `renderRow`) from a floating
//! auxiliary window back onto the owning parent window's `App` via `parent.update(...)` +
//! `cx::enter(parent_app)`, with zero overhead on main-window renders.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use opencode_plugin_runtime::js::{HostCtx, JsError, JsFn, JsObj, JsResult, JsVal, Key, Val};
use rune::{AppHandle, Tx};
use rune_psychoscript::Script;

use crate::App;
use crate::plugin_host::{cx, requests};

type WindowKey = (Rc<str>, String);
type UiEntries = Rc<Vec<(String, JsFn)>>;

struct DispatchedCall {
    plugin_id: Rc<str>,
    vm_id: u64,
    func: JsFn,
    args: Vec<JsVal>,
}

#[derive(Clone)]
struct AuxTarget {
    plugin_id: Rc<str>,
    window_id: String,
    vm_id: u64,
    parent: AppHandle<App>,
}

/// Per-VM cached `@rune/ui` trampoline stored in `Session` user data so repeated auxiliary-window
/// renders allocate zero new JS wrappers, closures, or pins.
#[derive(Clone)]
struct AuxUiWrapCache {
    ui: JsObj,
    state: JsObj,
    win_id_key: Key,
    orig_entries: UiEntries,
    wrapped_entries: UiEntries,
    active_target: Rc<RefCell<Option<AuxTarget>>>,
    targets: Rc<RefCell<HashMap<String, AuxTarget>>>,
}

thread_local! {
    /// UI-thread queue of auxiliary-window JS callbacks waiting to execute on the parent `App`,
    /// keyed by `(plugin_id, window_id)` so cached `view.Memo`/`ui.each` callbacks survive reopen.
    static DISPATCH_QUEUE: RefCell<HashMap<WindowKey, Vec<DispatchedCall>>> = RefCell::new(HashMap::new());
    /// Active `@rune/ui` wrap nesting depth per VM id.
    static WRAP_DEPTH: RefCell<HashMap<u64, usize>> = RefCell::new(HashMap::new());
}

fn inc_depth(vm_id: u64) -> usize {
    WRAP_DEPTH.with(|m| {
        let mut map = m.borrow_mut();
        let entry = map.entry(vm_id).or_insert(0);
        let prev = *entry;
        *entry = prev + 1;
        prev
    })
}

fn dec_depth(vm_id: u64) -> usize {
    WRAP_DEPTH.with(|m| {
        let mut map = m.borrow_mut();
        let next = map.get_mut(&vm_id).map_or(0, |d| {
            *d = d.saturating_sub(1);
            *d
        });
        if next == 0 {
            map.remove(&vm_id);
        }
        next
    })
}

/// Drops any queued callbacks for a closed, reopened, or reaped auxiliary window.
pub(super) fn clear_dispatched(plugin_id: &str, window_id: &str) {
    let key = (Rc::<str>::from(plugin_id), window_id.to_owned());
    DISPATCH_QUEUE.with(|q| {
        q.borrow_mut().remove(&key);
    });
}

/// Psychoscript JS helper that constructs wrapped `@rune/ui` constructors once per VM, routing
/// every callback prop through `dispatch(winId, fn, ...args)` (capturing `state.windowId` at
/// wrap time) and every `renderRow` through the Rust depth-guarded `wrapRow`. Skips non-node
/// helpers (`each`, `hex`) and forwards any number of arguments via JS rest parameters.
const WRAP_UI_JS: &str = r#"
return (function(ui, dispatch, wrapRow, state) {
  const SKIP_KEYS = {
    each: true,
    hex: true,
  };
  const CB_KEYS = {
    onPress: true,
    onMiddlePress: true,
    onHover: true,
    onDrag: true,
    onLink: true,
    onChange: true,
    onSubmit: true,
    onScroll: true,
    onKey: true,
    onSelect: true,
    onContextMenu: true,
    onDragStart: true,
    onDragEnd: true,
    onDragOver: true,
    onDrop: true,
    onResize: true,
    onVisibleRows: true,
    onPointerDown: true,
    onPointerMove: true,
    onPointerUp: true,
    onKeyDown: true,
    onKeyUp: true,
  };
  function isPlainObj(v) {
    return v !== null && typeof v === "object" && !Array.isArray(v);
  }
  function wrapProps(tbl) {
    const keys = Object.keys(tbl);
    let needs = false;
    for (let i = 0; i < keys.length; i++) {
      const k = keys[i];
      if ((CB_KEYS[k] || k === "renderRow") && typeof tbl[k] === "function") {
        needs = true;
        break;
      }
    }
    if (!needs) {
      return tbl;
    }
    const winId = state.windowId;
    const copy = {};
    for (let i = 0; i < keys.length; i++) {
      const k = keys[i];
      const v = tbl[k];
      if (CB_KEYS[k] && typeof v === "function") {
        const origCb = v;
        copy[k] = function(...args) {
          return dispatch(winId, origCb, ...args);
        };
      } else if (k === "renderRow" && typeof v === "function") {
        copy[k] = wrapRow(v);
      } else {
        copy[k] = v;
      }
    }
    return copy;
  }
  const wrapped = {};
  const uiKeys = Object.keys(ui);
  for (let i = 0; i < uiKeys.length; i++) {
    const k = uiKeys[i];
    const orig = ui[k];
    if (typeof orig === "function" && !SKIP_KEYS[k]) {
      wrapped[k] = function(...args) {
        const n = args.length;
        if (n === 0) {
          return orig();
        }
        let changed = false;
        let out = null;
        for (let j = 0; j < n; j++) {
          const a = args[j];
          if (isPlainObj(a)) {
            const w = wrapProps(a);
            if (w !== a) {
              if (!changed) {
                out = args.slice();
                changed = true;
              }
              out[j] = w;
            }
          }
        }
        return changed ? orig(...out) : orig(...args);
      };
    }
  }
  return wrapped;
});
"#;

fn get_ui_module(ctx: &mut HostCtx<'_>) -> Option<Val> {
    let req = ctx.get_global("require")?;
    let name = ctx.new_str("@rune/ui");
    let ui = ctx.call_fn_val(req, Val::UNDEFINED, &[name]).ok()?;
    ctx.is_object(ui).then_some(ui)
}

fn apply_ui_entries(ctx: &mut HostCtx<'_>, ui: Val, entries: &[(String, JsFn)]) {
    for (name, f) in entries {
        let val = f.val(ctx);
        ctx.obj_set_str(ui, name, val);
    }
}

fn get_or_build_cache(ctx: &mut HostCtx<'_>, vm_id: u64) -> JsResult<Option<AuxUiWrapCache>> {
    if let Some(cached) = ctx.get_user_data::<AuxUiWrapCache>() {
        return Ok(Some(cached));
    }
    let Some(ui) = get_ui_module(ctx) else {
        return Ok(None);
    };
    let mut raw_orig = Vec::new();
    ctx.obj_for_each(ui, |name, v| {
        if ctx.is_fn(v) && !matches!(name, "each" | "hex") {
            raw_orig.push((name.to_owned(), v));
        }
    });
    let mut orig_list = Vec::with_capacity(raw_orig.len());
    for (name, v) in raw_orig {
        if let Some(pinned) = JsFn::pin(ctx, v) {
            orig_list.push((name, pinned));
        }
    }
    let orig_entries: UiEntries = Rc::new(orig_list);
    let ui_obj = JsObj::pin(ctx, ui)
        .ok_or_else(|| JsError::runtime("aux_windows: @rune/ui is not an object"))?;

    let state_val = ctx.new_object(1);
    let win_id_key = ctx.key("windowId");
    let empty_str = ctx.new_str("");
    ctx.obj_set(state_val, win_id_key, empty_str);
    let state_obj = JsObj::pin(ctx, state_val)
        .ok_or_else(|| JsError::runtime("aux_windows: failed to pin trampoline state"))?;

    let active_target: Rc<RefCell<Option<AuxTarget>>> = Rc::default();
    let targets: Rc<RefCell<HashMap<String, AuxTarget>>> = Rc::default();
    let wrapped_slot: Rc<RefCell<UiEntries>> = Rc::new(RefCell::new(Rc::new(Vec::new())));

    let d_active = active_target.clone();
    let d_targets = targets.clone();
    let dispatch = ctx.new_local_fn("aux_windows.dispatch", move |ctx, args| {
        let win_id = ctx.to_string_lossy(args.get(0));
        let Some(func) = JsFn::pin(ctx, args.get(1)) else {
            return Ok(Val::UNDEFINED);
        };
        let target = win_id
            .as_deref()
            .and_then(|id| d_targets.borrow().get(id).cloned())
            .or_else(|| d_active.borrow().clone());
        let Some(target) = target else {
            return Ok(Val::UNDEFINED);
        };
        let mut rest = Vec::with_capacity(args.len().saturating_sub(2));
        for i in 2..args.len() {
            if let Some(pinned) = JsVal::pin(ctx, args.get(i)) {
                rest.push(pinned);
            }
        }
        let queue_key = (target.plugin_id.clone(), target.window_id.clone());
        DISPATCH_QUEUE.with(|q| {
            q.borrow_mut().entry(queue_key).or_default().push(DispatchedCall {
                plugin_id: target.plugin_id.clone(),
                vm_id: target.vm_id,
                func,
                args: rest,
            });
        });
        let drain_p = target.plugin_id.to_string();
        let drain_w = target.window_id;
        target.parent.update(move |parent_app: &mut App, tx: &mut Tx| {
            drain_dispatched(parent_app, &drain_p, &drain_w, tx);
        });
        Ok(Val::UNDEFINED)
    });

    let row_ui = ui_obj.clone();
    let row_state = state_obj.clone();
    let row_orig = orig_entries.clone();
    let row_wrapped = wrapped_slot.clone();
    let row_active = active_target.clone();
    let wrap_row = ctx.new_local_fn("aux_windows.wrapRow", move |ctx, args| {
        let Some(orig_row) = JsFn::pin(ctx, args.get(0)) else {
            return Err(ctx.type_error("renderRow must be a function"));
        };
        let captured_target = row_active.borrow().clone();
        let ui = row_ui.clone();
        let state = row_state.clone();
        let orig = row_orig.clone();
        let wrapped = row_wrapped.borrow().clone();
        let active = row_active.clone();
        let wrapped_row = ctx.new_local_fn("aux_windows.renderRow", move |ctx, args| {
            struct RowGuard {
                vm_id: u64,
                active: Rc<RefCell<Option<AuxTarget>>>,
                prev_target: Option<AuxTarget>,
                armed: bool,
            }
            impl Drop for RowGuard {
                fn drop(&mut self) {
                    if self.armed {
                        *self.active.borrow_mut() = self.prev_target.take();
                        let _ = dec_depth(self.vm_id);
                    }
                }
            }
            let prev_target = std::mem::replace(&mut *active.borrow_mut(), captured_target.clone());
            let mut guard = RowGuard {
                vm_id,
                active: active.clone(),
                prev_target,
                armed: true,
            };
            let state_val = state.val(ctx);
            let prev_win = ctx
                .obj_get(state_val, win_id_key)
                .and_then(|v| ctx.to_string_lossy(v));
            if let Some(ref t) = captured_target {
                let w = ctx.new_str(&t.window_id);
                ctx.obj_set(state_val, win_id_key, w);
            }
            let ui_val = ui.val(ctx);
            if inc_depth(vm_id) == 0 {
                apply_ui_entries(ctx, ui_val, &wrapped);
            }
            let call_args: Vec<Val> = (0..args.len()).map(|i| args.get(i)).collect();
            let orig_val = orig_row.val(ctx);
            let result = ctx.call_fn_val(orig_val, Val::UNDEFINED, &call_args);
            guard.armed = false;
            *active.borrow_mut() = guard.prev_target.take();
            let state_val = state.val(ctx);
            let restored_win = ctx.new_str(prev_win.as_deref().unwrap_or(""));
            ctx.obj_set(state_val, win_id_key, restored_win);
            let ui_val = ui.val(ctx);
            if dec_depth(vm_id) == 0 {
                apply_ui_entries(ctx, ui_val, &orig);
            }
            result
        });
        Ok(wrapped_row)
    });

    let wrapped_tbl = opencode_plugin_runtime::chunk::eval_call(
        ctx,
        "=aux_windows.trampoline",
        WRAP_UI_JS,
        &[ui, dispatch, wrap_row, state_val],
    )?;
    let mut raw_wrapped = Vec::new();
    ctx.obj_for_each(wrapped_tbl, |name, v| {
        if ctx.is_fn(v) {
            raw_wrapped.push((name.to_owned(), v));
        }
    });
    let mut built = Vec::with_capacity(raw_wrapped.len());
    for (name, w) in raw_wrapped {
        if let Some(pinned) = JsFn::pin(ctx, w) {
            built.push((name, pinned));
        }
    }
    let wrapped_entries: UiEntries = Rc::new(built);
    *wrapped_slot.borrow_mut() = wrapped_entries.clone();

    let cache = AuxUiWrapCache {
        ui: ui_obj,
        state: state_obj,
        win_id_key,
        orig_entries,
        wrapped_entries,
        active_target,
        targets,
    };
    ctx.set_user_data(cache.clone());
    Ok(Some(cache))
}

/// Executes `f` while temporarily wrapping `@rune/ui` in `script` so all callback props built
/// during an auxiliary window render dispatch onto `parent_app` instead of the aux display shell.
pub(super) fn with_ui_trampoline<R>(
    script: &Script,
    plugin_id: Rc<str>,
    window_id: String,
    vm_id: u64,
    parent_app: Option<AppHandle<App>>,
    f: impl FnOnce() -> R,
) -> R {
    let Some(parent) = parent_app else {
        return f();
    };
    let target = AuxTarget {
        plugin_id,
        window_id: window_id.clone(),
        vm_id,
        parent,
    };
    let prev_depth = inc_depth(vm_id);
    let win_id = window_id.to_owned();
    let active_state: Option<(AuxUiWrapCache, Option<AuxTarget>, Option<String>)> = script
        .with_ctx(move |ctx: &mut HostCtx<'_>| -> JsResult<Option<(AuxUiWrapCache, Option<AuxTarget>, Option<String>)>> {
            let Some(cache) = get_or_build_cache(ctx, vm_id)? else {
                return Ok(None);
            };
            cache.targets.borrow_mut().insert(win_id.clone(), target.clone());
            let prev_target = cache.active_target.borrow_mut().replace(target);
            let state_val = cache.state.val(ctx);
            let prev_win = ctx
                .obj_get(state_val, cache.win_id_key)
                .and_then(|v| ctx.to_string_lossy(v));
            let win_val = ctx.new_str(&win_id);
            ctx.obj_set(state_val, cache.win_id_key, win_val);
            if prev_depth == 0 {
                let ui_val = cache.ui.val(ctx);
                apply_ui_entries(ctx, ui_val, &cache.wrapped_entries);
            }
            Ok(Some((cache, prev_target, prev_win)))
        })
        .and_then(Result::ok)
        .flatten();

    struct Restore<'a> {
        script: &'a Script,
        vm_id: u64,
        state: Option<(AuxUiWrapCache, Option<AuxTarget>, Option<String>)>,
    }
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            let next = dec_depth(self.vm_id);
            if let Some((cache, prev_target, prev_win)) = self.state.take() {
                *cache.active_target.borrow_mut() = prev_target;
                let _ = self.script.with_ctx(move |ctx: &mut HostCtx<'_>| {
                    let state_val = cache.state.val(ctx);
                    let restored_win = ctx.new_str(prev_win.as_deref().unwrap_or(""));
                    ctx.obj_set(state_val, cache.win_id_key, restored_win);
                    if next == 0 {
                        let ui_val = cache.ui.val(ctx);
                        apply_ui_entries(ctx, ui_val, &cache.orig_entries);
                    }
                });
            }
        }
    }
    let _guard = Restore { script, vm_id, state: active_state };
    f()
}

/// Executes queued auxiliary-window JS callbacks against the owning parent `App`.
pub(super) fn drain_dispatched(app: &mut App, plugin_id: &str, window_id: &str, tx: &mut Tx) {
    let key = (Rc::<str>::from(plugin_id), window_id.to_owned());
    let calls = DISPATCH_QUEUE.with(|q| q.borrow_mut().remove(&key).unwrap_or_default());
    if calls.is_empty() {
        return;
    }
    let mut ran = false;
    for call in calls {
        // Verify the auxiliary window is still open and owned by this plugin + VM.
        let live_window = app
            .kernel
            .slots
            .get(&super::AUX_MANAGER)
            .entries
            .get(&key)
            .is_some_and(|e| e.vm_id == Some(call.vm_id) && e.phase.is_open());
        if !live_window {
            continue;
        }
        let Some(i) = app.plugins.find(&call.plugin_id) else {
            continue;
        };
        let plugin = &app.plugins.list[i];
        let Some(script) = plugin.adopted_script() else {
            continue;
        };
        if script.vm_id() != Some(call.vm_id) {
            continue;
        }
        let call_args = call.args;
        drop(cx::enter(app, || {
            script.spawn_fn_with(&call.func, move |ctx| call_args.iter().map(|v| v.val(ctx)).collect(), Some(&mut *tx))
        }));
        ran = true;
    }
    if ran {
        requests::carry_out(app, tx);
        let _ = super::sync_renders(app, tx);
        crate::plugin_host::bump();
        tx.instant();
    }
}
