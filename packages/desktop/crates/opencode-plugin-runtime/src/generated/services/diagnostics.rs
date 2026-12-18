//! Typed host bindings for the `Diagnostics` service.
//! Generated from crates/opencode-plugin-spec/contract.json by `cargo run -p opencode-plugin-spec -- --write`. Do not edit.

#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports, clippy::too_many_arguments)]

use std::collections::BTreeMap;
use std::rc::Rc;

use opencode_plugin_spec as spec;
use rune_psychoscript::bridge::{HostCtx, Key, Val};
use rune_psychoscript::{Data, JsResult};

use crate::bindings::{
    Bytes, EncodeVal, Encoded, HostHandle, RecordWithRaw, TypedCompleter, arg_enum, arg_opt_enum,
    arg_opt_record, arg_opt_record_with_raw, arg_opt_str_vec, arg_opt_val, arg_record_vec,
    arg_record_with_raw, arg_rest_vals, check_method_half, check_service_half,
};
use crate::generated::records;
use crate::js::{
    arg_bool, arg_bytes, arg_decode, arg_f64, arg_i64, arg_opt_bool, arg_opt_bytes,
    arg_opt_f64, arg_opt_i64, arg_opt_str, arg_opt_u64, arg_str, arg_str_vec, arg_u64,
    arg_val, async_method, method,
};

pub const SERVICE: &str = "Diagnostics";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const SIGNALS: &[&str] = &[];
/// Methods opted out with `"rust": false` in `contract.json` (registered manually alongside [`register`]).
pub const HANDWRITTEN: &[&str] = &["Perf", "PerfControl", "PerfSummary"];
pub const KEY_MEMORY: Key = Key::new("Memory");
pub const KEY_METRICS: Key = Key::new("Metrics");
pub const KEY_PLUGINS: Key = Key::new("Plugins");
pub const KEY_GET: Key = Key::new("Get");
pub const KEY_SET: Key = Key::new("Set");
pub const KEY_HEAP_SNAPSHOT_ASYNC: Key = Key::new("HeapSnapshotAsync");
pub const KEY_PERF: Key = Key::new("Perf");
pub const KEY_PERF_CONTROL: Key = Key::new("PerfControl");
pub const KEY_PERF_SUMMARY: Key = Key::new("PerfSummary");
pub const KEY_PERF_EXPORT_ASYNC: Key = Key::new("PerfExportAsync");

/// Typed host implementation trait for `Diagnostics`.
pub trait Service: 'static {
    /// The process's memory counters.
    fn memory(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Option<BTreeMap<String, serde_json::Value>>>>;
    /// A plugin's live costs. Defaults to this plugin.
    fn metrics(&self, ctx: &mut HostCtx<'_>, plugin_id: Option<String>) -> JsResult<Encoded<Option<spec::PluginMetrics>>>;
    /// The ids of the plugins running in this window, for a console's target.
    fn plugins(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Vec<String>>>;
    /// A developer setting: an experiment (`sources.enabled` `"on"` or `"off"`, `sources.icons` `"site"` or `"letters"`), the animation clock (`speed` a number, `slow` a boolean), the tuning panel (`knobs` a boolean), or memory diagnostics (`memoryLog` `"off"`, `"on"`, or `"env"` when the environment turned them on for this launch), and the layout tools: `direction` (`"ltr"` or `"rtl"`, the window's layout direction) and `forceFocus` (a boolean: every control draws its keyboard focus ring). Read in a render, it redraws as the setting changes.
    fn get(&self, ctx: &mut HostCtx<'_>, name: String) -> JsResult<Val>;
    /// Changes a setting `Get` reads (`memoryLog` takes a boolean and keeps it across launches; `direction` overrides the language's direction for this launch, and setting the language's own direction drops the override), or opens a developer tool: `components` the components lab.
    fn set(&self, ctx: &mut HostCtx<'_>, name: String, value: Val) -> JsResult<()>;
    /// Captures heap snapshots in a new folder in the downloads folder: the app's own server's snapshot, where the memory is per process (`memory.json`), and `manifest.json`, written last. `path` is the folder; `error` says why nothing was captured, or which snapshot failed. Every build offers it.
    fn heap_snapshot_async(&self, ctx: &mut HostCtx<'_>, done: TypedCompleter<spec::SaveResult>) -> JsResult<()>;
    /// Exports this window's rolling performance capture (`rune.perf.v1` JSON) to the downloads folder (or triggers a browser download on web). Restricted to the bundled `perf` window half; rejects headless runs and concurrent exports in the same window. `path` is the saved filename; `error` explains why nothing was written.
    fn perf_export_async(&self, ctx: &mut HostCtx<'_>, done: TypedCompleter<spec::SaveResult>) -> JsResult<()>;
}

/// Registers the contract-bound `Diagnostics` methods on `obj` using static keys after checking `half`.
/// Handwritten opt-outs (attach separately): "Perf", "PerfControl", "PerfSummary".
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_MEMORY.as_str(), move |ctx, _args| {
        Ok(svc_0.memory(ctx)?.into_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_METRICS.as_str(), move |ctx, args| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        Ok(svc_1.metrics(ctx, p0)?.into_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_PLUGINS.as_str(), move |ctx, _args| {
        Ok(svc_2.plugins(ctx)?.into_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_GET.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_3.get(ctx, p0)?.encode_val(ctx))
    });
    let svc_4 = Rc::clone(&svc);
    method(ctx, obj, KEY_SET.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_val(args, 1);
        Ok(svc_4.set(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_5 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_HEAP_SNAPSHOT_ASYNC.as_str(), move |ctx, _args, done| {
        svc_5.heap_snapshot_async(ctx, TypedCompleter::new(done))
    })?;
    async_method(ctx, obj, KEY_PERF_EXPORT_ASYNC.as_str(), move |ctx, _args, done| {
        svc.perf_export_async(ctx, TypedCompleter::new(done))
    })?;
    Ok(())
}
