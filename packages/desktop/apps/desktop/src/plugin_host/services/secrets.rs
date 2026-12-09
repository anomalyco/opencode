//! Desktop `Secrets` service adapter over `opencode_plugin_runtime::secrets`
//! (OS-backed per-plugin keyring, strictly namespaced to `opencode.plugin.<id>`, fail-closed).
//! Runs OS keyring calls on a dedicated short-lived thread so a locked macOS/Linux keychain prompt
//! never stalls the shared 4-thread `plugin_host::tasks` worker pool.

#![forbid(unsafe_code)]

use std::rc::Rc;

use opencode_plugin_runtime::bindings::{EncodeData, TypedCompleter, services::secrets as binding};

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
    done: TypedCompleter<R>,
    fallback: R,
    op: impl FnOnce() -> R + Send + 'static,
) {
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

#[cfg(target_arch = "wasm32")]
fn run_secret_op<R: EncodeData + Send + 'static>(
    done: TypedCompleter<R>,
    _fallback: R,
    op: impl FnOnce() -> R + Send + 'static,
) {
    done.resolve(op());
}

struct SecretsHost {
    plugin: String,
}

impl binding::Service for SecretsHost {
    fn available(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        Ok(opencode_plugin_runtime::secrets::available())
    }

    fn get_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        key: String,
        done: TypedCompleter<Option<String>>,
    ) -> JsResult<()> {
        let plugin = self.plugin.clone();
        run_secret_op(done, None, move || opencode_plugin_runtime::secrets::get(&plugin, &key));
        Ok(())
    }

    fn set_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        key: String,
        value: String,
        done: TypedCompleter<bool>,
    ) -> JsResult<()> {
        let plugin = self.plugin.clone();
        run_secret_op(done, false, move || {
            opencode_plugin_runtime::secrets::set(&plugin, &key, &value)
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
        run_secret_op(done, false, move || opencode_plugin_runtime::secrets::delete(&plugin, &key));
        Ok(())
    }
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(
        ctx,
        obj,
        spec_half(vmx.half.kind),
        Rc::new(SecretsHost { plugin: vmx.half.id.to_string() }),
    )
}
