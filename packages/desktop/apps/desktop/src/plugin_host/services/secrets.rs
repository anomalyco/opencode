//! Desktop `Secrets` service adapter over `opencode_plugin_runtime::secrets`
//! (OS-backed per-plugin keyring, strictly namespaced to `opencode.plugin.<id>`, fail-closed).
//! Runs OS keyring calls on a dedicated short-lived thread so a locked macOS/Linux keychain prompt
//! never stalls the shared 4-thread `plugin_host::tasks` worker pool.

#![forbid(unsafe_code)]

use std::rc::Rc;

use mlua::{Lua, Table};
use rune_luau::{Completer, Data, Host};

use super::{async_method, method};
use crate::plugin_host::plugin::Half;
use crate::plugin_host::vm::Vmx;

#[cfg(not(target_arch = "wasm32"))]
const MAX_IN_FLIGHT_SECRET_OPS: usize = 8;

#[cfg(not(target_arch = "wasm32"))]
static IN_FLIGHT_SECRET_OPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(not(target_arch = "wasm32"))]
struct SecretOpGuard;

#[cfg(not(target_arch = "wasm32"))]
impl Drop for SecretOpGuard {
    fn drop(&mut self) {
        IN_FLIGHT_SECRET_OPS.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn try_acquire_secret_slot() -> Option<SecretOpGuard> {
    use std::sync::atomic::Ordering;
    let mut cur = IN_FLIGHT_SECRET_OPS.load(Ordering::Acquire);
    loop {
        if cur >= MAX_IN_FLIGHT_SECRET_OPS {
            return None;
        }
        match IN_FLIGHT_SECRET_OPS.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return Some(SecretOpGuard),
            Err(actual) => cur = actual,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run_secret_op(done: Completer, fallback: Data, op: impl FnOnce() -> Data + Send + 'static) {
    let Some(guard) = try_acquire_secret_slot() else {
        done.complete(fallback);
        return;
    };
    let slot = std::sync::Arc::new(std::sync::Mutex::new(Some(done)));
    let worker_slot = slot.clone();
    let spawned = std::thread::Builder::new().name("plugin-secret".into()).spawn(move || {
        let _guard = guard;
        let result = op();
        if let Some(done) = worker_slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            done.complete(result);
        }
    });
    if spawned.is_err()
        && let Some(done) = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
    {
        done.complete(fallback);
    }
}

#[cfg(target_arch = "wasm32")]
fn run_secret_op(done: Completer, _fallback: Data, op: impl FnOnce() -> Data + Send + 'static) {
    done.complete(op());
}

pub fn build(lua: &Lua, vmx: &Rc<Vmx>, t: &Table) -> mlua::Result<()> {
    method(lua, t, "Available", |_, ()| Ok(opencode_plugin_runtime::secrets::available()))?;
    async_method(lua, vmx, t, "GetAsync", "Secrets.GetAsync")?;
    async_method(lua, vmx, t, "SetAsync", "Secrets.SetAsync")?;
    async_method(lua, vmx, t, "DeleteAsync", "Secrets.DeleteAsync")
}

pub fn asyncs(host: &Host<'_>, t: &Table, half: &Rc<Half>) -> mlua::Result<()> {
    let p_get = half.id.to_string();
    t.raw_set(
        "Secrets.GetAsync",
        host.async_function("Secrets:GetAsync", move |lua, a, done| {
            let (key,): (String,) = mlua::FromLuaMulti::from_lua_multi(a, lua)?;
            let plugin = p_get.clone();
            run_secret_op(done, Data::Nil, move || {
                opencode_plugin_runtime::secrets::get(&plugin, &key).map_or(Data::Nil, Data::String)
            });
            Ok(())
        })?,
    )?;
    let p_set = half.id.to_string();
    t.raw_set(
        "Secrets.SetAsync",
        host.async_function("Secrets:SetAsync", move |lua, a, done| {
            let (key, value): (String, String) = mlua::FromLuaMulti::from_lua_multi(a, lua)?;
            let plugin = p_set.clone();
            run_secret_op(done, Data::Bool(false), move || {
                Data::Bool(opencode_plugin_runtime::secrets::set(&plugin, &key, &value))
            });
            Ok(())
        })?,
    )?;
    let p_del = half.id.to_string();
    t.raw_set(
        "Secrets.DeleteAsync",
        host.async_function("Secrets:DeleteAsync", move |lua, a, done| {
            let (key,): (String,) = mlua::FromLuaMulti::from_lua_multi(a, lua)?;
            let plugin = p_del.clone();
            run_secret_op(done, Data::Bool(false), move || {
                Data::Bool(opencode_plugin_runtime::secrets::delete(&plugin, &key))
            });
            Ok(())
        })?,
    )
}
