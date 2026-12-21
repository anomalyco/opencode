//! Desktop `Plugins` admin service (`Plugins.ListAsync`, `Plugins.CheckUpdatesAsync`,
//! `Plugins.UpdateAsync`), wired directly to `opencode_kit::client::Server` plugin endpoints.

use std::rc::Rc;

use opencode_kit::client::PluginEndpoint;
use opencode_kit::model::{PluginInfo, PluginSource, PluginState};
use opencode_plugin_runtime::bindings::{EncodeData, TypedCompleter, services::plugins as binding};
use opencode_plugin_spec as spec;

use super::{HostCtx, JsResult, Val, spec_half};
use crate::App;
use crate::plugin_host::cx;
use crate::plugin_host::plugin::{Half, Kind};
use crate::plugin_host::vm::Vmx;

struct PluginsHost {
    half: Rc<Half>,
    app_half: bool,
}

impl binding::Service for PluginsHost {
    fn list_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        dir: Option<String>,
        done: TypedCompleter<Vec<spec::ServerPluginInfo>>,
    ) -> JsResult<()> {
        run_on_server_with_apply(
            self.app_half,
            self.half.server.as_deref(),
            Vec::new(),
            done,
            move |srv| Box::pin(async move { match srv.list_plugins(dir.as_deref()).await {
                Ok(PluginEndpoint::Supported(list)) => {
                    let has_gui = list
                        .iter()
                        .any(|p| p.features.gui && matches!(p.state, PluginState::Active));
                    (list.into_iter().map(plugin_info_record).collect(), has_gui)
                }
                _ => (Vec::new(), false),
            } }),
            |_app, key, has_gui| {
                if has_gui {
                    crate::plugin_host::runtime::sidecar::note_remote_gui_server(key);
                }
            },
        );
        Ok(())
    }

    fn check_updates_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        target: Option<String>,
        done: TypedCompleter<Vec<spec::ServerPluginInfo>>,
    ) -> JsResult<()> {
        self.half.require_builtin_tier("Plugins.CheckUpdatesAsync")?;
        run_on_server(self.app_half, Vec::new(), done, move |srv| Box::pin(async move {
            match srv.check_plugin_updates(target.as_deref()).await {
                Ok(PluginEndpoint::Supported(list)) => list.into_iter().map(plugin_info_record).collect(),
                _ => Vec::new(),
            }
        }));
        Ok(())
    }

    fn update_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        targets: Vec<String>,
        done: TypedCompleter<bool>,
    ) -> JsResult<()> {
        self.half.require_builtin_tier("Plugins.UpdateAsync")?;
        if targets.is_empty() {
            done.resolve(false);
            return Ok(());
        }
        run_on_server(self.app_half, false, done, move |srv| Box::pin(async move {
            matches!(srv.update_plugins(&targets).await, Ok(PluginEndpoint::Supported(())))
        }));
        Ok(())
    }
}

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(
        ctx,
        obj,
        spec_half(vmx.half.kind),
        Rc::new(PluginsHost { half: vmx.half.clone(), app_half: vmx.half.kind == Kind::App }),
    )
}

fn run_on_server<R: EncodeData + Send + 'static>(
    app_half: bool,
    fallback: R,
    done: TypedCompleter<R>,
    work: impl FnOnce(opencode_kit::client::Server) -> opencode_kit::async_task::BoxFuture<'static, R> + Send + 'static,
) {
    run_on_server_with_apply(app_half, None, fallback, done, move |srv| Box::pin(async move { (work(srv).await, ()) }), |_, _, _| {});
}

fn run_on_server_with_apply<R, A>(
    app_half: bool,
    origin_server: Option<&str>,
    fallback: R,
    done: TypedCompleter<R>,
    work: impl FnOnce(opencode_kit::client::Server) -> opencode_kit::async_task::BoxFuture<'static, (R, A)> + Send + 'static,
    on_ui: impl FnOnce(&mut App, &opencode_kit::servers::ServerKey, A) + Send + 'static,
) where
    R: EncodeData + Send + 'static,
    A: Send + 'static,
{
    if let Some(origin) = origin_server {
        let target = origin.trim_end_matches('/');
        let srv = crate::servers::runtime::listed()
            .into_iter()
            .find(|l| !l.signed_out && (l.key.as_str().trim_end_matches('/') == target || (l.key.is_sidecar() && l.server.base.trim_end_matches('/') == target)))
            .map(|l| l.server)
            .or_else(|| {
                (!crate::servers::runtime::signed_out(&opencode_kit::servers::ServerKey::sidecar()))
                    .then(crate::servers::runtime::own_server)
                    .flatten()
                    .filter(|s| s.base.trim_end_matches('/') == target)
            });
        if let Some(srv) = srv {
            crate::plugin_host::tasks::run_async(async move { done.resolve(work(srv).await.0) });
        } else {
            done.resolve(fallback);
        }
        return;
    }
    if app_half {
        if let Some(own) = crate::servers::runtime::own_server() {
            crate::plugin_host::tasks::run_async(async move { done.resolve(work(own).await.0) });
        } else {
            done.resolve(fallback);
        }
        return;
    }
    let mut done = Some(done);
    let mut work = Some(work);
    let mut on_ui = Some(on_ui);
    let mut fallback = Some(fallback);
    cx::with_app(|app| {
        let (Some(done), Some(work), Some(on_ui), Some(fallback)) =
            (done.take(), work.take(), on_ui.take(), fallback.take())
        else {
            return;
        };
        // Never fall back to `own_server()` when a window has `!app.live()` (fixtures/stories/disconnected).
        if app.live() {
            let key = crate::servers::runtime::active(app).clone();
            app.job_async(move |srv| async move {
                let (result, ui_data) = work(srv).await;
                done.resolve(result);
                Box::new(move |app: &mut App, _: &mut rune::Tx| on_ui(app, &key, ui_data))
                    as crate::jobs::Apply
            });
        } else {
            done.resolve(fallback);
        }
    });
    if let (Some(done), Some(fallback)) = (done, fallback) {
        done.resolve(fallback);
    }
}

/// Takes the entry by value: its strings move into the record instead of being cloned.
fn plugin_info_record(info: PluginInfo) -> spec::ServerPluginInfo {
    let label = info.label();
    let id = info.id.unwrap_or_else(|| label.clone());
    let (source, target, version, outdated, updating) = match info.source {
        PluginSource::Builtin => ("builtin".to_owned(), None, None, false, None),
        PluginSource::Package { target, version, outdated, updating } => (
            "package".to_owned(),
            (!target.is_empty()).then_some(target),
            version,
            outdated,
            Some(updating),
        ),
        PluginSource::Local { .. } => ("local".to_owned(), None, None, false, None),
        PluginSource::Sdk => ("sdk".to_owned(), None, None, false, None),
        PluginSource::Unknown(kind) => (kind, None, None, false, None),
    };
    let (state, error) = match info.state {
        PluginState::Active => ("active".to_owned(), None),
        PluginState::Failed { error, .. } => ("failed".to_owned(), (!error.is_empty()).then_some(error)),
        PluginState::Unknown(s) => (s, None),
    };
    spec::ServerPluginInfo {
        id,
        label,
        source,
        target,
        version,
        outdated,
        updating,
        state,
        error,
        features: spec::ServerPluginFeatures {
            server: info.features.server,
            tui: info.features.tui,
            rpc: info.features.rpc,
            gui: info.features.gui,
        },
    }
}
