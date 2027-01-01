//! Typed host bindings for the `Workspace` service.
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

pub const SERVICE: &str = "Workspace";
pub const HALVES: &[spec::Half] = &[spec::Half::Window, spec::Half::App];
pub const SIGNALS: &[&str] = &["FileChanged", "Removed"];
pub const KEY_READ_FILE_ASYNC: Key = Key::new("ReadFileAsync");
pub const KEY_SAVE_DOWNLOAD_ASYNC: Key = Key::new("SaveDownloadAsync");
pub const KEY_OPEN_DOCUMENT: Key = Key::new("OpenDocument");
pub const KEY_OPEN_TREE: Key = Key::new("OpenTree");
pub const KEY_OPEN_IN_APPS: Key = Key::new("OpenInApps");
pub const KEY_OPEN_IN: Key = Key::new("OpenIn");
pub const KEY_RELATIVE: Key = Key::new("Relative");
pub const KEY_OPEN_FILE: Key = Key::new("OpenFile");
pub const KEY_WRITE_FILE_ASYNC: Key = Key::new("WriteFileAsync");
pub const KEY_LIST_DIR_ASYNC: Key = Key::new("ListDirAsync");
pub const KEY_STAT_ASYNC: Key = Key::new("StatAsync");
pub const KEY_SEARCH_FILES_ASYNC: Key = Key::new("SearchFilesAsync");
pub const KEY_PICK_FILE_ASYNC: Key = Key::new("PickFileAsync");
pub const KEY_PICK_DIRECTORY_ASYNC: Key = Key::new("PickDirectoryAsync");
pub const KEY_WATCH_PATH: Key = Key::new("WatchPath");
pub const KEY_CREATE_DIR_ASYNC: Key = Key::new("CreateDirAsync");
pub const KEY_DELETE_FILE_ASYNC: Key = Key::new("DeleteFileAsync");
pub const KEY_RENAME_FILE_ASYNC: Key = Key::new("RenameFileAsync");
pub const KEY_READ_BYTES_ASYNC: Key = Key::new("ReadBytesAsync");
pub const KEY_SAVE_FILE_AS_ASYNC: Key = Key::new("SaveFileAsAsync");
pub const HALVES_SAVE_FILE_AS_ASYNC: &[spec::Half] = &[spec::Half::Window];

/// Typed host implementation trait for `Workspace`.
pub trait Service: 'static {
    /// Reads a UTF-8 text file strictly confined within the active local workspace (bounded to 32 MiB).
    fn read_file_async(&self, ctx: &mut HostCtx<'_>, path: String, done: TypedCompleter<spec::ReadResult>) -> JsResult<()>;
    /// Saves content as a file in the downloads folder.
    fn save_download_async(&self, ctx: &mut HostCtx<'_>, name: String, content: String, done: TypedCompleter<spec::SaveResult>) -> JsResult<()>;
    /// Opens a file for `ui.codeView`.
    fn open_document(&self, ctx: &mut HostCtx<'_>, path: String) -> JsResult<HostHandle<spec::CodeDocument>>;
    /// Opens a folder for `ui.fileTree`.
    fn open_tree(&self, ctx: &mut HostCtx<'_>, directory: String) -> JsResult<HostHandle<spec::FileTreeModel>>;
    /// The installed apps that can open a path.
    fn open_in_apps(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Vec<spec::OpenInApp>>>;
    /// Opens a path in one of those apps.
    fn open_in(&self, ctx: &mut HostCtx<'_>, app_id: String, path: String) -> JsResult<()>;
    /// A path inside a workspace folder, relative to it with `/` between parts; `null | undefined` for a path outside it. A relative path stays as it is.
    fn relative(&self, ctx: &mut HostCtx<'_>, path: String, directory: String) -> JsResult<Option<String>>;
    /// Opens workspace file `path` in a tab of the session's side region, leaving the keyboard where it was.
    fn open_file(&self, ctx: &mut HostCtx<'_>, session_id: String, path: String, options: Option<spec::OpenFileOptions>) -> JsResult<()>;
    /// Atomically writes text or binary content to a path confined within the active workspace.
    fn write_file_async(&self, ctx: &mut HostCtx<'_>, path: String, content: Vec<u8>, opts: Option<spec::WriteFileOptions>, done: TypedCompleter<spec::WriteFileResult>) -> JsResult<()>;
    /// Lists entries in a directory confined within the active workspace (defaults to the workspace root).
    fn list_dir_async(&self, ctx: &mut HostCtx<'_>, path: Option<String>, done: TypedCompleter<Vec<spec::DirEntry>>) -> JsResult<()>;
    /// Returns file metadata for a path confined within the active workspace.
    fn stat_async(&self, ctx: &mut HostCtx<'_>, path: String, done: TypedCompleter<spec::StatResult>) -> JsResult<()>;
    /// Searches files in the active workspace using the host file index.
    fn search_files_async(&self, ctx: &mut HostCtx<'_>, query: String, opts: Option<spec::SearchFilesOptions>, done: TypedCompleter<Vec<String>>) -> JsResult<()>;
    /// Opens the native file picker and returns chosen path(s), or `null | undefined` if cancelled.
    fn pick_file_async(&self, ctx: &mut HostCtx<'_>, opts: Option<spec::PickFileOptions>, done: TypedCompleter<Option<Vec<String>>>) -> JsResult<()>;
    /// Opens the native folder picker and returns the chosen directory path, or `null | undefined` if cancelled. The dialog opens in `opts.directory` when it exists, otherwise at the active workspace root.
    fn pick_directory_async(&self, ctx: &mut HostCtx<'_>, opts: Option<spec::PickDirectoryOptions>, done: TypedCompleter<Option<String>>) -> JsResult<()>;
    /// Watches a file or directory confined within the active workspace for on-disk changes.
    fn watch_path(&self, ctx: &mut HostCtx<'_>, path: String) -> JsResult<HostHandle<spec::WatchHandle>>;
    /// Creates a directory strictly confined within the active local workspace.
    fn create_dir_async(&self, ctx: &mut HostCtx<'_>, path: String, opts: Option<spec::CreateDirOptions>, done: TypedCompleter<spec::WriteFileResult>) -> JsResult<()>;
    /// Deletes a file or directory strictly confined within the active local workspace (refuses deleting the workspace root).
    fn delete_file_async(&self, ctx: &mut HostCtx<'_>, path: String, opts: Option<spec::DeleteFileOptions>, done: TypedCompleter<spec::WriteFileResult>) -> JsResult<()>;
    /// Renames or moves a file or directory with both paths strictly confined within the active local workspace.
    fn rename_file_async(&self, ctx: &mut HostCtx<'_>, from: String, to: String, opts: Option<spec::RenameFileOptions>, done: TypedCompleter<spec::WriteFileResult>) -> JsResult<()>;
    /// Reads a binary file strictly confined within the active local workspace as a `Uint8Array` (bounded to 32 MiB).
    fn read_bytes_async(&self, ctx: &mut HostCtx<'_>, path: String, done: TypedCompleter<Option<Bytes>>) -> JsResult<()>;
    /// Opens the native Save-As dialog to save text or binary content. Returns false if cancelled or failed. Window half only.
    fn save_file_as_async(&self, ctx: &mut HostCtx<'_>, name: String, content: Vec<u8>, done: TypedCompleter<bool>) -> JsResult<()>;
}

/// Registers all `Workspace` methods on `obj` using static keys after checking `half`.
pub fn register<S: Service>(ctx: &mut HostCtx<'_>, obj: Val, half: spec::Half, svc: Rc<S>) -> JsResult<()> {
    check_service_half(SERVICE, HALVES, half)?;
    let svc_0 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_READ_FILE_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        svc_0.read_file_async(ctx, p0, TypedCompleter::new(done))
    })?;
    let svc_1 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_SAVE_DOWNLOAD_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        svc_1.save_download_async(ctx, p0, p1, TypedCompleter::new(done))
    })?;
    let svc_2 = Rc::clone(&svc);
    method(ctx, obj, KEY_OPEN_DOCUMENT.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_2.open_document(ctx, p0)?.encode_val(ctx))
    });
    let svc_3 = Rc::clone(&svc);
    method(ctx, obj, KEY_OPEN_TREE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_3.open_tree(ctx, p0)?.encode_val(ctx))
    });
    let svc_4 = Rc::clone(&svc);
    method(ctx, obj, KEY_OPEN_IN_APPS.as_str(), move |ctx, _args| {
        Ok(svc_4.open_in_apps(ctx)?.into_val(ctx))
    });
    let svc_5 = Rc::clone(&svc);
    method(ctx, obj, KEY_OPEN_IN.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        Ok(svc_5.open_in(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_6 = Rc::clone(&svc);
    method(ctx, obj, KEY_RELATIVE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        Ok(svc_6.relative(ctx, p0, p1)?.encode_val(ctx))
    });
    let svc_7 = Rc::clone(&svc);
    method(ctx, obj, KEY_OPEN_FILE.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        let p2 = arg_opt_record::<spec::OpenFileOptions>(ctx, args, 2, "OpenFileOptions")?;
        Ok(svc_7.open_file(ctx, p0, p1, p2)?.encode_val(ctx))
    });
    let svc_8 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_WRITE_FILE_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_bytes(ctx, args, 1)?;
        let p2 = arg_opt_record::<spec::WriteFileOptions>(ctx, args, 2, "WriteFileOptions")?;
        svc_8.write_file_async(ctx, p0, p1, p2, TypedCompleter::new(done))
    })?;
    let svc_9 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_LIST_DIR_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_opt_str(ctx, args, 0)?;
        svc_9.list_dir_async(ctx, p0, TypedCompleter::new(done))
    })?;
    let svc_10 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_STAT_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        svc_10.stat_async(ctx, p0, TypedCompleter::new(done))
    })?;
    let svc_11 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_SEARCH_FILES_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_record::<spec::SearchFilesOptions>(ctx, args, 1, "SearchFilesOptions")?;
        svc_11.search_files_async(ctx, p0, p1, TypedCompleter::new(done))
    })?;
    let svc_12 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_PICK_FILE_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_opt_record::<spec::PickFileOptions>(ctx, args, 0, "PickFileOptions")?;
        svc_12.pick_file_async(ctx, p0, TypedCompleter::new(done))
    })?;
    let svc_13 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_PICK_DIRECTORY_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_opt_record::<spec::PickDirectoryOptions>(ctx, args, 0, "PickDirectoryOptions")?;
        svc_13.pick_directory_async(ctx, p0, TypedCompleter::new(done))
    })?;
    let svc_14 = Rc::clone(&svc);
    method(ctx, obj, KEY_WATCH_PATH.as_str(), move |ctx, args| {
        let p0 = arg_str(ctx, args, 0)?;
        Ok(svc_14.watch_path(ctx, p0)?.encode_val(ctx))
    });
    let svc_15 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_CREATE_DIR_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_val(args, 1).map(|v| records::create_dir_options::decode_fields(ctx, v)).transpose()?;
        svc_15.create_dir_async(ctx, p0, p1, TypedCompleter::new(done))
    })?;
    let svc_16 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_DELETE_FILE_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_opt_val(args, 1).map(|v| records::delete_file_options::decode_fields(ctx, v)).transpose()?;
        svc_16.delete_file_async(ctx, p0, p1, TypedCompleter::new(done))
    })?;
    let svc_17 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_RENAME_FILE_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_str(ctx, args, 1)?;
        let p2 = arg_opt_val(args, 2).map(|v| records::rename_file_options::decode_fields(ctx, v)).transpose()?;
        svc_17.rename_file_async(ctx, p0, p1, p2, TypedCompleter::new(done))
    })?;
    let svc_18 = Rc::clone(&svc);
    async_method(ctx, obj, KEY_READ_BYTES_ASYNC.as_str(), move |ctx, args, done| {
        let p0 = arg_str(ctx, args, 0)?;
        svc_18.read_bytes_async(ctx, p0, TypedCompleter::new(done))
    })?;
    async_method(ctx, obj, KEY_SAVE_FILE_AS_ASYNC.as_str(), move |ctx, args, done| {
        check_method_half(SERVICE, KEY_SAVE_FILE_AS_ASYNC.as_str(), HALVES, HALVES_SAVE_FILE_AS_ASYNC, half)?;
        let p0 = arg_str(ctx, args, 0)?;
        let p1 = arg_bytes(ctx, args, 1)?;
        svc.save_file_as_async(ctx, p0, p1, TypedCompleter::new(done))
    })?;
    Ok(())
}
