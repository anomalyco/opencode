//! Desktop `Secrets` service adapter over `opencode_plugin_runtime::secrets`
//! (OS-backed per-plugin keyring, strictly namespaced to `opencode.plugin.<id>/<key>`,
//! fail-closed; isolated in-memory store in headless runs).
//! Runs persistent OS keyring calls on a dedicated short-lived thread so a locked macOS/Linux
//! keychain prompt never stalls the shared 4-thread `plugin_host::tasks` worker pool.

#![forbid(unsafe_code)]

use std::rc::Rc;

#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_runtime::bindings::EncodeData;
use opencode_plugin_runtime::bindings::{TypedCompleter, services};
#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_runtime::secrets;
use opencode_plugin_runtime::secrets::SecretValue;

use super::{HostCtx, JsResult, Val, spec_half};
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
        match IN_FLIGHT_SECRET_OPS.compare_exchange_weak(
            cur,
            cur + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return Some(SecretOpGuard),
            Err(actual) => cur = actual,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run_secret_op<R: EncodeData + Send + 'static>(
    persistent: bool,
    done: TypedCompleter<R>,
    fallback: R,
    op: impl FnOnce() -> R + Send + 'static,
) {
    if !persistent {
        done.resolve(op());
        return;
    }
    let Some(guard) = try_acquire_secret_slot() else {
        done.resolve(fallback);
        return;
    };
    let slot = std::sync::Arc::new(std::sync::Mutex::new(Some(done)));
    let worker_slot = slot.clone();
    let spawned = std::thread::Builder::new().name("plugin-secret".into()).spawn(move || {
        let _guard = guard;
        let result = op();
        if let Some(done) =
            worker_slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
        {
            done.resolve(result);
        }
    });
    if spawned.is_err()
        && let Some(done) = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
    {
        done.resolve(fallback);
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct SecretsHost {
    plugin: String,
}

#[cfg(target_arch = "wasm32")]
struct SecretsHost;

#[cfg(not(target_arch = "wasm32"))]
impl services::secrets::Service for SecretsHost {
    fn available(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        Ok(secrets::available())
    }

    fn get_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        key: String,
        done: TypedCompleter<Option<String>>,
    ) -> JsResult<()> {
        let plugin = self.plugin.clone();
        let store = secrets::default_store();
        let persistent = store.is_persistent();
        run_secret_op(persistent, done, None, move || {
            secrets::get_in(&store, &plugin, &key).map(SecretValue::into_unprotected_string)
        });
        Ok(())
    }

    fn set_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        key: String,
        value: String,
        done: TypedCompleter<bool>,
    ) -> JsResult<()> {
        let value = SecretValue::new(value);
        let plugin = self.plugin.clone();
        let store = secrets::default_store();
        let persistent = store.is_persistent();
        run_secret_op(persistent, done, false, move || {
            secrets::set_in(&store, &plugin, &key, value.as_str())
        });
        Ok(())
    }

    fn delete_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        key: String,
        done: TypedCompleter<bool>,
    ) -> JsResult<()> {
        let plugin = self.plugin.clone();
        let store = secrets::default_store();
        let persistent = store.is_persistent();
        run_secret_op(persistent, done, false, move || {
            secrets::delete_in(&store, &plugin, &key)
        });
        Ok(())
    }
}

#[cfg(target_arch = "wasm32")]
impl services::secrets::Service for SecretsHost {
    #[inline]
    fn available(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        Ok(false)
    }

    #[inline]
    fn get_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        _key: String,
        done: TypedCompleter<Option<String>>,
    ) -> JsResult<()> {
        done.resolve(None);
        Ok(())
    }

    #[inline]
    fn set_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        _key: String,
        value: String,
        done: TypedCompleter<bool>,
    ) -> JsResult<()> {
        drop(SecretValue::new(value));
        done.resolve(false);
        Ok(())
    }

    #[inline]
    fn delete_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        _key: String,
        done: TypedCompleter<bool>,
    ) -> JsResult<()> {
        done.resolve(false);
        Ok(())
    }
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    #[cfg(not(target_arch = "wasm32"))]
    let host = SecretsHost {
        plugin: opencode_plugin_runtime::sources::secret_owner(
            &vmx.half.id,
            vmx.half.server.as_deref(),
        )
        .into_owned(),
    };
    #[cfg(target_arch = "wasm32")]
    let host = SecretsHost;
    services::secrets::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(host))
}
