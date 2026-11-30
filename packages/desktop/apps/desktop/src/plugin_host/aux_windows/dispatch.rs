//! Auxiliary-window Luau callback trampoline: routes UI event handlers (`onPress`, `onChange`,
//! `onHover`, `onMiddlePress`, `onSubmit`, `onScroll`, `onKey`, `onSelect`, `onContextMenu`,
//! `onVisibleRows`, pointer/key surface handlers, and virtualized `renderRow`) from a floating
//! auxiliary window back onto the owning parent window's `App` via `parent.update(...)` +
//! `cx::enter(parent_app)`, with zero overhead on main-window renders.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use mlua::{Function, Lua, MultiValue, Table, Value};
use rune::{AppHandle, Tx};

use crate::App;
use crate::plugin_host::{cx, requests};

type WindowKey = (Rc<str>, String);
type UiEntries = Rc<Vec<(String, Value)>>;

struct DispatchedCall {
    plugin_id: Rc<str>,
    vm_id: u64,
    func: Function,
    args: Vec<Value>,
}

thread_local! {
    /// UI-thread queue of auxiliary-window Luau callbacks waiting to execute on the parent `App`,
    /// keyed by `(plugin_id, window_id)` so cached `view:Memo`/`ui.each` callbacks survive reopen.
    static DISPATCH_QUEUE: RefCell<HashMap<WindowKey, Vec<DispatchedCall>>> = RefCell::new(HashMap::new());
    /// Active `@rune/ui` wrap nesting depth per Luau VM id (no Lua refs stored across frames).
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

/// Luau helper that constructs wrapped `@rune/ui` constructors routing every callback prop
/// through `dispatch(fn, ...)` and every `renderRow` through the Rust depth-guarded `wrap_row`.
/// Skips non-node helpers (`each`, `hex`) and preserves 4+ positional arguments.
const WRAP_UI_LUA: &str = r##"
local ui, dispatch, wrap_row = ...
local SKIP_KEYS = {
    each = true,
    hex = true,
}
local CB_KEYS = {
    onPress = true,
    onMiddlePress = true,
    onHover = true,
    onChange = true,
    onSubmit = true,
    onScroll = true,
    onKey = true,
    onSelect = true,
    onContextMenu = true,
    onDragStart = true,
    onDragEnd = true,
    onDragOver = true,
    onDrop = true,
    onResize = true,
    onVisibleRows = true,
    onPointerDown = true,
    onPointerMove = true,
    onPointerUp = true,
    onKeyDown = true,
    onKeyUp = true,
}
local function wrap_props(tbl)
    local needs = false
    for k, v in pairs(tbl) do
        if (CB_KEYS[k] or k == "renderRow") and type(v) == "function" then
            needs = true
            break
        end
    end
    if not needs then
        return tbl
    end
    local copy = {}
    for k, v in pairs(tbl) do
        if CB_KEYS[k] and type(v) == "function" then
            local orig_cb = v
            copy[k] = function(...)
                dispatch(orig_cb, ...)
            end
        elseif k == "renderRow" and type(v) == "function" then
            copy[k] = wrap_row(v)
        else
            copy[k] = v
        end
    end
    return copy
end
local wrapped = {}
for k, orig in pairs(ui) do
    if type(orig) == "function" and not SKIP_KEYS[k] then
        wrapped[k] = function(...)
            local n = select("#", ...)
            if n == 0 then
                return orig()
            elseif n == 1 then
                local a = ...
                return orig(if type(a) == "table" then wrap_props(a) else a)
            elseif n == 2 then
                local a, b = ...
                return orig(
                    if type(a) == "table" then wrap_props(a) else a,
                    if type(b) == "table" then wrap_props(b) else b
                )
            elseif n == 3 then
                local a, b, c = ...
                return orig(
                    if type(a) == "table" then wrap_props(a) else a,
                    if type(b) == "table" then wrap_props(b) else b,
                    if type(c) == "table" then wrap_props(c) else c
                )
            elseif n == 4 then
                local a, b, c, d = ...
                return orig(
                    if type(a) == "table" then wrap_props(a) else a,
                    if type(b) == "table" then wrap_props(b) else b,
                    if type(c) == "table" then wrap_props(c) else c,
                    if type(d) == "table" then wrap_props(d) else d
                )
            else
                local args = table.pack(...)
                for i = 1, n do
                    if type(args[i]) == "table" then
                        args[i] = wrap_props(args[i])
                    end
                end
                return orig(table.unpack(args, 1, n))
            end
        end
    end
end
return wrapped
"##;

fn restore_ui_entries(ui: &Table, saved: &[(String, Value)]) {
    for (k, orig) in saved {
        drop(ui.raw_set(k.as_str(), orig.clone()));
    }
}

/// Executes `f` while temporarily wrapping `@rune/ui` in `script` so all callback props built
/// during an auxiliary window render dispatch onto `parent_app` instead of the aux display shell.
pub(super) fn with_ui_trampoline<R>(
    script: &rune_luau::Script,
    plugin_id: Rc<str>,
    window_id: String,
    vm_id: u64,
    parent_app: Option<AppHandle<App>>,
    f: impl FnOnce() -> R,
) -> R {
    let Some(parent) = parent_app else {
        return f();
    };
    let prev_depth = inc_depth(vm_id);
    let saved: Option<UiEntries> = if prev_depth == 0 {
        script
            .with_lua(|lua: &Lua| -> mlua::Result<Option<UiEntries>> {
                let reg: Table = lua.named_registry_value("_REGISTEREDMODULES")?;
                let Ok(ui) = reg.raw_get::<Table>("@rune/ui") else {
                    return Ok(None);
                };
                let mut orig_entries = Vec::new();
                for pair in ui.pairs::<String, Value>() {
                    let (k, v) = pair?;
                    if matches!(v, Value::Function(_)) && !matches!(k.as_str(), "each" | "hex") {
                        orig_entries.push((k, v));
                    }
                }
                let saved = Rc::new(orig_entries);
                let wrapped_entries: Rc<RefCell<Vec<(String, Value)>>> = Rc::new(RefCell::new(Vec::new()));

                let p_id = plugin_id.clone();
                let w_id = window_id.clone();
                let dispatch = lua.create_function(move |_, mut args: MultiValue| {
                    let Some(Value::Function(func)) = args.pop_front() else {
                        return Ok(());
                    };
                    let rest: Vec<Value> = args.into_iter().collect();
                    let queue_key = (p_id.clone(), w_id.clone());
                    DISPATCH_QUEUE.with(|q| {
                        q.borrow_mut().entry(queue_key).or_default().push(DispatchedCall {
                            plugin_id: p_id.clone(),
                            vm_id,
                            func,
                            args: rest,
                        });
                    });
                    let p = parent.clone();
                    let drain_p = p_id.to_string();
                    let drain_w = w_id.clone();
                    p.update(move |parent_app: &mut App, tx: &mut Tx| {
                        drain_dispatched(parent_app, &drain_p, &drain_w, tx);
                    });
                    Ok(())
                })?;

                let row_ui = ui.clone();
                let row_saved = saved.clone();
                let row_wrapped = wrapped_entries.clone();
                let wrap_row = lua.create_function(move |lua, orig_row: Function| {
                    let ui = row_ui.clone();
                    let saved = row_saved.clone();
                    let wrapped = row_wrapped.clone();
                    lua.create_function(move |_, args: MultiValue| {
                        struct RowGuard {
                            vm_id: u64,
                            ui: Table,
                            saved: UiEntries,
                        }
                        impl Drop for RowGuard {
                            fn drop(&mut self) {
                                if dec_depth(self.vm_id) == 0 {
                                    restore_ui_entries(&self.ui, &self.saved);
                                }
                            }
                        }
                        if inc_depth(vm_id) == 0 {
                            for (k, w) in wrapped.borrow().iter() {
                                drop(ui.raw_set(k.as_str(), w.clone()));
                            }
                        }
                        let _guard = RowGuard { vm_id, ui: ui.clone(), saved: saved.clone() };
                        orig_row.call::<MultiValue>(args)
                    })
                })?;

                let wrapped_tbl: Table = opencode_plugin_runtime::chunk::load(lua, WRAP_UI_LUA)
                    .set_name("=aux_windows.trampoline")
                    .call((ui.clone(), dispatch, wrap_row))?;
                let mut built = Vec::new();
                for pair in wrapped_tbl.pairs::<String, Value>() {
                    let (k, w) = pair?;
                    ui.raw_set(k.as_str(), w.clone())?;
                    built.push((k, w));
                }
                *wrapped_entries.borrow_mut() = built;
                Ok(Some(saved))
            })
            .and_then(Result::ok)
            .flatten()
    } else {
        None
    };

    struct Restore<'a> {
        script: &'a rune_luau::Script,
        vm_id: u64,
        saved: Option<UiEntries>,
    }
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            let next = dec_depth(self.vm_id);
            if next == 0
                && let Some(saved) = self.saved.take()
            {
                let _ = self.script.with_lua(|lua: &Lua| -> mlua::Result<()> {
                    let reg: Table = lua.named_registry_value("_REGISTEREDMODULES")?;
                    if let Ok(ui) = reg.raw_get::<Table>("@rune/ui") {
                        restore_ui_entries(&ui, &saved);
                    }
                    Ok(())
                });
            }
        }
    }
    let _guard = Restore { script, vm_id, saved };
    f()
}

/// Executes queued auxiliary-window Luau callbacks against the owning parent `App`.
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
        let mut mv = MultiValue::new();
        for v in call.args {
            mv.push_back(v);
        }
        drop(cx::enter(app, || script.spawn_fn(&call.func, mv, Some(&mut *tx))));
        ran = true;
    }
    if ran {
        requests::carry_out(app, tx);
        let _ = super::sync_renders(app, tx);
        crate::plugin_host::bump();
        tx.instant();
    }
}
