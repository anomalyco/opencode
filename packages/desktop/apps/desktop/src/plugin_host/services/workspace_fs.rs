//! `Workspace` filesystem mutations, bounded confined reads, and native Save-As:
//! `ReadFileAsync`, `CreateDirAsync`, `DeleteFileAsync`, `RenameFileAsync`, `ReadBytesAsync`,
//! `SaveFileAsAsync`. Every filesystem operation enforces pre-syscall confinement (`confine_path`
//! / `confine_parent` + `pinned_local_root` + `App::persists`) and refuses root deletion or
//! symlink escapes.

#![forbid(unsafe_code)]

use std::path::Path;
use std::rc::Rc;

#[cfg(not(target_arch = "wasm32"))]
use super::workspace::rename_with_retry;
use super::workspace::resolve_local_workspace_root;
use opencode_plugin_runtime::bindings::{
    TypedCompleter, services::workspace as binding,
};
use opencode_plugin_spec as spec;

use super::{
    Completer, Data, DirectArgs, HostCtx, JsError, JsResult, Key, Val, arg_opt_i64, arg_str,
    arg_val, async_method, bytes_of, make_bytes, map,
};
use crate::App;
use crate::plugin_host::cx;
use crate::plugin_host::plugin::Kind;
use crate::plugin_host::vm::Vmx;

#[cfg(not(target_arch = "wasm32"))]
const MAX_READ_BYTES: u64 = 32 << 20;

const READ_BYTES_JS: &str = r#"
return (function(rawRead, take) {
  return function(path) {
    return rawRead(path).then(function(tok) {
      if (tok == null) return null;
      return take(tok);
    });
  };
});
"#;

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    async_method(ctx, obj, binding::KEY_CREATE_DIR_ASYNC.as_str(), create_dir)?;
    async_method(ctx, obj, binding::KEY_DELETE_FILE_ASYNC.as_str(), delete_file)?;
    async_method(ctx, obj, binding::KEY_RENAME_FILE_ASYNC.as_str(), rename_file)?;
    if vmx.half.kind == Kind::Window {
        let plugin_id = vmx.half.id.clone();
        async_method(ctx, obj, binding::KEY_SAVE_FILE_AS_ASYNC.as_str(), move |ctx, args, done| {
            save_file_as(ctx, args, done, &plugin_id)
        })?;
    }

    // Wrap Workspace.ReadBytesAsync so the stashed Vec<u8> returns as a native JS `Uint8Array`.
    let stash = vmx.half.bytes_stash.clone();
    let v_vm = vmx.clone();
    let raw_read = opencode_plugin_runtime::js::tracked_async_fn(ctx, "Workspace.ReadBytesAsync", move |ctx, args, done| {
        read_bytes(ctx, args, done, &stash, v_vm.vm.get())
    })?;

    let stash = vmx.half.bytes_stash.clone();
    let take = ctx.new_local_fn("take_ws_bytes", move |ctx, args| {
        let token = arg_opt_i64(args, 0).map_err(|e| e.to_val(ctx))?;
        let Some(tok) = token.filter(|&t| t > 0) else {
            return Ok(Val::NULL);
        };
        match stash.take(tok as u64) {
            Some(bytes) => Ok(make_bytes(ctx, &bytes)),
            None => Ok(Val::NULL),
        }
    });
    let wrap = opencode_plugin_runtime::chunk::eval_call(
        ctx,
        "=Workspace.ReadBytesAsync",
        READ_BYTES_JS,
        &[raw_read, take],
    )?;
    ctx.obj_set(obj, binding::KEY_READ_BYTES_ASYNC, wrap);
    Ok(())
}

const KEY_RECURSIVE: Key = Key::new("recursive");
const KEY_OVERWRITE: Key = Key::new("overwrite");

fn opt_bool(ctx: &HostCtx<'_>, val: Val, key: Key, ty: &str) -> JsResult<bool> {
    if val.is_nullish() {
        return Ok(false);
    }
    if !ctx.is_object(val) {
        return Err(JsError::runtime(format!("{ty}: expected object")));
    }
    Ok(ctx.obj_get(val, key).and_then(Val::as_bool).unwrap_or(false))
}

fn fs_result(res: Result<(), String>) -> Data {
    match res {
        Ok(()) => map([("ok", Data::Bool(true))]),
        Err(e) => map([("ok", Data::Bool(false)), ("error", Data::String(e))]),
    }
}

fn require_writable_root() -> Result<String, String> {
    let persists = cx::with_app(App::persists).unwrap_or(false);
    if !persists {
        return Err("this window does not persist workspace writes".into());
    }
    resolve_local_workspace_root()
}

fn create_dir(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let path = arg_str(ctx, args, 0)?;
    let recursive = opt_bool(ctx, arg_val(args, 1), KEY_RECURSIVE, "CreateDirOptions")?;
    let root = match require_writable_root() {
        Ok(r) => r,
        Err(e) => {
            done.complete(fs_result(Err(e)));
            return Ok(());
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    crate::plugin_host::tasks::run(move || {
        done.complete(fs_result(create_dir_confined(&root, &path, recursive)));
    });
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (path, recursive, root);
        done.complete(fs_result(Err(
            "Workspace.CreateDirAsync is not available on wasm32".into(),
        )));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn create_dir_confined(root: &str, raw_path: &str, recursive: bool) -> Result<(), String> {
    let trimmed = raw_path.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() || trimmed == "." {
        return Err("directory path must not be the workspace root".into());
    }
    if recursive {
        let (canon_root, target) =
            opencode_plugin_runtime::watcher::confine_path(root, trimmed, true)?;
        if target == canon_root {
            return Err("directory path must not be the workspace root".into());
        }
        let mut ancestor = target.as_path();
        while std::fs::symlink_metadata(ancestor).is_err() {
            let Some(p) = ancestor.parent() else {
                return Err("directory escapes the active workspace".into());
            };
            ancestor = p;
        }
        let canon_ancestor = std::fs::canonicalize(ancestor)
            .map_err(|e| format!("cannot resolve ancestor directory: {e}"))?;
        if !canon_ancestor.starts_with(&canon_root) {
            return Err("directory escapes the active workspace".into());
        }
        std::fs::create_dir_all(&target).map_err(|e| format!("failed to create directory: {e}"))
    } else {
        let (_, final_target) =
            opencode_plugin_runtime::watcher::confine_parent(root, trimmed, true)?;
        std::fs::create_dir(&final_target).map_err(|e| format!("failed to create directory: {e}"))
    }
}

fn delete_file(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let path = arg_str(ctx, args, 0)?;
    let recursive = opt_bool(ctx, arg_val(args, 1), KEY_RECURSIVE, "DeleteFileOptions")?;
    let root = match require_writable_root() {
        Ok(r) => r,
        Err(e) => {
            done.complete(fs_result(Err(e)));
            return Ok(());
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    crate::plugin_host::tasks::run(move || {
        done.complete(fs_result(delete_confined(&root, &path, recursive)));
    });
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (path, recursive, root);
        done.complete(fs_result(Err(
            "Workspace.DeleteFileAsync is not available on wasm32".into(),
        )));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn delete_confined(root: &str, raw_path: &str, recursive: bool) -> Result<(), String> {
    // Parent-only confinement: canonicalizes ONLY parent, never following a leaf symlink.
    let (canon_root, final_target) =
        opencode_plugin_runtime::watcher::confine_parent(root, raw_path, false)?;
    if final_target == canon_root {
        return Err("refusing to delete the workspace root".into());
    }
    let meta =
        std::fs::symlink_metadata(&final_target).map_err(|e| format!("cannot stat target: {e}"))?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileTypeExt as _;
            if ft.is_symlink_dir() {
                return std::fs::remove_dir(&final_target)
                    .map_err(|e| format!("delete failed: {e}"));
            }
        }
        return std::fs::remove_file(&final_target).map_err(|e| format!("delete failed: {e}"));
    }
    #[cfg(windows)]
    {
        // Windows directory junctions report is_dir() + reparse point without is_symlink(); remove_dir
        // unlinks a junction directly without traversing into its target.
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 && meta.is_dir() {
            return std::fs::remove_dir(&final_target).map_err(|e| format!("delete failed: {e}"));
        }
    }
    if meta.is_dir() {
        if recursive {
            std::fs::remove_dir_all(&final_target)
                .map_err(|e| format!("recursive delete failed: {e}"))
        } else {
            std::fs::remove_dir(&final_target)
                .map_err(|e| format!("directory delete failed: {e}"))
        }
    } else {
        std::fs::remove_file(&final_target).map_err(|e| format!("file delete failed: {e}"))
    }
}

fn rename_file(ctx: &mut HostCtx<'_>, args: DirectArgs<'_>, done: Completer) -> JsResult<()> {
    let from = arg_str(ctx, args, 0)?;
    let to = arg_str(ctx, args, 1)?;
    let overwrite = opt_bool(ctx, arg_val(args, 2), KEY_OVERWRITE, "RenameFileOptions")?;
    let root = match require_writable_root() {
        Ok(r) => r,
        Err(e) => {
            done.complete(fs_result(Err(e)));
            return Ok(());
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    crate::plugin_host::tasks::run(move || {
        done.complete(fs_result(rename_confined(&root, &from, &to, overwrite)));
    });
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (from, to, overwrite, root);
        done.complete(fs_result(Err(
            "Workspace.RenameFileAsync is not available on wasm32".into(),
        )));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn is_case_only_same_dir_rename(src: &Path, dst: &Path) -> bool {
    if src.parent() != dst.parent() {
        return false;
    }
    let (Some(a), Some(b)) =
        (src.file_name().and_then(|s| s.to_str()), dst.file_name().and_then(|s| s.to_str()))
    else {
        return false;
    };
    if a == b || !a.eq_ignore_ascii_case(b) {
        return false;
    }
    // Verify both names resolve to the exact same filesystem entry on case-insensitive volumes.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if let (Ok(ma), Ok(mb)) = (std::fs::symlink_metadata(src), std::fs::symlink_metadata(dst)) {
            return ma.dev() == mb.dev() && ma.ino() == mb.ino();
        }
        false
    }
    #[cfg(windows)]
    {
        // On Windows NTFS/ReFS (default case-insensitive), two entries in the same directory
        // differing only in ASCII case refer to the same entry when dst exists.
        true
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn rename_confined(root: &str, from: &str, to: &str, overwrite: bool) -> Result<(), String> {
    // Parent-only confinement on BOTH source and destination: never follows leaf symlinks.
    let (_, src_final) = opencode_plugin_runtime::watcher::confine_parent(root, from, false)?;
    let (_, dst_final) = opencode_plugin_runtime::watcher::confine_parent(root, to, true)?;
    if std::fs::symlink_metadata(&src_final).is_err() {
        return Err("source path does not exist".into());
    }
    if src_final == dst_final {
        return Ok(());
    }
    if !overwrite
        && std::fs::symlink_metadata(&dst_final).is_ok()
        && !is_case_only_same_dir_rename(&src_final, &dst_final)
    {
        return Err("destination already exists".into());
    }
    rename_with_retry(&src_final, &dst_final).map_err(|e| format!("rename failed: {e}"))
}

pub(super) fn read_file_spec(path: String, done: TypedCompleter<spec::ReadResult>) {
    let root = match resolve_local_workspace_root() {
        Ok(r) => r,
        Err(e) => {
            done.resolve(spec::ReadResult { text: None, error: Some(e) });
            return;
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    crate::plugin_host::tasks::run(move || {
        done.resolve(match read_bytes_confined_limit(&root, &path, MAX_READ_BYTES) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => spec::ReadResult { text: Some(text), error: None },
                Err(e) => spec::ReadResult {
                    text: None,
                    error: Some(format!("file is not valid UTF-8: {e}")),
                },
            },
            Err((_, e)) => spec::ReadResult { text: None, error: Some(e) },
        });
    });
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (path, root);
        done.resolve(spec::ReadResult {
            text: None,
            error: Some("Workspace.ReadFileAsync is not available on wasm32".into()),
        });
    }
}

fn read_bytes(
    ctx: &mut HostCtx<'_>,
    args: DirectArgs<'_>,
    done: Completer,
    stash: &opencode_plugin_runtime::bytes::ByteStash,
    vm: u64,
) -> JsResult<()> {
    let path = arg_str(ctx, args, 0)?;
    let Ok(root) = resolve_local_workspace_root() else {
        done.complete(Data::Nil);
        return Ok(());
    };
    let stash = stash.clone();
    #[cfg(not(target_arch = "wasm32"))]
    crate::plugin_host::tasks::run(move || {
        let Ok(bytes) = read_bytes_confined_limit(&root, &path, MAX_READ_BYTES) else {
            done.complete(Data::Nil);
            return;
        };
        match stash.insert(vm, bytes) {
            Some(tok) => done.complete(Data::Integer(tok as i64)),
            None => done.complete(Data::Nil),
        }
    });
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (path, vm, root, stash);
        done.complete(Data::Nil);
    }
    Ok(())
}

/// Reads a regular file strictly confined inside `root` up to `max_bytes`. Enforces pre-syscall
/// lexical validation, symlink/junction canonicalization containment, pre-open `is_file()`
/// (preventing FIFO/named-pipe stalls), post-open `fstat`, and a bounded `take` against TOCTOU
/// growth. Returns `Err((observed_size, message))` without leaking canonical host paths.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn read_bytes_confined_limit(
    root: &str,
    rel: &str,
    max_bytes: u64,
) -> Result<Vec<u8>, (u64, String)> {
    use std::io::Read as _;
    let (canon_root, target) =
        opencode_plugin_runtime::watcher::confine_path(root, rel, false).map_err(|e| (0, e))?;
    let canon =
        std::fs::canonicalize(&target).map_err(|e| (0, format!("cannot resolve file: {e}")))?;
    if !canon.starts_with(&canon_root) {
        return Err((0, "path escapes the active workspace".into()));
    }
    // Check metadata.is_file() BEFORE opening so a FIFO/named pipe cannot block forever.
    let pre_meta =
        std::fs::metadata(&canon).map_err(|e| (0, format!("cannot stat file: {e}")))?;
    if !pre_meta.is_file() {
        return Err((0, "target path is not a regular file".into()));
    }
    if pre_meta.len() > max_bytes {
        return Err((pre_meta.len(), format!("file exceeds {max_bytes} byte limit")));
    }
    let file = std::fs::File::open(&canon).map_err(|e| (0, format!("cannot open file: {e}")))?;
    let meta = file.metadata().map_err(|e| (0, format!("cannot stat file: {e}")))?;
    if !meta.is_file() {
        return Err((0, "target path is not a regular file".into()));
    }
    if meta.len() > max_bytes {
        return Err((meta.len(), format!("file exceeds {max_bytes} byte limit")));
    }
    let mut bytes = Vec::with_capacity(meta.len().min(max_bytes) as usize);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| (0, format!("cannot read file: {e}")))?;
    if bytes.len() as u64 > max_bytes {
        return Err((bytes.len() as u64, format!("file exceeds {max_bytes} byte limit")));
    }
    Ok(bytes)
}

fn save_file_as(
    ctx: &mut HostCtx<'_>,
    args: DirectArgs<'_>,
    done: Completer,
    plugin: &Rc<str>,
) -> JsResult<()> {
    let name = arg_str(ctx, args, 0)?;
    let content = arg_val(args, 1);
    let bytes = bytes_of(ctx, content).ok_or_else(|| {
        JsError::runtime("Workspace.SaveFileAsAsync expects string or Uint8Array content")
    })?;
    let persists = cx::with_app(App::persists).unwrap_or(false);
    if !persists {
        done.complete(Data::Bool(false));
        return Ok(());
    }
    let clean_name = Path::new(&name)
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty() && s != "." && s != "..")
        .unwrap_or_else(|| "download".to_owned());
    let options = rune::FileDialogOptions {
        title: opencode_i18n::t!("desktop.dialog.saveFile").to_owned(),
        file_name: Some(clean_name),
        directory: crate::dirs::downloads(),
        ..Default::default()
    };
    cx::ask(plugin, cx::Request::SaveFileAs { options, bytes, done });
    Ok(())
}
