//! Desktop `Qr` JS service binding delegating to `opencode_plugin_runtime::qr`.

use std::rc::Rc;

use super::{HostCtx, JsResult, Val};
use crate::plugin_host::vm::Vmx;

pub fn build(ctx: &mut HostCtx<'_>, _: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    opencode_plugin_runtime::qr::build(ctx, obj)
}
