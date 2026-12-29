//! Desktop `I18n` service adapter over `opencode_plugin_runtime::i18n`.

use std::rc::Rc;

use super::{HostCtx, JsResult, Val, lazy_signals};
use crate::plugin_host::cx::{self, Dep};
use crate::plugin_host::plugin::Kind;
use crate::plugin_host::vm::Vmx;

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    opencode_plugin_runtime::i18n::build(
        ctx,
        obj,
        vmx.half.catalogs.clone(),
        vmx.half.kind == Kind::Window,
        || cx::read(Dep::Locale),
    )?;
    use opencode_plugin_runtime::bindings::services::i18n as binding;
    lazy_signals(ctx, vmx, obj, binding::SERVICE, binding::SIGNALS)
}

/// The interface language changed: every plugin of the window forgets the strings it
/// remembered, and its surfaces draw again.
pub fn locale_changed(app: &crate::App) {
    if let Some(eng) = crate::plugin_host::runtime::engine::ready(app) {
        for (_, p) in app.plugins.running() {
            if let Some(script) = p.script() { (eng.i18n_clear_vm)(script); }
        }
    }
    crate::plugin_host::bump_all_scopes();
}
