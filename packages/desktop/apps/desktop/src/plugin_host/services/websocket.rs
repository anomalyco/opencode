//! Desktop `WebSocket` service adapter over `opencode_plugin_runtime::websocket`.

use std::rc::Rc;

use mlua::{Lua, Table, Value};
use opencode_plugin_runtime::websocket::WsPayload;

use crate::plugin_host::cx;
use crate::plugin_host::plugin::Half;
use crate::plugin_host::vm::Vmx;

pub fn build(lua: &Lua, vmx: &Rc<Vmx>, t: &Table) -> mlua::Result<()> {
    let v_vm = vmx.clone();
    opencode_plugin_runtime::websocket::build(
        lua,
        t,
        vmx.half.sockets.clone(),
        move || v_vm.vm.get(),
        vmx.script_signal.clone(),
        || cx::with_app(|app| app.plugins.waker.clone()).flatten(),
    )
}

pub fn drain(half: &Half, vm: u64) -> (Vec<(Value, WsPayload)>, bool) {
    half.sockets.drain(vm)
}

pub fn reap(half: &Half, keep_vm: Option<u64>) {
    half.sockets.reap(keep_vm);
}
