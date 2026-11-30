//! Contract 1.15 `Workspace` filesystem mutations, bounded binary reads, and native Save-As:
//! `CreateDirAsync`, `DeleteFileAsync`, `RenameFileAsync`, `ReadBytesAsync`, `SaveFileAsAsync`.
//! Every filesystem operation enforces pre-syscall confinement (`confine_path` / `confine_parent` +
//! `pinned_local_root` + `App::persists`) and refuses root deletion or symlink escapes.

#![forbid(unsafe_code)]

use std::path::Path;
use std::rc::Rc;

use mlua::{Function, Lua, MultiValue, Table, Value};
use rune_luau::{Completer, Data, Host};

#[cfg(not(target_arch = "wasm32"))]
use super::workspace::rename_with_retry;
use super::workspace::resolve_local_workspace_root;
use super::{async_method, map};
use crate::App;
use crate::plugin_host::cx;
use crate::plugin_host::plugin::{Half, Kind};
use crate::plugin_host::vm::Vmx;

#[cfg(not(target_arch = "wasm32"))]
const MAX_READ_BYTES: u64 = 32 << 20;

pub fn build(lua: &Lua, vmx: &Rc<Vmx>, t: &Table) -> mlua::Result<()> {
    async_method(lua, vmx, t, "CreateDirAsync", "Workspace.CreateDirAsync")?;
    async_method(lua, vmx, t, "DeleteFileAsync", "Workspace.DeleteFileAsync")?;
    async_method(lua, vmx, t, "RenameFileAsync", "Workspace.RenameFileAsync")?;
    if vmx.half.kind == Kind::Window {
        async_method(lua, vmx, t, "SaveFileAsAsync", "Workspace.SaveFileAsAsync")?;
    }

    // Wrap Workspace.ReadBytesAsync so the stashed Vec<u8> returns as a native Luau `buffer`.
    let raw_read: Function = vmx.asyncs.raw_get("Workspace.ReadBytesAsync")?;
    let stash = vmx.half.bytes_stash.clone();
    let take = lua.create_function(move |lua, token: i64| {
        if token <= 0 {
            return Ok(Value::Nil);
        }
        match stash.take(token as u64) {
            Some(bytes) => Ok(Value::Buffer(lua.create_buffer(&bytes)?)),
            None => Ok(Value::Nil),
        }
    })?;
    let wrap: Function = opencode_plugin_runtime::chunk::load(
        lua,
        "local f, take = ... ; return function(_, path) local tok = f(path); if tok == nil then return nil end; return take(tok) end",
    )
    .call((raw_read, take))?;
    t.raw_set("ReadBytesAsync", wrap)
}

pub fn asyncs(host: &Host<'_>, t: &Table, half: &Rc<Half>) -> mlua::Result<()> {
    let plugin_id = half.id.clone();
    let is_window = half.kind == Kind::Window;
    let stash = half.bytes_stash.clone();
    t.raw_set(
        "Workspace.CreateDirAsync",
        host.async_function("Workspace:CreateDirAsync", create_dir)?,
    )?;
    t.raw_set(
        "Workspace.DeleteFileAsync",
        host.async_function("Workspace:DeleteFileAsync", delete_file)?,
    )?;
    t.raw_set(
        "Workspace.RenameFileAsync",
        host.async_function("Workspace:RenameFileAsync", rename_file)?,
    )?;
    t.raw_set(
        "Workspace.ReadBytesAsync",
        host.async_function("Workspace:ReadBytesAsync", move |lua, a, done| {
            read_bytes(lua, a, done, &stash)
        })?,
    )?;
    if is_window {
        t.raw_set(
            "Workspace.SaveFileAsAsync",
            host.async_function("Workspace:SaveFileAsAsync", move |lua, a, done| {
                save_file_as(lua, a, done, &plugin_id)
            })?,
        )?;
    }
    Ok(())
}

fn args<T: mlua::FromLuaMulti>(lua: &Lua, args: MultiValue) -> mlua::Result<T> {
    T::from_lua_multi(args, lua)
}

fn opt_bool(val: Value, key: &str, ty: &str) -> mlua::Result<bool> {
    match val {
        Value::Nil => Ok(false),
        Value::Table(t) => Ok(t.raw_get::<Option<bool>>(key)?.unwrap_or(false)),
        _ => Err(mlua::Error::runtime(format!("{ty}: expected table"))),
    }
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

fn create_dir(lua: &Lua, a: MultiValue, done: Completer) -> mlua::Result<()> {
    let (path, opts_val): (String, Value) = args(lua, a)?;
    let recursive = opt_bool(opts_val, "recursive", "CreateDirOptions")?;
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
        done.complete(fs_result(Err("Workspace:CreateDirAsync is not available on wasm32".into())));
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
        let (canon_root, target) = opencode_plugin_runtime::watcher::confine_path(root, trimmed, true)?;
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
        let canon_ancestor =
            std::fs::canonicalize(ancestor).map_err(|e| format!("cannot resolve ancestor directory: {e}"))?;
        if !canon_ancestor.starts_with(&canon_root) {
            return Err("directory escapes the active workspace".into());
        }
        std::fs::create_dir_all(&target).map_err(|e| format!("failed to create directory: {e}"))
    } else {
        let (_, final_target) = opencode_plugin_runtime::watcher::confine_parent(root, trimmed, true)?;
        std::fs::create_dir(&final_target).map_err(|e| format!("failed to create directory: {e}"))
    }
}

fn delete_file(lua: &Lua, a: MultiValue, done: Completer) -> mlua::Result<()> {
    let (path, opts_val): (String, Value) = args(lua, a)?;
    let recursive = opt_bool(opts_val, "recursive", "DeleteFileOptions")?;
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
        done.complete(fs_result(Err("Workspace:DeleteFileAsync is not available on wasm32".into())));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn delete_confined(root: &str, raw_path: &str, recursive: bool) -> Result<(), String> {
    // Parent-only confinement: canonicalizes ONLY parent, never following a leaf symlink.
    let (canon_root, final_target) = opencode_plugin_runtime::watcher::confine_parent(root, raw_path, false)?;
    if final_target == canon_root {
        return Err("refusing to delete the workspace root".into());
    }
    let meta = std::fs::symlink_metadata(&final_target).map_err(|e| format!("cannot stat target: {e}"))?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileTypeExt as _;
            if ft.is_symlink_dir() {
                return std::fs::remove_dir(&final_target).map_err(|e| format!("delete failed: {e}"));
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
            std::fs::remove_dir_all(&final_target).map_err(|e| format!("recursive delete failed: {e}"))
        } else {
            std::fs::remove_dir(&final_target).map_err(|e| format!("directory delete failed: {e}"))
        }
    } else {
        std::fs::remove_file(&final_target).map_err(|e| format!("file delete failed: {e}"))
    }
}

fn rename_file(lua: &Lua, a: MultiValue, done: Completer) -> mlua::Result<()> {
    let (from, to, opts_val): (String, String, Value) = args(lua, a)?;
    let overwrite = opt_bool(opts_val, "overwrite", "RenameFileOptions")?;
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
        done.complete(fs_result(Err("Workspace:RenameFileAsync is not available on wasm32".into())));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn is_case_only_same_dir_rename(src: &Path, dst: &Path) -> bool {
    if src.parent() != dst.parent() {
        return false;
    }
    let (Some(a), Some(b)) = (src.file_name().and_then(|s| s.to_str()), dst.file_name().and_then(|s| s.to_str())) else {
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
    if !overwrite && std::fs::symlink_metadata(&dst_final).is_ok() && !is_case_only_same_dir_rename(&src_final, &dst_final) {
        return Err("destination already exists".into());
    }
    rename_with_retry(&src_final, &dst_final).map_err(|e| format!("rename failed: {e}"))
}

fn read_bytes(
    lua: &Lua,
    a: MultiValue,
    done: Completer,
    stash: &opencode_plugin_runtime::bytes::ByteStash,
) -> mlua::Result<()> {
    let (path,): (String,) = args(lua, a)?;
    let vm = lua.app_data_ref::<Rc<Vmx>>().map_or(0, |v| v.vm.get());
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
    let (canon_root, target) = opencode_plugin_runtime::watcher::confine_path(root, rel, false).ok()?;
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

fn save_file_as(lua: &Lua, a: MultiValue, done: Completer, plugin: &Rc<str>) -> mlua::Result<()> {
    let (name, content): (String, Value) = args(lua, a)?;
    let bytes = match content {
        Value::String(s) => s.as_bytes().to_vec(),
        Value::Buffer(b) => b.to_vec(),
        _ => return Err(mlua::Error::runtime("Workspace:SaveFileAsAsync expects string or buffer content")),
    };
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
