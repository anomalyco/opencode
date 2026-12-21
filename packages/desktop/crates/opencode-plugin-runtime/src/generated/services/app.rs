//! Typed host bindings for the `App` service.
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

pub const SERVICE: &str = "App";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const fn signals(half: spec::Half) -> &'static [&'static str] {
    match half {
        spec::Half::Window => &["LocaleChanged", "ReducedMotionChanged", "HostWindowClosed", "RouteChanged", "VisibilityChanged"],
        spec::Half::App => &["LocaleChanged", "ReducedMotionChanged", "BeforeQuit", "HostWindowClosed"],
    }
}
/// Methods opted out with `"rust": false` in `contract.json` (registered manually alongside [`register`]).
pub const HANDWRITTEN: &[&str] = &["Announce"];
pub const KEY_VERSION: Key = Key::new("Version");
pub const KEY_CHANNEL: Key = Key::new("Channel");
pub const KEY_PLATFORM: Key = Key::new("Platform");
pub const KEY_COMMIT: Key = Key::new("Commit");
pub const KEY_BETA_NOTES: Key = Key::new("BetaNotes");
pub const KEY_LOCALE: Key = Key::new("Locale");
pub const KEY_ARG: Key = Key::new("Arg");
pub const KEY_LOGS_DIR: Key = Key::new("LogsDir");
pub const KEY_DOWNLOADS_DIR: Key = Key::new("DownloadsDir");
pub const KEY_REDUCED_MOTION: Key = Key::new("ReducedMotion");
pub const KEY_ANNOUNCE: Key = Key::new("Announce");
pub const KEY_CLI_COMMAND: Key = Key::new("CliCommand");
pub const KEY_HOST_WINDOW_COUNT: Key = Key::new("HostWindowCount");
pub const KEY_PLUGIN_OPTIONS: Key = Key::new("PluginOptions");
pub const KEY_PLUGIN_DATA_DIR: Key = Key::new("PluginDataDir");
pub const KEY_TEMP_DIR: Key = Key::new("TempDir");
pub const KEY_READ_DATA_FILE_ASYNC: Key = Key::new("ReadDataFileAsync");
pub const KEY_READ_DATA_BYTES_ASYNC: Key = Key::new("ReadDataBytesAsync");
pub const KEY_WRITE_DATA_FILE_ASYNC: Key = Key::new("WriteDataFileAsync");
pub const KEY_LIST_DATA_DIR_ASYNC: Key = Key::new("ListDataDirAsync");
pub const KEY_DELETE_DATA_FILE_ASYNC: Key = Key::new("DeleteDataFileAsync");
pub const KEY_SET_BADGE: Key = Key::new("SetBadge");
pub const KEY_ROUTE: Key = Key::new("Route");
pub const HALVES_ROUTE: &[spec::Half] = &[spec::Half::Window];

/// Typed host implementation trait for `App`.
pub trait Service: 'static {
    /// The interface language, such as `"en"`.
    fn locale(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<String>>;
    /// The value of command-line option `--name`.
    fn arg(&self, ctx: &mut HostCtx<'_>, name: String) -> JsResult<Option<String>>;
    /// The folder the app writes its logs to.
    fn logs_dir(&self, ctx: &mut HostCtx<'_>) -> JsResult<Option<String>>;
    /// The folder the app saves downloads to.
    fn downloads_dir(&self, ctx: &mut HostCtx<'_>) -> JsResult<Option<String>>;
    /// True when reduced motion is enabled by system preference, app setting, or `--reduced-motion`.
    fn reduced_motion(&self, ctx: &mut HostCtx<'_>) -> JsResult<bool>;
    /// Returns the OpenCode CLI command and prefix arguments resolved by the host, or `null | undefined` when unavailable.
    fn cli_command(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Option<spec::CliCommand>>>;
    /// Number of currently open main host windows.
    fn host_window_count(&self, ctx: &mut HostCtx<'_>) -> JsResult<i64>;
    /// This plugin's user-configured options object from `opencode.json`, or an empty object when unset.
    fn plugin_options(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<BTreeMap<String, serde_json::Value>>>;
    /// Per-plugin persistent data directory (`<data>/plugin-data/<id>`), strictly scoped to this plugin.
    fn plugin_data_dir(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<String>>;
    /// Per-plugin scratch temporary directory, strictly scoped to this plugin and cleaned up on app exit.
    fn temp_dir(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<String>>;
    /// Reads a UTF-8 file confined strictly inside this plugin's `PluginDataDir` (or `TempDir` when `options.temp` is true).
    fn read_data_file_async(&self, ctx: &mut HostCtx<'_>, rel_path: String, options: Option<spec::DataFileOptions>, done: TypedCompleter<Option<String>>) -> JsResult<()>;
    /// Reads raw bytes confined strictly inside this plugin's `PluginDataDir` (or `TempDir` when `options.temp` is true).
    fn read_data_bytes_async(&self, ctx: &mut HostCtx<'_>, rel_path: String, options: Option<spec::DataFileOptions>, done: TypedCompleter<Option<Bytes>>) -> JsResult<()>;
    /// Atomically writes text or bytes inside this plugin's `PluginDataDir` (or `TempDir`), serialized per plugin under a combined 64 MiB quota across both persistent and temporary roots.
    fn write_data_file_async(&self, ctx: &mut HostCtx<'_>, rel_path: String, content: Vec<u8>, options: Option<spec::DataFileOptions>, done: TypedCompleter<spec::WriteFileResult>) -> JsResult<()>;
    /// Lists entries confined inside this plugin's `PluginDataDir` (or `TempDir`).
    fn list_data_dir_async(&self, ctx: &mut HostCtx<'_>, rel_path: Option<String>, options: Option<spec::DataFileOptions>, done: TypedCompleter<Option<Vec<spec::DirEntry>>>) -> JsResult<()>;
    /// Deletes a file or empty directory confined inside this plugin's `PluginDataDir` (or `TempDir`).
    fn delete_data_file_async(&self, ctx: &mut HostCtx<'_>, rel_path: String, options: Option<spec::DataFileOptions>, done: TypedCompleter<bool>) -> JsResult<()>;
    /// Sets the app's dock/taskbar badge count, or clears this plugin's badge when `null | undefined` or <= 0. Safe no-op on unsupported platforms.
    fn set_badge(&self, ctx: &mut HostCtx<'_>, count: Option<i64>) -> JsResult<()>;
    /// Returns the window's current route, recording a reactive dependency during renders.
    fn route(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<spec::RouteInfo>>;
}

/// Registers the contract-bound `App` methods on `obj` using static keys after checking `half`.
/// Handwritten opt-outs (attach separately): "Announce".
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    method(ctx, obj, KEY_LOCALE.as_str(), move |ctx, _args| {
        Ok(svc_0.locale(ctx)?.into_val(ctx))
    });
    let svc_1 = Rc::clone(&svc);
    method(ctx, obj, KEY_ARG.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_1.arg(ctx, p0)?.encode_val(ctx))
    });
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_LOGS_DIR.as_str(), move |ctx, _args| {
        Ok(svc_2.logs_dir(ctx)?.encode_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_DOWNLOADS_DIR.as_str(), move |ctx, _args| {
        Ok(svc_3.downloads_dir(ctx)?.encode_val(ctx))
    });
    let svc_4 = Rc::clone(&svc);
    method(ctx, obj, KEY_REDUCED_MOTION.as_str(), move |ctx, _args| {
        Ok(svc_4.reduced_motion(ctx)?.encode_val(ctx))
    });
    let svc_5 = Rc::clone(&svc);
    method(ctx, obj, KEY_CLI_COMMAND.as_str(), move |ctx, _args| {
        Ok(svc_5.cli_command(ctx)?.into_val(ctx))
    });
    let svc_6 = Rc::clone(&svc);
    method(ctx, obj, KEY_HOST_WINDOW_COUNT.as_str(), move |ctx, _args| {
        Ok(svc_6.host_window_count(ctx)?.encode_val(ctx))
    });
    let svc_7 = Rc::clone(&svc);
    method(ctx, obj, KEY_PLUGIN_OPTIONS.as_str(), move |ctx, _args| {
        Ok(svc_7.plugin_options(ctx)?.into_val(ctx))
    });
    let svc_8 = Rc::clone(&svc);
    method(ctx, obj, KEY_PLUGIN_DATA_DIR.as_str(), move |ctx, _args| {
        Ok(svc_8.plugin_data_dir(ctx)?.into_val(ctx))
    });
    let svc_9 = Rc::clone(&svc);
    method(ctx, obj, KEY_TEMP_DIR.as_str(), move |ctx, _args| {
        Ok(svc_9.temp_dir(ctx)?.into_val(ctx))
    });
    let svc_10 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_READ_DATA_FILE_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_record::<spec::DataFileOptions>(ctx, args, 1, "DataFileOptions")?;
        svc_10.read_data_file_async(ctx, p0, p1, TypedCompleter::new(done))
    })?;
    let svc_11 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_READ_DATA_BYTES_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_record::<spec::DataFileOptions>(ctx, args, 1, "DataFileOptions")?;
        svc_11.read_data_bytes_async(ctx, p0, p1, TypedCompleter::new(done))
    })?;
    let svc_12 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_WRITE_DATA_FILE_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_bytes(ctx, args, 1)?;
        let p2 = arg_opt_record::<spec::DataFileOptions>(ctx, args, 2, "DataFileOptions")?;
        svc_12.write_data_file_async(ctx, p0, p1, p2, TypedCompleter::new(done))
    })?;
    let svc_13 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_LIST_DATA_DIR_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        let p1 = arg_opt_record::<spec::DataFileOptions>(ctx, args, 1, "DataFileOptions")?;
        svc_13.list_data_dir_async(ctx, p0, p1, TypedCompleter::new(done))
    })?;
    let svc_14 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_DELETE_DATA_FILE_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_record::<spec::DataFileOptions>(ctx, args, 1, "DataFileOptions")?;
        svc_14.delete_data_file_async(ctx, p0, p1, TypedCompleter::new(done))
    })?;
    let svc_15 = Rc::clone(&svc);
    method(ctx, obj, KEY_SET_BADGE.as_str(), move |ctx, args| {
        let p0 = arg_opt_i64(args, 0)?;
        Ok(svc_15.set_badge(ctx, p0)?.encode_val(ctx))
    });
    method(ctx, obj, KEY_ROUTE.as_str(), move |ctx, _args| {
        check_method_half(SERVICE, KEY_ROUTE.as_str(), HALVES, HALVES_ROUTE, half)?;
        Ok(svc.route(ctx)?.into_val(ctx))
    });
    Ok(())
}
