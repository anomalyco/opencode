//! Auxiliary-window Luau callback trampoline: routes UI event handlers (`onPress`, `onChange`,
//! `onHover`, `onMiddlePress`, `onSubmit`, `onScroll`, and virtualized `renderRow`) from a
//! floating auxiliary window back onto the owning parent window's `App` via `parent.update(...)`
//! + `cx::enter(parent_app)`, with zero overhead on main-window renders.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use mlua::{Function, Lua, MultiValue, Table, Value};
use rune::{AppHandle, Tx};

use crate::App;
use crate::plugin_host::{cx, requests};

struct DispatchedCall {
    plugin_id: Rc<str>,
    vm_id: u64,
    func: Function,
    args: Vec<Value>,
}

thread_local! {
    /// UI-thread queue of auxiliary-window Luau callbacks waiting to execute on the parent `App`.
    static DISPATCH_QUEUE: RefCell<HashMap<u64, Vec<DispatchedCall>>> = RefCell::new(HashMap::new());
}

/// Drops any queued callbacks for a closed or superseded auxiliary window generation.
pub(super) fn clear_dispatched(mailbox_key: u64) {
    DISPATCH_QUEUE.with(|q| {
        q.borrow_mut().remove(&mailbox_key);
    });
}

/// Luau helper that swaps `@rune/ui` constructors in-place during an auxiliary-window render
/// so every callback prop routes through `dispatch(mailbox_key, fn, ...)`, and restores the
/// raw C constructors immediately afterwards (zero overhead on main-window renders).
const WRAP_UI_LUA: &str = r#"
local ui, dispatch, mailbox_key = ...
local CB_KEYS = {
    onPress = true,
    onMiddlePress = true,
    onHover = true,
    onChange = true,
    onSubmit = true,
    onScroll = true,
}
local saved = {}
local wrap_props
local function enter_wrap()
    for k, orig in pairs(saved) do
        ui[k] = function(a, b, c)
            local na = if type(a) == "table" then wrap_props(a) else a
            local nb = if type(b) == "table" then wrap_props(b) else b
            local nc = if type(c) == "table" then wrap_props(c) else c
            if c ~= nil then
                return orig(na, nb, nc)
            elseif b ~= nil then
                return orig(na, nb)
            else
                return orig(na)
            end
        end
    end
end
local function leave_wrap()
    for k, orig in pairs(saved) do
        ui[k] = orig
    end
end
wrap_props = function(tbl)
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
                dispatch(mailbox_key, orig_cb, ...)
            end
        elseif k == "renderRow" and type(v) == "function" then
            local orig_row = v
            copy[k] = function(...)
                enter_wrap()
                local ok, res = pcall(orig_row, ...)
                leave_wrap()
                if not ok then
                    error(res, 0)
                end
                return res
            end
        else
            copy[k] = v
        end
    end
    return copy
end
for k, v in pairs(ui) do
    if type(v) == "function" then
        saved[k] = v
    end
end
enter_wrap()
return leave_wrap
"#;

/// Executes `f` while temporarily wrapping `@rune/ui` in `script` so all callback props built
/// during an auxiliary window render dispatch onto `parent_app` instead of the aux display shell.
pub(super) fn with_ui_trampoline<R>(
    script: &rune_luau::Script,
    plugin_id: Rc<str>,
    vm_id: u64,
    mailbox_key: u64,
    parent_app: Option<AppHandle<App>>,
    f: impl FnOnce() -> R,
) -> R {
    let Some(parent) = parent_app else {
        return f();
    };
    let restore: Option<Function> = script
        .with_lua(|lua: &Lua| -> mlua::Result<Option<Function>> {
            let reg: Table = lua.named_registry_value("_REGISTEREDMODULES")?;
            let Ok(ui) = reg.raw_get::<Table>("@rune/ui") else {
                return Ok(None);
            };
            let p_id = plugin_id.clone();
            let dispatch = lua.create_function(move |_, mut args: MultiValue| {
                let Some(Value::Integer(k)) = args.pop_front() else {
                    return Ok(());
                };
                let key = k as u64;
                let Some(Value::Function(func)) = args.pop_front() else {
                    return Ok(());
                };
                let rest: Vec<Value> = args.into_iter().collect();
                DISPATCH_QUEUE.with(|q| {
                    q.borrow_mut().entry(key).or_default().push(DispatchedCall {
                        plugin_id: p_id.clone(),
                        vm_id,
                        func,
                        args: rest,
                    });
                });
                let p = parent.clone();
                p.update(move |parent_app: &mut App, tx: &mut Tx| {
                    drain_dispatched(parent_app, key, tx);
                });
                Ok(())
            })?;
            let leave: Function = opencode_plugin_runtime::chunk::load(lua, WRAP_UI_LUA)
                .set_name("=aux_windows.trampoline")
                .call((ui, dispatch, mailbox_key as i64))?;
            Ok(Some(leave))
        })
        .and_then(Result::ok)
        .flatten();
    struct Restore<'a>(&'a rune_luau::Script, Option<Function>);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            if let Some(leave) = self.1.take() {
                let _ = self.0.with_lua(|_| leave.call::<()>(()));
            }
        }
    }
    let _guard = Restore(script, restore);
    f()
}

/// Executes queued auxiliary-window Luau callbacks against the owning parent `App`.
pub(super) fn drain_dispatched(app: &mut App, mailbox_key: u64, tx: &mut Tx) {
    let calls = DISPATCH_QUEUE.with(|q| q.borrow_mut().remove(&mailbox_key).unwrap_or_default());
    if calls.is_empty() {
        return;
    }
    let mut ran = false;
    for call in calls {
        // Verify the auxiliary window generation is still live and owned by this plugin + VM.
        let live_window = app
            .kernel
            .slots
            .get(&super::AUX_MANAGER)
            .entries
            .iter()
            .any(|((p, _), e)| {
                *p == call.plugin_id && e.vm_id == Some(call.vm_id) && e.phase.mailbox_key() == Some(mailbox_key) && e.phase.is_open()
            });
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
        let _ = cx::enter(app, || script.spawn_fn(&call.func, mv, None));
        ran = true;
    }
    if ran {
        requests::carry_out(app, tx);
        let _ = super::sync_renders(app, tx);
        crate::plugin_host::bump();
        tx.instant();
    }
}
