//! `Updater`: the app's own updates (`crate::updater`), as the Updater plugin draws them: where
//! they stand, a check, and the install.

use std::rc::Rc;

use super::{Completer, HostCtx, JsResult, Val, async_method, data_to_val, lazy_signals, method, with_app};
use crate::plugin_host::cx::{self, Dep};
use crate::plugin_host::vm::Vmx;

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    method(ctx, obj, "State", |ctx, _| {
        cx::read(Dep::Updater);
        with_app("Updater.State", |app| Ok(data_to_val(ctx, &crate::updater::state_data(app))))
    });
    async_method(ctx, obj, "CheckAsync", |_, _, done| check(done))?;
    async_method(ctx, obj, "InstallAsync", |_, _, done| install(done))?;
    lazy_signals(ctx, vmx, obj, "Updater", &["StateChanged"])
}

fn check(done: Completer) -> JsResult<()> {
    with_app("Updater.CheckAsync", |app| {
        crate::updater::check_async(app, done);
        Ok(())
    })
}

fn install(done: Completer) -> JsResult<()> {
    with_app("Updater.InstallAsync", |app| {
        crate::updater::install_async(app, done);
        Ok(())
    })
}
