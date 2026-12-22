//! Desktop `Qr` JS service binding delegating to `opencode_plugin_runtime::qr`.

use std::rc::Rc;

#[cfg(target_arch = "wasm32")]
use super::JsError;
#[cfg(not(target_arch = "wasm32"))]
use super::spec_half;
use super::{HostCtx, JsResult, Val};
use crate::plugin_host::vm::Vmx;

#[cfg(not(target_arch = "wasm32"))]
pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    opencode_plugin_runtime::qr::build(ctx, obj, spec_half(vmx.half.kind))
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn build(_ctx: &mut HostCtx<'_>, _vmx: &Rc<Vmx>, _obj: Val) -> JsResult<()> {
    Err(JsError::runtime("there is no service \"Qr\""))
}
