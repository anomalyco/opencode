//! Desktop `Power` JS service binding delegating to `opencode_plugin_runtime::power`.

use std::rc::Rc;

pub use opencode_plugin_runtime::power::release;

use super::{Held, HostCtx, JsResult, Val};
use crate::plugin_host::vm::Vmx;

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let acquire_v = vmx.clone();
    let release_half = Rc::downgrade(&vmx.half);
    opencode_plugin_runtime::power::build(
        ctx,
        obj,
        super::spec_half(vmx.half.kind),
        move |id| acquire_v.half.held.borrow_mut().push((acquire_v.vm.get(), Held::Power(id))),
        move |id| {
            if let Some(h) = release_half.upgrade() {
                h.held.borrow_mut().retain(|(_, held)| *held != Held::Power(id));
            }
        },
    )
}
