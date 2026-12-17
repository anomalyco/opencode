//! Desktop Studio console adapter over `opencode_plugin_runtime::console`.

pub use opencode_plugin_runtime::console::{Line, clear, clear_for, eval_here, lines_for, push, reloaded, version};

use crate::App;

/// Every line as typed `ConsoleLine` records, oldest first.
pub fn lines(app: &App) -> Vec<opencode_plugin_spec::ConsoleLine> {
    opencode_plugin_runtime::console::line_records_with(|plugin| {
        app.plugins.list.iter().find(|p| p.manifest.id == plugin)?.origin.dir()
    })
}

/// Runs `source` in plugin `plugin`'s window VM, under its watchdog: as an expression first
/// (`return (<source>)`), else as a statement block.
pub fn eval(app: &App, plugin: &str, source: &str) -> Result<String, String> {
    let eng = crate::plugin_host::runtime::engine::ready(app)
        .ok_or_else(|| format!("{plugin} isn't running in this window"))?;
    (eng.console_eval)(app, plugin, source)
}

pub(in crate::plugin_host) fn eval_impl(app: &App, plugin: &str, source: &str) -> Result<String, String> {
    let script = app
        .plugins
        .list
        .iter()
        .find(|p| p.manifest.id == plugin)
        .and_then(crate::plugin_host::Plugin::script)
        .and_then(crate::plugin_host::runtime::engine::as_script)
        .ok_or_else(|| format!("{plugin} isn't running in this window"))?;
    super::cx::enter(app, || opencode_plugin_runtime::console::eval_script(script, source))
}
