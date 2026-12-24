//! Desktop `WebSocket` service adapter over `opencode_plugin_runtime::websocket`.

use std::rc::Rc;

use opencode_plugin_runtime::websocket::WsPayload;

use super::{HostCtx, JsResult, JsVal, Val, spec_half};
use crate::plugin_host::cx;
use crate::plugin_host::plugin::Half;
use crate::plugin_host::vm::Vmx;

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let v_vm = vmx.clone();
    opencode_plugin_runtime::websocket::build(
        ctx,
        obj,
        spec_half(vmx.half.kind),
        vmx.half.sockets.clone(),
        move || v_vm.vm.get(),
        vmx.script_signal.clone(),
        || cx::with_app(|app| app.plugins.waker.clone()).flatten(),
    )
}

pub fn drain(half: &Half, vm: u64) -> (Vec<(JsVal, WsPayload)>, bool) {
    half.sockets.drain(vm)
}

pub fn reap(half: &Half, keep_vm: Option<u64>) {
    half.sockets.reap(keep_vm);
}
