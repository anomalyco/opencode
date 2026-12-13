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
        let remote_key = if self.app_half {
            None
        } else {
            cx::with_app(|app| {
                let active = crate::servers::runtime::active(app);
                (!crate::servers::runtime::is_local_sidecar(active)).then(|| active.clone())
            })
            .flatten()
        };
        if let Some(remote_key) = remote_key {
            let mut done = Some(done);
            cx::with_app(|app| {
                let Some(done) = done.take() else { return };
                if app.live() {
                    app.job(move |srv| {
                        let (records, has_gui) = match srv.list_plugins(dir.as_deref()) {
                            Ok(PluginEndpoint::Supported(list)) => {
                                let has_gui = list.iter().any(|p| {
                                    p.features.gui && matches!(p.state, PluginState::Active)
                                });
                                (list.into_iter().map(plugin_info_record).collect(), has_gui)
                            }
                            _ => (Vec::new(), false),
                        };
                        done.resolve(records);
                        Box::new(move |_: &mut App, _: &mut rune::Tx| {
                            if has_gui {
                                crate::plugin_host::runtime::sidecar::note_remote_gui_server(
                                    &remote_key,
                                );
                            }
                        }) as crate::jobs::Apply
                    });
                } else {
                    done.resolve(Vec::new());
                }
            });
            if let Some(done) = done {
                done.resolve(Vec::new());
            }
            return Ok(());
        }
        run_on_server(self.app_half, Vec::new(), done, move |srv| {
            match srv.list_plugins(dir.as_deref()) {
                Ok(PluginEndpoint::Supported(list)) => list.into_iter().map(plugin_info_record).collect(),
                _ => Vec::new(),
            }
        });
        Ok(())
    }

    fn check_updates_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        target: Option<String>,
        done: TypedCompleter<Vec<spec::ServerPluginInfo>>,
    ) -> JsResult<()> {
        self.half.require_builtin_tier("Plugins.CheckUpdatesAsync")?;
        run_on_server(self.app_half, Vec::new(), done, move |srv| {
            match srv.check_plugin_updates(target.as_deref()) {
                Ok(PluginEndpoint::Supported(list)) => list.into_iter().map(plugin_info_record).collect(),
                _ => Vec::new(),
            }
        });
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
        run_on_server(self.app_half, false, done, move |srv| {
            matches!(srv.update_plugins(&targets), Ok(PluginEndpoint::Supported(())))
        });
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
    work: impl FnOnce(&opencode_kit::client::Server) -> R + Send + 'static,
) {
    if app_half {
        if let Some(own) = crate::servers::runtime::own_server() {
            crate::plugin_host::tasks::run(move || done.resolve(work(&own)));
        } else {
            done.resolve(fallback);
        }
        return;
    }
    let mut done = Some(done);
    let mut work = Some(work);
    let mut fallback = Some(fallback);
    cx::with_app(|app| {
        let (Some(done), Some(work), Some(fallback)) = (done.take(), work.take(), fallback.take())
        else {
            return;
        };
        // Never fall back to `own_server()` when a window has `!app.live()` (fixtures/stories/disconnected).
        if app.live() {
            app.job(move |srv| {
                done.resolve(work(srv));
                Box::new(|_: &mut App, _: &mut rune::Tx| {}) as crate::jobs::Apply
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
