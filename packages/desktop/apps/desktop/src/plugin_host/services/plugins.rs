//! Desktop `Plugins` admin service (`Plugins:ListAsync`, `Plugins:CheckUpdatesAsync`,
//! `Plugins:UpdateAsync`), wired directly to `opencode_kit::client::Server` plugin endpoints.

use std::rc::Rc;

use mlua::{Lua, MultiValue, Table};
use opencode_kit::client::PluginEndpoint;
use opencode_kit::model::{PluginInfo, PluginSource, PluginState};
use rune_luau::{Completer, Data, Host};

use super::{async_method, map};
use crate::App;
use crate::plugin_host::cx;
use crate::plugin_host::plugin::{Half, Kind};
use crate::plugin_host::vm::Vmx;

pub fn build(lua: &Lua, vmx: &Rc<Vmx>, t: &Table) -> mlua::Result<()> {
    async_method(lua, vmx, t, "ListAsync", "Plugins.ListAsync")?;
    async_method(lua, vmx, t, "CheckUpdatesAsync", "Plugins.CheckUpdatesAsync")?;
    async_method(lua, vmx, t, "UpdateAsync", "Plugins.UpdateAsync")
}

pub fn asyncs(host: &Host<'_>, t: &Table, half: &Rc<Half>) -> mlua::Result<()> {
    let app_half = half.kind == Kind::App;
    t.raw_set(
        "Plugins.ListAsync",
        host.async_function("Plugins:ListAsync", move |lua, a, done| list_plugins(lua, a, done, app_half))?,
    )?;
    t.raw_set(
        "Plugins.CheckUpdatesAsync",
        host.async_function("Plugins:CheckUpdatesAsync", move |lua, a, done| check_updates(lua, a, done, app_half))?,
    )?;
    t.raw_set(
        "Plugins.UpdateAsync",
        host.async_function("Plugins:UpdateAsync", move |lua, a, done| update_plugins(lua, a, done, app_half))?,
    )
}

fn args<T: mlua::FromLuaMulti>(lua: &Lua, args: MultiValue) -> mlua::Result<T> {
    T::from_lua_multi(args, lua)
}

fn run_on_server(app_half: bool, fallback: Data, done: Completer, work: impl FnOnce(&opencode_kit::client::Server) -> Data + Send + 'static) {
    if app_half {
        if let Some(own) = crate::servers::runtime::own_server() {
            crate::plugin_host::tasks::run(move || done.complete(work(&own)));
        } else {
            done.complete(fallback);
        }
        return;
    }
    let mut done = Some(done);
    let mut work = Some(work);
    let mut fallback = Some(fallback);
    cx::with_app(|app| {
        let (Some(done), Some(work), Some(fallback)) = (done.take(), work.take(), fallback.take()) else { return };
        // Never fall back to `own_server()` when a window has `!app.live()` (fixtures/stories/disconnected).
        if app.live() {
            app.job(move |srv| {
                done.complete(work(srv));
                Box::new(|_: &mut App, _: &mut rune::Tx| {}) as crate::jobs::Apply
            });
        } else {
            done.complete(fallback);
        }
    });
    if let Some(done) = done {
        done.complete(fallback.unwrap_or(Data::Nil));
    }
}

fn list_plugins(lua: &Lua, a: MultiValue, done: Completer, app_half: bool) -> mlua::Result<()> {
    let (dir,): (Option<String>,) = args(lua, a)?;
    run_on_server(app_half, Data::List(Vec::new()), done, move |srv| {
        match srv.list_plugins(dir.as_deref()) {
            Ok(PluginEndpoint::Supported(list)) => Data::List(list.iter().map(plugin_info_to_data).collect()),
            _ => Data::List(Vec::new()),
        }
    });
    Ok(())
}

fn check_updates(lua: &Lua, a: MultiValue, done: Completer, app_half: bool) -> mlua::Result<()> {
    let (target,): (Option<String>,) = args(lua, a)?;
    run_on_server(app_half, Data::List(Vec::new()), done, move |srv| {
        match srv.check_plugin_updates(target.as_deref()) {
            Ok(PluginEndpoint::Supported(list)) => Data::List(list.iter().map(plugin_info_to_data).collect()),
            _ => Data::List(Vec::new()),
        }
    });
    Ok(())
}

fn update_plugins(lua: &Lua, a: MultiValue, done: Completer, app_half: bool) -> mlua::Result<()> {
    let (targets,): (Vec<String>,) = args(lua, a)?;
    if targets.is_empty() {
        done.complete(Data::Bool(false));
        return Ok(());
    }
    run_on_server(app_half, Data::Bool(false), done, move |srv| {
        Data::Bool(matches!(srv.update_plugins(&targets), Ok(PluginEndpoint::Supported(()))))
    });
    Ok(())
}

fn plugin_info_to_data(info: &PluginInfo) -> Data {
    let label = info.label();
    let id = info.id.clone().unwrap_or_else(|| label.clone());
    let (source, target, version, outdated, updating) = match &info.source {
        PluginSource::Builtin => ("builtin".to_owned(), None, None, false, None),
        PluginSource::Package { target, version, outdated, updating } => (
            "package".to_owned(),
            (!target.is_empty()).then(|| target.clone()),
            version.clone(),
            *outdated,
            Some(*updating),
        ),
        PluginSource::Local { .. } => ("local".to_owned(), None, None, false, None),
        PluginSource::Sdk => ("sdk".to_owned(), None, None, false, None),
        PluginSource::Unknown(kind) => (kind.clone(), None, None, false, None),
    };
    let (state, error) = match &info.state {
        PluginState::Active => ("active".to_owned(), None),
        PluginState::Failed { error, .. } => ("failed".to_owned(), (!error.is_empty()).then(|| error.clone())),
        PluginState::Unknown(s) => (s.clone(), None),
    };
    let features = map([
        ("server", Data::Bool(info.features.server)),
        ("tui", Data::Bool(info.features.tui)),
        ("rpc", Data::Bool(info.features.rpc)),
        ("gui", Data::Bool(info.features.gui)),
    ]);
    map([
        ("id", Data::String(id)),
        ("label", Data::String(label)),
        ("source", Data::String(source)),
        ("target", target.map_or(Data::Nil, Data::String)),
        ("version", version.map_or(Data::Nil, Data::String)),
        ("outdated", Data::Bool(outdated)),
        ("updating", updating.map_or(Data::Nil, Data::Bool)),
        ("state", Data::String(state)),
        ("error", error.map_or(Data::Nil, Data::String)),
        ("features", features),
    ])
}
