//! Host wrapper around `rune-luau`'s built-in `ui.virtualList` adding `scrollToIndex?: integer`
//! (1-based, matching `renderRow` and `onVisibleRows`). Tracks the last scrolled index per
//! `(plugin, surface, listKey)` in a kernel-registered slot so unchanged re-renders trigger zero
//! extra scroll requests, and forwards a clean props table when `scrollToIndex` is present.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use mlua::{Function, Lua, Table, Value};
use opencode_kernel::Slot;
use rune::Tx;

use crate::App;
use crate::plugin_host::cx;
use crate::plugin_host::vm::Vmx;

const MAX_TRACKED_PER_PLUGIN: usize = 64;

#[derive(Default)]
pub struct VirtualListScroll {
    last: RefCell<HashMap<(String, String, String), usize>>,
}

/// Kernel-registered slot tracking the last applied `scrollToIndex` per plugin virtual list.
pub(crate) static VIRTUAL_LIST_SCROLL: Slot<VirtualListScroll> = Slot::new();

/// Clears tracked virtual-list scroll targets for `plugin` on stop or reload.
pub fn clear_plugin(app: &mut App, plugin: &str) {
    let mut map = app.kernel.slots.untracked(&VIRTUAL_LIST_SCROLL).last.borrow_mut();
    map.retain(|(p, _, _), _| p != plugin);
}

/// Wraps `@rune/ui`'s `virtualList` constructor to handle optional 1-based `scrollToIndex`.
pub fn wrap(lua: &Lua, vmx: &Rc<Vmx>) -> mlua::Result<()> {
    let mods: Table = lua.named_registry_value("_REGISTEREDMODULES")?;
    let ui: Table = mods.raw_get("@rune/ui")?;
    let orig: Function = ui.raw_get("virtualList")?;
    let plugin = vmx.half.id.clone();
    let wrapped = lua.create_function(move |lua, props: Value| {
        let Value::Table(t) = props else {
            return orig.call::<Value>(props);
        };
        let scroll_val: Value = t.raw_get("scrollToIndex")?;
        let surface = super::tooltip::current_surface();
        if scroll_val.is_nil() {
            if let Ok(key) = read_list_key(&t) {
                cx::with_app(|app| {
                    let mut map = app.kernel.slots.untracked(&VIRTUAL_LIST_SCROLL).last.borrow_mut();
                    map.remove(&(plugin.to_string(), surface.clone(), key));
                });
            }
            return orig.call::<Value>(Value::Table(t));
        }
        let raw_idx: i64 = match scroll_val {
            #[allow(clippy::useless_conversion)]
            Value::Integer(n) => i64::from(n),
            Value::Number(f) if f.is_finite() => f.trunc() as i64,
            _ => return Err(mlua::Error::runtime("ui.virtualList scrollToIndex must be a number")),
        };
        let count: usize = match t.raw_get::<Value>("count")? {
            #[allow(clippy::useless_conversion)]
            Value::Integer(n) => usize::try_from(i64::from(n).max(0)).unwrap_or(0),
            Value::Number(f) if f.is_finite() => f.max(0.0).min(usize::MAX as f64) as usize,
            _ => 0,
        };
        let list_key = read_list_key(&t)?;
        let entry_key = (plugin.to_string(), surface, list_key.clone());
        if raw_idx < 1 || count == 0 {
            cx::with_app(|app| {
                app.kernel.slots.untracked(&VIRTUAL_LIST_SCROLL).last.borrow_mut().remove(&entry_key);
            });
        } else {
            let idx = usize::try_from(raw_idx).unwrap_or(usize::MAX).min(count);
            let changed = cx::with_app(|app| {
                app.kernel.slots.untracked(&VIRTUAL_LIST_SCROLL).last.borrow().get(&entry_key).copied() != Some(idx)
            })
            .unwrap_or(false);
            if changed {
                let inline = matches!(t.raw_get::<Value>("scrollY")?, Value::Boolean(false));
                let row_key = match t.raw_get::<Value>("rowKey")? {
                    Value::Function(f) => match f.call::<Value>(idx)? {
                        Value::String(s) => s.to_str().map(|x| x.to_owned()).unwrap_or_else(|_| (idx - 1).to_string()),
                        _ => (idx - 1).to_string(),
                    },
                    _ => (idx - 1).to_string(),
                };
                cx::with_app(|app| {
                    let mut map = app.kernel.slots.untracked(&VIRTUAL_LIST_SCROLL).last.borrow_mut();
                    if !map.contains_key(&entry_key) {
                        let owned = map.keys().filter(|(p, _, _)| p == plugin.as_ref()).count();
                        if owned >= MAX_TRACKED_PER_PLUGIN
                            && let Some(drop_key) = map.keys().find(|(p, _, _)| p == plugin.as_ref()).cloned()
                        {
                            map.remove(&drop_key);
                        }
                    }
                    map.insert(entry_key, idx);
                    drop(map);
                    app.later(Box::new(move |_: &mut App, tx: &mut Tx| {
                        tx.instant();
                        if inline {
                            tx.scroll_into_view(format!("{list_key}/{row_key}"));
                        } else {
                            tx.scroll_into_view_in(list_key, row_key);
                        }
                    }));
                });
            }
        }
        let copy = lua.create_table()?;
        for pair in t.pairs::<Value, Value>() {
            let (k, v) = pair?;
            if let Value::String(ref s) = k
                && s.as_bytes() == b"scrollToIndex"
            {
                continue;
            }
            copy.raw_set(k, v)?;
        }
        orig.call::<Value>(Value::Table(copy))
    })?;
    ui.raw_set("virtualList", wrapped)
}

fn read_list_key(t: &Table) -> mlua::Result<String> {
    match t.raw_get::<Value>("key")? {
        Value::String(s) => Ok(s.to_str()?.to_owned()),
        Value::Integer(n) => Ok(n.to_string()),
        Value::Number(f) => Ok(format!("{f}")),
        _ => Ok("list".to_owned()),
    }
}
