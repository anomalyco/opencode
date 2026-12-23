//! `Updater`: the app's own updates (`crate::updater`), as the Updater plugin draws them: where
//! they stand, a check, and the install.

use std::rc::Rc;

use opencode_plugin_runtime::bindings::{Encoded, TypedCompleter, services::updater as binding};
use opencode_plugin_spec as spec;

use super::{HostCtx, JsResult, Val, lazy_signals, spec_half, with_app};
use crate::plugin_host::cx::{self, Dep};
use crate::plugin_host::vm::Vmx;

struct UpdaterHost;

impl binding::Service for UpdaterHost {
    fn state(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Option<spec::UpdaterState>>> {
        cx::read(Dep::Updater);
        with_app("Updater.State", |app| Ok(crate::updater::state_record(app).into()))
    }

    fn check_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        done: TypedCompleter<spec::UpdaterState>,
    ) -> JsResult<()> {
        with_app("Updater.CheckAsync", |app| {
            crate::updater::check_async(app, done);
            Ok(())
        })
    }

    fn install_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        done: TypedCompleter<Option<String>>,
    ) -> JsResult<()> {
        with_app("Updater.InstallAsync", |app| {
            crate::updater::install_async(app, done);
            Ok(())
        })
    }
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(UpdaterHost))?;
    lazy_signals(ctx, vmx, obj, binding::SERVICE, binding::SIGNALS)
}
