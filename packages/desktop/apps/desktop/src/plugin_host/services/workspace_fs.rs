//! Contract 1.15 `Workspace` filesystem mutations, bounded binary reads, and native Save-As:
//! `CreateDirAsync`, `DeleteFileAsync`, `RenameFileAsync`, `ReadBytesAsync`, `SaveFileAsAsync`.
//! Every filesystem operation enforces pre-syscall confinement (`confine_path` / `confine_parent` +
//! `pinned_local_root` + `App::persists`) and refuses root deletion or symlink escapes.

#![forbid(unsafe_code)]

use std::path::Path;
use std::rc::Rc;

#[cfg(not(target_arch = "wasm32"))]
use super::workspace::rename_with_retry;
use super::workspace::resolve_local_workspace_root;
use super::{
    Completer, Data, HostCtx, JsError, JsResult, Val, arg_opt_i64, arg_str, arg_val, async_method,
    bytes_of, make_bytes, map,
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
    async_method(ctx, obj, "CreateDirAsync", create_dir)?;
    async_method(ctx, obj, "DeleteFileAsync", delete_file)?;
    async_method(ctx, obj, "RenameFileAsync", rename_file)?;
    if vmx.half.kind == Kind::Window {
        let plugin_id = vmx.half.id.clone();
        async_method(ctx, obj, "SaveFileAsAsync", move |ctx, args, done| {
            save_file_as(ctx, args, done, &plugin_id)
        })?;
    }

    // Wrap Workspace.ReadBytesAsync so the stashed Vec<u8> returns as a native JS `Uint8Array`.
    let holder = ctx.new_object(1);
    let stash = vmx.half.bytes_stash.clone();
    let v_vm = vmx.clone();
    async_method(ctx, holder, "raw", move |ctx, args, done| {
        read_bytes(ctx, args, done, &stash, v_vm.vm.get())
    })?;
    let k_raw = ctx.key("raw");
    let raw_read = ctx.obj_get(holder, k_raw).unwrap_or(Val::UNDEFINED);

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
    let k_read = ctx.key("ReadBytesAsync");
    ctx.obj_set(obj, k_read, wrap);
    Ok(())
}

fn opt_bool(ctx: &mut HostCtx<'_>, val: Val, key: &str, ty: &str) -> JsResult<bool> {
    if val.is_nullish() {
        return Ok(false);
    }
    if !ctx.is_object(val) {
        return Err(JsError::runtime(format!("{ty}: expected object")));
    }
    let k = ctx.key(key);
    Ok(ctx.obj_get(val, k).and_then(Val::as_bool).unwrap_or(false))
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

fn create_dir(ctx: &mut HostCtx<'_>, args: &[Val], done: Completer) -> JsResult<()> {
    let path = arg_str(ctx, args, 0)?;
    let recursive = opt_bool(ctx, arg_val(args, 1), "recursive", "CreateDirOptions")?;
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

fn delete_file(ctx: &mut HostCtx<'_>, args: &[Val], done: Completer) -> JsResult<()> {
    let path = arg_str(ctx, args, 0)?;
    let recursive = opt_bool(ctx, arg_val(args, 1), "recursive", "DeleteFileOptions")?;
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

fn rename_file(ctx: &mut HostCtx<'_>, args: &[Val], done: Completer) -> JsResult<()> {
    let from = arg_str(ctx, args, 0)?;
    let to = arg_str(ctx, args, 1)?;
    let overwrite = opt_bool(ctx, arg_val(args, 2), "overwrite", "RenameFileOptions")?;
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

fn read_bytes(
    ctx: &mut HostCtx<'_>,
    args: &[Val],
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
        let Some(bytes) = read_bytes_confined(&root, &path) else {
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

#[cfg(not(target_arch = "wasm32"))]
fn read_bytes_confined(root: &str, rel: &str) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let (canon_root, target) =
        opencode_plugin_runtime::watcher::confine_path(root, rel, false).ok()?;
    let canon = std::fs::canonicalize(&target).ok()?;
    if !canon.starts_with(&canon_root) {
        return None;
    }
    // Check metadata.is_file() BEFORE opening so a FIFO/named pipe cannot block forever.
    let pre_meta = std::fs::metadata(&canon).ok()?;
    if !pre_meta.is_file() || pre_meta.len() > MAX_READ_BYTES {
        return None;
    }
    let file = std::fs::File::open(&canon).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_READ_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len().min(MAX_READ_BYTES) as usize);
    file.take(MAX_READ_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_READ_BYTES {
        return None;
    }
    Some(bytes)
}

fn save_file_as(
    ctx: &mut HostCtx<'_>,
    args: &[Val],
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
