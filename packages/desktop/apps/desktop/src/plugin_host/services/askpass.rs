//! Desktop `Askpass` service adapter over `opencode_plugin_runtime::askpass`.

use std::rc::Rc;

pub use opencode_plugin_runtime::askpass::{close, has_listeners};

use super::{Data, Held, HostCtx, JsResult, Val, make_signal, spec_half};
use crate::plugin_host::cx;
use crate::plugin_host::plugin::Half;
use crate::plugin_host::vm::Vmx;

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let v_vm = vmx.clone();
    let v_sig = vmx.clone();
    let v_held = vmx.clone();
    let v_close = vmx.clone();
    opencode_plugin_runtime::askpass::build(
        ctx,
        obj,
        spec_half(vmx.half.kind),
        opencode_plugin_runtime::askpass::Bindings {
            owner: vmx.half.token.clone(),
            get_vm: Box::new(move || v_vm.vm.get()),
            script_signal: vmx.script_signal.clone(),
            get_waker: || cx::with_app(|app| app.plugins.waker.clone()).flatten(),
            make_signal: Box::new(move |ctx, name| make_signal(ctx, &v_sig, name)),
            on_listen: Box::new(move |vm, id| {
                v_held.half.held.borrow_mut().push((vm, Held::Askpass(id)));
            }),
            on_close: Rc::new(move |vm, id| {
                let mut signals = v_close.half.signals.borrow_mut();
                let removed = signals.remove(&(vm, format!("Askpass.{id}.Prompted"))).is_some()
                    | signals.remove(&(vm, format!("Askpass.{id}.Cleared"))).is_some();
                drop(signals);
                if removed {
                    crate::plugin_host::bump_signal_epoch();
                }
                v_close
                    .half
                    .held
                    .borrow_mut()
                    .retain(|(v, h)| !(*v == vm && matches!(h, Held::Askpass(hid) if *hid == id)));
            }),
        },
    )
}

/// The prompts that came and went for the listeners of `half`'s VM `vm` since the last poll.
pub fn drain(half: &Rc<Half>, vm: u64) -> Vec<(String, Data)> {
    opencode_plugin_runtime::askpass::drain(&half.token, vm)
}
