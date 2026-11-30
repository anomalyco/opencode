//! Desktop `Workspace` service parity (`1.14`): workspace-confined atomic writes, directory
//! listing, stat, file search, native file/folder pickers, and workspace-confined file watching.

use std::path::Path;
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::time::UNIX_EPOCH;

use mlua::{FromLua, Lua, MultiValue, Table, Value};
use opencode_plugin_spec as spec;
use rune_luau::{Completer, Data, Host};

use super::{async_method, map, method};
use crate::App;
use crate::plugin_host::cx;
use crate::plugin_host::plugin::{Half, Kind};
use crate::plugin_host::vm::Vmx;

#[cfg(not(target_arch = "wasm32"))]
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[cfg(not(target_arch = "wasm32"))]
const MAX_LOCAL_WALK_FILES: usize = 20_000;

#[cfg(not(target_arch = "wasm32"))]
const MAX_LIST_ENTRIES: usize = 10_000;

/// Populates the 1.14 `Workspace` methods (`WriteFileAsync`, `ListDirAsync`, `StatAsync`,
/// `SearchFilesAsync`, `PickFileAsync`, `PickDirectoryAsync`, `WatchPath`).
pub fn build(lua: &Lua, vmx: &Rc<Vmx>, t: &Table) -> mlua::Result<()> {
    async_method(lua, vmx, t, "WriteFileAsync", "Workspace.WriteFileAsync")?;
    async_method(lua, vmx, t, "ListDirAsync", "Workspace.ListDirAsync")?;
    async_method(lua, vmx, t, "StatAsync", "Workspace.StatAsync")?;
    async_method(lua, vmx, t, "SearchFilesAsync", "Workspace.SearchFilesAsync")?;
    async_method(lua, vmx, t, "PickFileAsync", "Workspace.PickFileAsync")?;
    async_method(lua, vmx, t, "PickDirectoryAsync", "Workspace.PickDirectoryAsync")?;
    let v = vmx.clone();
    method(lua, t, "WatchPath", move |lua, path: String| {
        let root = resolve_local_workspace_root()
            .map_err(|e| mlua::Error::runtime(format!("Workspace:WatchPath: {e}")))?;
        let waker = cx::with_app(|app| app.plugins.waker.clone()).flatten();
        v.half.watchers.watch(lua, v.vm.get(), &v.script_signal, waker, &root, &path)
    })
}

pub fn asyncs(host: &Host<'_>, t: &Table, half: &Rc<Half>) -> mlua::Result<()> {
    let plugin_id = half.id.clone();
    let is_window = half.kind == Kind::Window;
    t.raw_set("Workspace.WriteFileAsync", host.async_function("Workspace:WriteFileAsync", write_file)?)?;
    t.raw_set("Workspace.ListDirAsync", host.async_function("Workspace:ListDirAsync", list_dir)?)?;
    t.raw_set("Workspace.StatAsync", host.async_function("Workspace:StatAsync", stat_path)?)?;
    t.raw_set("Workspace.SearchFilesAsync", host.async_function("Workspace:SearchFilesAsync", search_files)?)?;
    let p_file = plugin_id.clone();
    t.raw_set(
        "Workspace.PickFileAsync",
        host.async_function("Workspace:PickFileAsync", move |lua, a, done| {
            pick_file(lua, a, done, &p_file, is_window)
        })?,
    )?;
    t.raw_set(
        "Workspace.PickDirectoryAsync",
        host.async_function("Workspace:PickDirectoryAsync", move |lua, a, done| {
            pick_directory(lua, a, done, &plugin_id, is_window)
        })?,
    )
}

pub fn drain(half: &Half, vm: u64) -> (Vec<(Value, Data)>, bool) {
    half.watchers.drain(vm)
}

pub fn reap(half: &Half, keep_vm: Option<u64>) {
    half.watchers.reap(keep_vm);
}

fn args<T: mlua::FromLuaMulti>(lua: &Lua, args: MultiValue) -> mlua::Result<T> {
    T::from_lua_multi(args, lua)
}

fn raw_workspace_dir(app: &App) -> String {
    let dir = app.composer_directory();
    if !dir.is_empty() {
        dir
    } else {
        app.draft_dir().to_owned()
    }
}

/// Resolves the active workspace's verified local physical root, refusing remote servers
/// (`!app.can_reveal_outside()`), `$HOME`, broad roots, and symlinked/UNC roots (matching
/// `surfaces/files/mod.rs` `pinned_local_root`).
pub(super) fn resolve_local_workspace_root() -> Result<String, String> {
    cx::with_app(|app| {
        if !app.can_reveal_outside() {
            return Err("local filesystem access is unavailable for remote workspaces".into());
        }
        let dir = raw_workspace_dir(app);
        if dir.is_empty() {
            return Err("no active workspace directory".into());
        }
        app.pinned_local_root(&dir)
            .ok_or_else(|| "active workspace root is not a confined local directory".to_owned())
    })
    .unwrap_or_else(|| Err("no active window".into()))
}

fn write_file(lua: &Lua, a: MultiValue, done: Completer) -> mlua::Result<()> {
    let (path, content, opts_val): (String, Value, Value) = args(lua, a)?;
    let bytes = match content {
        Value::String(s) => s.as_bytes().to_vec(),
        Value::Buffer(b) => b.to_vec(),
        _ => return Err(mlua::Error::runtime("Workspace:WriteFileAsync expects string or buffer content")),
    };
    let opts: spec::WriteFileOptions = if opts_val.is_nil() {
        spec::WriteFileOptions::default()
    } else {
        Data::from_lua(opts_val, lua)?
            .decode()
            .map_err(|e| mlua::Error::runtime(format!("WriteFileOptions: {e}")))?
    };
    let create_dirs = opts.create_dirs == Some(true);
    let persists = cx::with_app(App::persists).unwrap_or(false);
    if !persists {
        done.complete(map([("ok", Data::Bool(false)), ("error", Data::String("this window does not persist workspace writes".into()))]));
        return Ok(());
    }
    let root = match resolve_local_workspace_root() {
        Ok(r) => r,
        Err(e) => {
            done.complete(map([("ok", Data::Bool(false)), ("error", Data::String(e))]));
            return Ok(());
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    crate::plugin_host::tasks::run(move || {
        let res = write_confined_atomic(&root, &path, &bytes, create_dirs);
        done.complete(match res {
            Ok(()) => map([("ok", Data::Bool(true))]),
            Err(e) => map([("ok", Data::Bool(false)), ("error", Data::String(e))]),
        });
    });
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (path, bytes, create_dirs, root);
        done.complete(map([("ok", Data::Bool(false)), ("error", Data::String("Workspace:WriteFileAsync is not available on wasm32".into()))]));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn write_confined_atomic(root: &str, path: &str, bytes: &[u8], create_dirs: bool) -> Result<(), String> {
    use std::io::Write as _;
    let (canon_root, target) = opencode_plugin_runtime::watcher::confine_path(root, path, true)?;
    if target == canon_root || target.is_dir() {
        return Err("target path is a directory".into());
    }
    let parent = target
        .parent()
        .filter(|p| p.starts_with(&canon_root))
        .ok_or_else(|| "target parent escapes the active workspace".to_owned())?;
    if !parent.exists() {
        if !create_dirs {
            return Err("parent directory does not exist".into());
        }
        std::fs::create_dir_all(parent).map_err(|e| format!("failed to create directories: {e}"))?;
    }
    let canon_parent = std::fs::canonicalize(parent).map_err(|e| format!("cannot resolve parent directory: {e}"))?;
    if !canon_parent.starts_with(&canon_root) {
        return Err("parent directory escapes the active workspace".into());
    }
    let file_name = target.file_name().ok_or_else(|| "invalid file path".to_owned())?;
    let final_target = canon_parent.join(file_name);
    if std::fs::symlink_metadata(&final_target).is_ok_and(|m| m.file_type().is_symlink()) {
        let canon_link = std::fs::canonicalize(&final_target).map_err(|e| format!("cannot resolve symlink target: {e}"))?;
        if !canon_link.starts_with(&canon_root) {
            return Err("target symlink escapes the active workspace".into());
        }
    }
    let existing_perms = std::fs::metadata(&final_target).ok().map(|m| m.permissions());
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = canon_parent.join(format!(".opencode-tmp-{}-{seq}.tmp", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|e| format!("failed to create temp file: {e}"))?;
    let write_res = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(e) = write_res {
        std::fs::remove_file(&tmp_path).ok();
        return Err(format!("write failed: {e}"));
    }
    if let Some(perms) = existing_perms {
        std::fs::set_permissions(&tmp_path, perms).ok();
    }
    if let Err(e) = rename_with_retry(&tmp_path, &final_target) {
        std::fs::remove_file(&tmp_path).ok();
        return Err(format!("atomic rename failed: {e}"));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn rename_with_retry(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        const DELAYS_MS: [u64; 2] = [15, 40];
        for (attempt, delay) in DELAYS_MS.iter().enumerate() {
            match std::fs::rename(src, dst) {
                Ok(()) => return Ok(()),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::PermissionDenied) || matches!(e.raw_os_error(), Some(5 | 32)) => {
                    let _ = attempt;
                    std::thread::sleep(std::time::Duration::from_millis(*delay));
                }
                Err(e) => return Err(e),
            }
        }
    }
    std::fs::rename(src, dst)
}

fn list_dir(lua: &Lua, a: MultiValue, done: Completer) -> mlua::Result<()> {
    let (path,): (Option<String>,) = args(lua, a)?;
    let rel = path.unwrap_or_default();
    let Ok(root) = resolve_local_workspace_root() else {
        done.complete(Data::List(Vec::new()));
        return Ok(());
    };
    #[cfg(not(target_arch = "wasm32"))]
    crate::plugin_host::tasks::run(move || {
        done.complete(Data::List(list_dir_confined(&root, &rel)));
    });
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (rel, root);
        done.complete(Data::List(Vec::new()));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn list_dir_confined(root: &str, rel: &str) -> Vec<Data> {
    let Ok((canon_root, target)) = opencode_plugin_runtime::watcher::confine_path(root, rel, false) else {
        return Vec::new();
    };
    let Some(dir_rel) = opencode_plugin_runtime::watcher::relative_slash(&canon_root, &target) else {
        return Vec::new();
    };
    let Ok(read_dir) = std::fs::read_dir(&target) else {
        return Vec::new();
    };
    let mut rows: Vec<(bool, String, Data)> = Vec::new();
    for entry in read_dir.flatten() {
        if rows.len() >= MAX_LIST_ENTRIES {
            break;
        }
        let path = entry.path();
        let Ok(canon) = std::fs::canonicalize(&path) else { continue };
        if !canon.starts_with(&canon_root) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&canon) else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        // Report path relative to the listed directory, not an internal symlink's target.
        let rel_path = if dir_rel.is_empty() { name.clone() } else { format!("{dir_rel}/{name}") };
        let is_dir = meta.is_dir();
        let size = if is_dir { 0.0 } else { meta.len() as f64 };
        let modified = mtime_ms(&meta);
        let item = map([
            ("name", Data::String(name.clone())),
            ("path", Data::String(rel_path)),
            ("isDir", Data::Bool(is_dir)),
            ("size", Data::Number(size)),
            ("modified", Data::Number(modified)),
        ]);
        rows.push((!is_dir, name.to_ascii_lowercase(), item));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    rows.into_iter().map(|(_, _, item)| item).collect()
}

fn stat_path(lua: &Lua, a: MultiValue, done: Completer) -> mlua::Result<()> {
    let (path,): (String,) = args(lua, a)?;
    let Ok(root) = resolve_local_workspace_root() else {
        done.complete(missing_stat());
        return Ok(());
    };
    #[cfg(not(target_arch = "wasm32"))]
    crate::plugin_host::tasks::run(move || {
        done.complete(stat_confined(&root, &path));
    });
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (path, root);
        done.complete(missing_stat());
    }
    Ok(())
}

fn missing_stat() -> Data {
    map([
        ("exists", Data::Bool(false)),
        ("isDir", Data::Bool(false)),
        ("size", Data::Number(0.0)),
        ("modified", Data::Number(0.0)),
    ])
}

#[cfg(not(target_arch = "wasm32"))]
fn stat_confined(root: &str, rel: &str) -> Data {
    let Ok((canon_root, target)) = opencode_plugin_runtime::watcher::confine_path(root, rel, false) else {
        return missing_stat();
    };
    let Ok(canon) = std::fs::canonicalize(&target) else {
        return missing_stat();
    };
    if !canon.starts_with(&canon_root) {
        return missing_stat();
    }
    let Ok(meta) = std::fs::metadata(&canon) else {
        return missing_stat();
    };
    let is_dir = meta.is_dir();
    map([
        ("exists", Data::Bool(true)),
        ("isDir", Data::Bool(is_dir)),
        ("size", Data::Number(if is_dir { 0.0 } else { meta.len() as f64 })),
        ("modified", Data::Number(mtime_ms(&meta))),
    ])
}

#[cfg(not(target_arch = "wasm32"))]
fn mtime_ms(meta: &std::fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

/// Server file search distinguishing HTTP failure (`None`) from legitimate 0 matches (`Some([])`).
fn try_live_find(server: &opencode_kit::client::Server, directory: &str, query: &str, limit: usize) -> Option<Vec<String>> {
    let url = format!(
        "/api/fs/find?location%5Bdirectory%5D={}&query={}&type=file&limit={limit}",
        opencode_search::query::percent_encode(directory),
        opencode_search::query::percent_encode(query)
    );
    let v = server.get(&url).ok()?;
    let arr = v["data"].as_array().or_else(|| v.as_array())?;
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for item in arr {
        if item["type"].as_str() == Some("directory") {
            continue;
        }
        let Some(raw) = item["path"].as_str().or_else(|| item.as_str()) else {
            continue;
        };
        let norm = crate::files::data::normalize_path(raw);
        if !norm.is_empty() && seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    Some(out)
}

fn search_files(lua: &Lua, a: MultiValue, done: Completer) -> mlua::Result<()> {
    let (query, opts_val): (String, Value) = args(lua, a)?;
    let opts: spec::SearchFilesOptions = if opts_val.is_nil() {
        spec::SearchFilesOptions::default()
    } else {
        Data::from_lua(opts_val, lua)?
            .decode()
            .map_err(|e| mlua::Error::runtime(format!("SearchFilesOptions: {e}")))?
    };
    let limit = opts.limit.unwrap_or(100).clamp(1, 1000) as usize;
    let local_root = resolve_local_workspace_root().ok();
    let mut done = Some(done);
    cx::with_app(|app| {
        if !app.live() {
            return;
        }
        let server_dir = raw_workspace_dir(app);
        if server_dir.is_empty() {
            return;
        }
        let Some(done) = done.take() else { return };
        let fallback_root = local_root.clone();
        let query_live = query.clone();
        app.job(move |srv| {
            let found = match try_live_find(srv, &server_dir, &query_live, limit) {
                Some(list) => list,
                None => {
                    #[cfg(not(target_arch = "wasm32"))]
                    { fallback_root.as_deref().map_or_else(Vec::new, |r| search_local_workspace(r, &query_live, limit)) }
                    #[cfg(target_arch = "wasm32")]
                    { let _ = fallback_root; Vec::new() }
                }
            };
            done.complete(Data::List(found.into_iter().map(Data::String).collect()));
            Box::new(|_: &mut App, _: &mut rune::Tx| {}) as crate::jobs::Apply
        });
    });
    if let Some(done) = done {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(root) = local_root {
            crate::plugin_host::tasks::run(move || {
                let found = search_local_workspace(&root, &query, limit);
                done.complete(Data::List(found.into_iter().map(Data::String).collect()));
            });
        } else {
            done.complete(Data::List(Vec::new()));
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = local_root;
            done.complete(Data::List(Vec::new()));
        }
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn search_local_workspace(root: &str, query: &str, limit: usize) -> Vec<String> {
    let Ok((canon_root, _)) = opencode_plugin_runtime::watcher::confine_path(root, "", false) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    let mut stack = vec![canon_root.clone()];
    while let Some(dir) = stack.pop() {
        if files.len() >= MAX_LOCAL_WALK_FILES {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            if files.len() >= MAX_LOCAL_WALK_FILES {
                break;
            }
            let name = entry.file_name();
            let name_s = name.to_string_lossy();
            if matches!(name_s.as_ref(), ".git" | "node_modules" | "target" | ".hg" | ".svn") {
                continue;
            }
            let path = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file()
                && let Some(rel) = opencode_plugin_runtime::watcher::relative_slash(&canon_root, &path)
            {
                files.push(rel);
            }
        }
    }
    let q = query.trim();
    if q.is_empty() {
        files.sort();
        files.truncate(limit);
        return files;
    }
    let mut ranked = opencode_search::file_rank::rank_file_query_with(&files, q, rune::text::compare_names);
    ranked.truncate(limit);
    ranked
}

fn pick_file(lua: &Lua, a: MultiValue, done: Completer, plugin: &Rc<str>, is_window: bool) -> mlua::Result<()> {
    if !is_window {
        done.complete(Data::Nil);
        return Ok(());
    }
    let (opts_val,): (Value,) = args(lua, a)?;
    let opts: spec::PickFileOptions = if opts_val.is_nil() {
        spec::PickFileOptions::default()
    } else {
        Data::from_lua(opts_val, lua)?
            .decode()
            .map_err(|e| mlua::Error::runtime(format!("PickFileOptions: {e}")))?
    };
    let root = resolve_local_workspace_root().ok();
    let mut dialog = rune::FileDialogOptions {
        title: opts.title.unwrap_or_default(),
        directory: root.as_deref().map(|r| Path::new(r).to_path_buf()),
        ..Default::default()
    };
    if let Some(exts) = opts.extensions {
        let clean: Vec<String> = exts
            .into_iter()
            .map(|e| e.trim().trim_start_matches('.').to_owned())
            .filter(|e| !e.is_empty())
            .collect();
        if !clean.is_empty() {
            dialog.filters.push(("Files".into(), clean));
        }
    }
    cx::ask(plugin, cx::Request::PickFile { options: dialog, multiple: opts.multiple == Some(true), done });
    Ok(())
}

fn pick_directory(lua: &Lua, a: MultiValue, done: Completer, plugin: &Rc<str>, is_window: bool) -> mlua::Result<()> {
    if !is_window {
        done.complete(Data::Nil);
        return Ok(());
    }
    let (opts_val,): (Value,) = args(lua, a)?;
    let opts: spec::PickDirectoryOptions = if opts_val.is_nil() {
        spec::PickDirectoryOptions::default()
    } else {
        Data::from_lua(opts_val, lua)?
            .decode()
            .map_err(|e| mlua::Error::runtime(format!("PickDirectoryOptions: {e}")))?
    };
    let root = resolve_local_workspace_root().ok();
    let dialog = rune::FileDialogOptions {
        title: opts.title.unwrap_or_default(),
        directory: root.as_deref().map(|r| Path::new(r).to_path_buf()),
        ..Default::default()
    };
    cx::ask(plugin, cx::Request::PickDirectory { options: dialog, done });
    Ok(())
}
