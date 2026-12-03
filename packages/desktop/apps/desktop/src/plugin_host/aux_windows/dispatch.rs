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

/// Explicit state machine tracking `@rune/ui` trampoline wrapping for a single VM.
#[derive(Default)]
enum WrapState {
    #[default]
    Unwrapped,
    /// Non-empty stack of active render targets; the top frame is the current target.
    Wrapped { frames: Vec<Option<AuxTarget>> },
}

enum WrapEvent {
    Enter(Option<AuxTarget>),
    Exit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UiPatch {
    None,
    Wrap,
    Unwrap,
}

struct WrapEffects {
    patch: UiPatch,
    window_id: Option<String>,
}

impl WrapState {
    fn active_target(&self) -> Option<&AuxTarget> {
        match self {
            Self::Unwrapped => None,
            Self::Wrapped { frames } => frames.iter().rev().find_map(Option::as_ref),
        }
    }

    fn step(&mut self, event: WrapEvent) -> WrapEffects {
        match (std::mem::take(self), event) {
            (Self::Unwrapped, WrapEvent::Enter(target)) => {
                let window_id = target.as_ref().map(|t| t.window_id.clone());
                *self = Self::Wrapped { frames: vec![target] };
                WrapEffects { patch: UiPatch::Wrap, window_id }
            }
            (Self::Wrapped { mut frames }, WrapEvent::Enter(target)) => {
                let window_id = target.as_ref().map(|t| t.window_id.clone());
                frames.push(target);
                *self = Self::Wrapped { frames };
                WrapEffects { patch: UiPatch::None, window_id }
            }
            (Self::Wrapped { mut frames }, WrapEvent::Exit) => {
                frames.pop();
                if frames.is_empty() {
                    *self = Self::Unwrapped;
                    WrapEffects { patch: UiPatch::Unwrap, window_id: Some(String::new()) }
                } else {
                    let window_id = frames
                        .iter()
                        .rev()
                        .find_map(Option::as_ref)
                        .map(|t| t.window_id.clone())
                        .unwrap_or_default();
                    *self = Self::Wrapped { frames };
                    WrapEffects { patch: UiPatch::None, window_id: Some(window_id) }
                }
            }
            (Self::Unwrapped, WrapEvent::Exit) => WrapEffects { patch: UiPatch::None, window_id: None },
        }
    }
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
    wrap: Rc<RefCell<WrapState>>,
    targets: Rc<RefCell<HashMap<String, AuxTarget>>>,
}

thread_local! {
    /// UI-thread queue of auxiliary-window JS callbacks waiting to execute on the parent `App`,
    /// keyed by `(plugin_id, window_id)` so cached `view.Memo`/`ui.each` callbacks survive reopen.
    static DISPATCH_QUEUE: RefCell<HashMap<WindowKey, Vec<DispatchedCall>>> = RefCell::new(HashMap::new());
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
/// wrap time) and every `renderRow` through the Rust state-guarded `wrapRow`. Skips non-node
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

fn collect_fn_entries(
    ctx: &mut HostCtx<'_>,
    obj: Val,
    skip: impl Fn(&str) -> bool,
) -> UiEntries {
    let mut raw = Vec::new();
    ctx.obj_for_each(obj, |name, v| {
        if ctx.is_fn(v) && !skip(name) {
            raw.push((name.to_owned(), v));
        }
    });
    let mut pinned = Vec::with_capacity(raw.len());
    for (name, v) in raw {
        if let Some(f) = JsFn::pin(ctx, v) {
            pinned.push((name, f));
        }
    }
    Rc::new(pinned)
}

fn apply_ui_entries(ctx: &mut HostCtx<'_>, ui: Val, entries: &[(String, JsFn)]) {
    for (name, f) in entries {
        let val = f.val(ctx);
        ctx.obj_set_str(ui, name, val);
    }
}

fn apply_effects(
    ctx: &mut HostCtx<'_>,
    ui: &JsObj,
    state: &JsObj,
    win_id_key: Key,
    orig: &UiEntries,
    wrapped: &UiEntries,
    effects: WrapEffects,
) {
    if let Some(win_id) = effects.window_id {
        let state_val = state.val(ctx);
        let win_val = ctx.new_str(&win_id);
        ctx.obj_set(state_val, win_id_key, win_val);
    }
    match effects.patch {
        UiPatch::None => {}
        UiPatch::Wrap => {
            let ui_val = ui.val(ctx);
            apply_ui_entries(ctx, ui_val, wrapped);
        }
        UiPatch::Unwrap => {
            let ui_val = ui.val(ctx);
            apply_ui_entries(ctx, ui_val, orig);
        }
    }
}

fn apply_cache_effects(ctx: &mut HostCtx<'_>, cache: &AuxUiWrapCache, effects: WrapEffects) {
    apply_effects(
        ctx,
        &cache.ui,
        &cache.state,
        cache.win_id_key,
        &cache.orig_entries,
        &cache.wrapped_entries,
        effects,
    );
}

struct WrapScope<'a, 'b> {
    ctx: &'a mut HostCtx<'b>,
    ui: &'a JsObj,
    state: &'a JsObj,
    win_id_key: Key,
    orig: &'a UiEntries,
    wrap: &'a RefCell<WrapState>,
}

impl Drop for WrapScope<'_, '_> {
    fn drop(&mut self) {
        let effects = self.wrap.borrow_mut().step(WrapEvent::Exit);
        apply_effects(
            self.ctx,
            self.ui,
            self.state,
            self.win_id_key,
            self.orig,
            self.orig,
            effects,
        );
    }
}

fn get_or_build_cache(ctx: &mut HostCtx<'_>) -> JsResult<Option<AuxUiWrapCache>> {
    if let Some(cached) = ctx.get_user_data::<AuxUiWrapCache>() {
        return Ok(Some(cached));
    }
    let Some(ui) = get_ui_module(ctx) else {
        return Ok(None);
    };
    let orig_entries = collect_fn_entries(ctx, ui, |name| matches!(name, "each" | "hex"));
    let ui_obj = JsObj::pin(ctx, ui)
        .ok_or_else(|| JsError::runtime("aux_windows: @rune/ui is not an object"))?;

    let state_val = ctx.new_object(1);
    let win_id_key = ctx.key("windowId");
    let empty_str = ctx.new_str("");
    ctx.obj_set(state_val, win_id_key, empty_str);
    let state_obj = JsObj::pin(ctx, state_val)
        .ok_or_else(|| JsError::runtime("aux_windows: failed to pin trampoline state"))?;

    let wrap: Rc<RefCell<WrapState>> = Rc::default();
    let targets: Rc<RefCell<HashMap<String, AuxTarget>>> = Rc::default();
    let wrapped_slot: Rc<RefCell<UiEntries>> = Rc::new(RefCell::new(Rc::new(Vec::new())));

    let d_wrap = wrap.clone();
    let d_targets = targets.clone();
    let dispatch = ctx.new_local_fn("aux_windows.dispatch", move |ctx, args| {
        let win_id = ctx.as_str(args.get(0));
        let Some(func) = JsFn::pin(ctx, args.get(1)) else {
            return Ok(Val::UNDEFINED);
        };
        let target = win_id
            .as_deref()
            .and_then(|id| d_targets.borrow().get(id).cloned())
            .or_else(|| d_wrap.borrow().active_target().cloned());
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
    let row_wrap = wrap.clone();
    let wrap_row = ctx.new_local_fn("aux_windows.wrapRow", move |ctx, args| {
        let Some(orig_row) = JsFn::pin(ctx, args.get(0)) else {
            return Err(ctx.type_error("renderRow must be a function"));
        };
        let captured_target = row_wrap.borrow().active_target().cloned();
        let ui = row_ui.clone();
        let state = row_state.clone();
        let orig = row_orig.clone();
        let wrapped = row_wrapped.borrow().clone();
        let wrap = row_wrap.clone();
        let wrapped_row = ctx.new_local_fn("aux_windows.renderRow", move |ctx, args| {
            let effects = wrap.borrow_mut().step(WrapEvent::Enter(captured_target.clone()));
            apply_effects(ctx, &ui, &state, win_id_key, &orig, &wrapped, effects);
            let scope = WrapScope { ctx, ui: &ui, state: &state, win_id_key, orig: &orig, wrap: &wrap };
            let call_args: Vec<Val> = (0..args.len()).map(|i| args.get(i)).collect();
            let orig_val = orig_row.val(scope.ctx);
            let result = scope.ctx.call_fn_val(orig_val, Val::UNDEFINED, &call_args);
            drop(scope);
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
    let wrapped_entries = collect_fn_entries(ctx, wrapped_tbl, |_| false);
    *wrapped_slot.borrow_mut() = wrapped_entries.clone();

    let cache = AuxUiWrapCache {
        ui: ui_obj,
        state: state_obj,
        win_id_key,
        orig_entries,
        wrapped_entries,
        wrap,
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
    let target = AuxTarget { plugin_id, window_id, vm_id, parent };
    let entered: Option<AuxUiWrapCache> = script
        .with_ctx(|ctx| -> JsResult<Option<AuxUiWrapCache>> {
            let Some(cache) = get_or_build_cache(ctx)? else {
                return Ok(None);
            };
            cache.targets.borrow_mut().insert(target.window_id.clone(), target.clone());
            let effects = cache.wrap.borrow_mut().step(WrapEvent::Enter(Some(target)));
            apply_cache_effects(ctx, &cache, effects);
            Ok(Some(cache))
        })
        .and_then(Result::ok)
        .flatten();

    struct Restore<'a> {
        script: &'a Script,
        cache: Option<AuxUiWrapCache>,
    }
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            if let Some(cache) = self.cache.take() {
                let effects = cache.wrap.borrow_mut().step(WrapEvent::Exit);
                let _ = self.script.with_ctx(|ctx| apply_cache_effects(ctx, &cache, effects));
            }
        }
    }
    let _guard = Restore { script, cache: entered };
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
            script.spawn_fn_with(&call.func, |ctx| call_args.iter().map(|v| v.val(ctx)).collect(), Some(&mut *tx))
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
