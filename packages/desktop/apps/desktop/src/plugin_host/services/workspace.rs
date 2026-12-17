//! Desktop `Workspace` service parity (`1.14`): workspace-confined atomic writes, directory
//! listing, stat, file search, native file/folder pickers, and workspace-confined file watching.

use std::path::Path;
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::time::UNIX_EPOCH;

use opencode_plugin_runtime::bindings::{
    Bytes, EncodeData, Encoded, HostHandle, TypedCompleter, services::workspace as binding,
};
use opencode_plugin_spec as spec;

use super::{Data, HostCtx, JsError, JsResult, JsVal, Val, lazy_signals, spec_half};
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

struct WorkspaceHost {
    vmx: Rc<Vmx>,
}

impl WorkspaceHost {
    #[inline]
    fn is_window(&self) -> bool {
        self.vmx.half.kind == Kind::Window
    }
}

impl binding::Service for WorkspaceHost {
    fn read_file_async(&self, _ctx: &mut HostCtx<'_>, path: String, done: TypedCompleter<spec::ReadResult>) -> JsResult<()> {
        super::workspace_fs::read_file_spec(path, done);
        Ok(())
    }

    fn save_download_async(&self, _ctx: &mut HostCtx<'_>, name: String, content: String, done: TypedCompleter<spec::SaveResult>) -> JsResult<()> {
        self.vmx.half.require(spec::Capability::WorkspaceWrite, "Workspace.SaveDownloadAsync")?;
        super::net::save_download_spec(name, content, done);
        Ok(())
    }

    fn open_document(&self, ctx: &mut HostCtx<'_>, path: String) -> JsResult<HostHandle<spec::CodeDocument>> {
        super::super::native::files::open_document_spec(ctx, path).map(HostHandle::new)
    }

    fn open_tree(&self, ctx: &mut HostCtx<'_>, directory: String) -> JsResult<HostHandle<spec::FileTreeModel>> {
        super::super::native::files::open_tree_spec(ctx, directory).map(HostHandle::new)
    }

    fn open_in_apps(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Vec<spec::OpenInApp>>> {
        super::net::open_in_apps().map(Into::into)
    }

    fn open_in(&self, _ctx: &mut HostCtx<'_>, app_id: String, path: String) -> JsResult<()> {
        self.vmx.half.require(spec::Capability::WorkspaceWrite, "Workspace.OpenIn")?;
        cx::ask(&self.vmx.half.id, cx::Request::OpenIn { app: app_id, path });
        Ok(())
    }

    fn relative(&self, _ctx: &mut HostCtx<'_>, path: String, directory: String) -> JsResult<Option<String>> {
        super::net::relative_path(path, directory)
    }

    fn open_file(&self, ctx: &mut HostCtx<'_>, session_id: String, path: String, options: Option<spec::OpenFileOptions>) -> JsResult<()> {
        super::super::native::files::open_file_spec(ctx, session_id, path, options)
    }

    fn list_dir_async(&self, _ctx: &mut HostCtx<'_>, path: Option<String>, done: TypedCompleter<Vec<spec::DirEntry>>) -> JsResult<()> {
        list_dir(path.unwrap_or_default(), done);
        Ok(())
    }

    fn stat_async(&self, _ctx: &mut HostCtx<'_>, path: String, done: TypedCompleter<spec::StatResult>) -> JsResult<()> {
        stat_path(path, done);
        Ok(())
    }

    fn search_files_async(&self, _ctx: &mut HostCtx<'_>, query: String, opts: Option<spec::SearchFilesOptions>, done: TypedCompleter<Vec<String>>) -> JsResult<()> {
        search_files(query, opts.unwrap_or_default(), done);
        Ok(())
    }

    fn pick_file_async(&self, _ctx: &mut HostCtx<'_>, opts: Option<spec::PickFileOptions>, done: TypedCompleter<Option<Vec<String>>>) -> JsResult<()> {
        pick_file(opts.unwrap_or_default(), done, &self.vmx.half.id, self.is_window());
        Ok(())
    }

    fn write_file_async(&self, _ctx: &mut HostCtx<'_>, path: String, content: Vec<u8>, opts: Option<spec::WriteFileOptions>, done: TypedCompleter<spec::WriteFileResult>) -> JsResult<()> {
        self.vmx.half.require(spec::Capability::WorkspaceWrite, "Workspace.WriteFileAsync")?;
        write_file(path, content, opts.unwrap_or_default(), done);
        Ok(())
    }

    fn pick_directory_async(&self, _ctx: &mut HostCtx<'_>, opts: Option<spec::PickDirectoryOptions>, done: TypedCompleter<Option<String>>) -> JsResult<()> {
        pick_directory(opts.unwrap_or_default(), done, &self.vmx.half.id, self.is_window());
        Ok(())
    }

    fn watch_path(&self, ctx: &mut HostCtx<'_>, path: String) -> JsResult<HostHandle<spec::WatchHandle>> {
        let root = resolve_local_workspace_root()
            .map_err(|e| JsError::runtime(format!("Workspace.WatchPath: {e}")))?;
        let waker = cx::with_app(|app| app.plugins.waker.clone()).flatten();
        self.vmx
            .half
            .watchers
            .watch(ctx, self.vmx.vm.get(), &self.vmx.script_signal, waker, &root, &path)
            .map(HostHandle::new)
    }

    fn create_dir_async(&self, _ctx: &mut HostCtx<'_>, path: String, opts: Option<spec::CreateDirOptions>, done: TypedCompleter<spec::WriteFileResult>) -> JsResult<()> {
        self.vmx.half.require(spec::Capability::WorkspaceWrite, "Workspace.CreateDirAsync")?;
        super::workspace_fs::create_dir_spec(&self.vmx.half, path, opts.and_then(|o| o.recursive) == Some(true), done);
        Ok(())
    }

    fn delete_file_async(&self, _ctx: &mut HostCtx<'_>, path: String, opts: Option<spec::DeleteFileOptions>, done: TypedCompleter<spec::WriteFileResult>) -> JsResult<()> {
        self.vmx.half.require(spec::Capability::WorkspaceWrite, "Workspace.DeleteFileAsync")?;
        super::workspace_fs::delete_file_spec(&self.vmx.half, path, opts.and_then(|o| o.recursive) == Some(true), done);
        Ok(())
    }

    fn rename_file_async(&self, _ctx: &mut HostCtx<'_>, from: String, to: String, opts: Option<spec::RenameFileOptions>, done: TypedCompleter<spec::WriteFileResult>) -> JsResult<()> {
        self.vmx.half.require(spec::Capability::WorkspaceWrite, "Workspace.RenameFileAsync")?;
        super::workspace_fs::rename_file_spec(&self.vmx.half, from, to, opts.and_then(|o| o.overwrite) == Some(true), done);
        Ok(())
    }

    fn read_bytes_async(&self, _ctx: &mut HostCtx<'_>, path: String, done: TypedCompleter<Option<Bytes>>) -> JsResult<()> {
        super::workspace_fs::read_bytes_spec(path, done);
        Ok(())
    }

    fn save_file_as_async(&self, _ctx: &mut HostCtx<'_>, name: String, content: Vec<u8>, done: TypedCompleter<bool>) -> JsResult<()> {
        self.vmx.half.require(spec::Capability::WorkspaceWrite, "Workspace.SaveFileAsAsync")?;
        super::workspace_fs::save_file_as_spec(&self.vmx.half, name, content, done);
        Ok(())
    }
}

/// Registers all contract-bound `Workspace` methods and lazy signals (`FileChanged`, `Removed`).
pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(WorkspaceHost { vmx: vmx.clone() }))?;
    lazy_signals(ctx, vmx, obj, binding::SERVICE, binding::SIGNALS)
}

pub fn drain(half: &Half, vm: u64) -> (Vec<(JsVal, Data)>, bool) {
    half.watchers.drain(vm)
}

pub fn reap(half: &Half, keep_vm: Option<u64>) {
    half.watchers.reap(keep_vm);
}

pub(super) fn raw_workspace_dir(app: &App) -> String {
    use crate::servers::runtime::{active, same_peer_key as same};
    match &*app.route {
        crate::Route::Session { server, id } if !app.live() || same(server, active(app)) => app.session_untracked(id)
            .map(|s| s.directory.as_str()).filter(|d| !d.is_empty())
            .or_else(|| app.tabs.iter().find(|t| !t.is_draft() && same(&t.server, server) && t.id == *id).map(|t| t.directory.as_str()))
            .unwrap_or_default().to_owned(),
        crate::Route::Draft(id) => app.tabs.iter().find(|t| t.is_draft() && t.id == *id)
            .map_or_else(|| app.draft_dir().to_owned(), |t| if !app.live() || same(&t.server, active(app)) { t.directory.clone() } else { String::new() }),
        crate::Route::Session { .. } | crate::Route::Home | crate::Route::Automations => String::new(),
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

fn write_err(msg: impl Into<String>) -> spec::WriteFileResult {
    spec::WriteFileResult { ok: false, error: Some(msg.into()) }
}

fn run_confined<T: EncodeData + Send + 'static>(
    done: TypedCompleter<T>,
    fallback: impl FnOnce() -> T,
    #[cfg_attr(target_arch = "wasm32", allow(unused_variables))]
    work: impl FnOnce(String) -> T + Send + 'static,
) {
    let Ok(root) = resolve_local_workspace_root() else {
        done.resolve(fallback());
        return;
    };
    #[cfg(not(target_arch = "wasm32"))]
    crate::plugin_host::tasks::run(move || done.resolve(work(root)));
    #[cfg(target_arch = "wasm32")]
    {
        let _ = root;
        done.resolve(fallback());
    }
}

fn write_file(
    path: String,
    bytes: Vec<u8>,
    opts: spec::WriteFileOptions,
    done: TypedCompleter<spec::WriteFileResult>,
) {
    let create_dirs = opts.create_dirs == Some(true);
    if !cx::with_app(App::persists).unwrap_or(false) {
        done.resolve(write_err("this window does not persist workspace writes"));
        return;
    }
    let root = match resolve_local_workspace_root() {
        Ok(r) => r,
        Err(e) => {
            done.resolve(write_err(e));
            return;
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    crate::plugin_host::tasks::run(move || {
        done.resolve(match write_confined_atomic(&root, &path, &bytes, create_dirs) {
            Ok(()) => spec::WriteFileResult { ok: true, error: None },
            Err(e) => write_err(e),
        });
    });
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (path, bytes, create_dirs, root);
        done.resolve(write_err("Workspace.WriteFileAsync is not available on wasm32"));
    }
}

#[cfg(not(target_arch = "wasm32"))]
const MAX_SYMLINK_HOPS: usize = 16;

#[cfg(not(target_arch = "wasm32"))]
fn resolve_symlink_hop(
    canon_root: &Path,
    canon_parent: &Path,
    link: &Path,
) -> Result<std::path::PathBuf, String> {
    #[cfg(windows)]
    let strip = |p: &Path| {
        p.to_string_lossy().strip_prefix(r"\\?\").map(std::path::PathBuf::from).unwrap_or_else(|| p.to_path_buf())
    };
    #[cfg(not(windows))]
    let strip = |p: &Path| p.to_path_buf();
    let lex_root = opencode_plugin_runtime::watcher::normalize_lexical(&strip(canon_root))?;
    let joined = if link.is_absolute() { link.to_path_buf() } else { strip(canon_parent).join(link) };
    let norm = opencode_plugin_runtime::watcher::normalize_lexical(&joined)?;
    #[cfg(windows)]
    let inside = {
        let mut pc = norm.components();
        lex_root.components().all(|rc| {
            pc.next().is_some_and(|p| p.as_os_str().to_string_lossy().eq_ignore_ascii_case(&rc.as_os_str().to_string_lossy()))
        })
    };
    #[cfg(not(windows))]
    let inside = norm.starts_with(&lex_root);
    if !inside {
        return Err("target symlink escapes the active workspace".into());
    }
    let rel: std::path::PathBuf = norm.components().skip(lex_root.components().count()).collect();
    if rel.as_os_str().is_empty() {
        return Err("target path is a directory".into());
    }
    let next = canon_root.join(rel);
    (next != canon_root && next.starts_with(canon_root))
        .then_some(next)
        .ok_or_else(|| "target symlink escapes the active workspace".into())
}

#[cfg(not(target_arch = "wasm32"))]
fn ensure_confined_parent(canon_root: &Path, dir: &Path, create_dirs: bool) -> Result<std::path::PathBuf, String> {
    if !dir.starts_with(canon_root) {
        return Err("parent directory escapes the active workspace".into());
    }
    match std::fs::canonicalize(dir) {
        Ok(canon) if !canon.starts_with(canon_root) => Err("parent directory escapes the active workspace".into()),
        Ok(canon) if !std::fs::metadata(&canon).is_ok_and(|m| m.is_dir()) => Err("parent path is not a directory".into()),
        Ok(canon) => Ok(canon),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if !create_dirs {
                return Err("parent directory does not exist".into());
            }
            let (mut anc, mut missing) = (dir, Vec::new());
            while std::fs::symlink_metadata(anc).is_err() {
                missing.push(anc.file_name().ok_or("parent directory escapes the active workspace")?.to_os_string());
                anc = anc.parent().ok_or("parent directory escapes the active workspace")?;
            }
            let mut to_create = std::fs::canonicalize(anc).map_err(|e| io_fail("cannot resolve parent directory", &e))?;
            if !to_create.starts_with(canon_root) {
                return Err("parent directory escapes the active workspace".into());
            }
            for part in missing.into_iter().rev() {
                to_create.push(part);
            }
            if !to_create.starts_with(canon_root) {
                return Err("parent directory escapes the active workspace".into());
            }
            std::fs::create_dir_all(&to_create).map_err(|e| io_fail("failed to create directories", &e))?;
            let canon = std::fs::canonicalize(&to_create).map_err(|e| io_fail("cannot resolve parent directory", &e))?;
            canon.starts_with(canon_root).then_some(canon).ok_or_else(|| "parent directory escapes the active workspace".into())
        }
        Err(e) => Err(io_fail("cannot resolve parent directory", &e)),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_write_target(
    canon_root: &Path,
    mut current: std::path::PathBuf,
    create_dirs: bool,
) -> Result<(std::path::PathBuf, std::path::PathBuf, Option<std::fs::Permissions>), String> {
    for hop in 0..=MAX_SYMLINK_HOPS {
        if current == canon_root || !current.starts_with(canon_root) {
            return Err("target path escapes the active workspace".into());
        }
        let parent = current.parent().filter(|p| p.starts_with(canon_root)).ok_or("target parent escapes the active workspace")?;
        let leaf = current.file_name().ok_or("invalid file path")?.to_os_string();
        let canon_parent = ensure_confined_parent(canon_root, parent, create_dirs)?;
        let candidate = canon_parent.join(&leaf);
        if candidate == canon_root || !candidate.starts_with(canon_root) {
            return Err("target path escapes the active workspace".into());
        }
        match std::fs::symlink_metadata(&candidate) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((canon_parent, candidate, None)),
            Err(e) => return Err(io_fail("cannot inspect target path", &e)),
            Ok(meta) if !meta.file_type().is_symlink() => {
                if meta.is_dir() {
                    return Err("target path is a directory".into());
                }
                return Ok((canon_parent, candidate, Some(meta.permissions())));
            }
            Ok(_) if hop == MAX_SYMLINK_HOPS => return Err("symlink resolution exceeded hop limit".into()),
            Ok(_) => match std::fs::canonicalize(&candidate) {
                Ok(canon_target) => {
                    if !canon_target.starts_with(canon_root) || canon_target == canon_root {
                        return Err("target symlink escapes the active workspace".into());
                    }
                    let meta = std::fs::metadata(&canon_target).map_err(|e| io_fail("cannot inspect symlink target", &e))?;
                    if meta.is_dir() {
                        return Err("target path is a directory".into());
                    }
                    let t_parent = canon_target.parent().ok_or("target symlink escapes the active workspace")?;
                    let t_leaf = canon_target.file_name().ok_or("invalid symlink target path")?;
                    let canon_write_parent = std::fs::canonicalize(t_parent).map_err(|e| io_fail("cannot resolve symlink target parent", &e))?;
                    let resolved = canon_write_parent.join(t_leaf);
                    if !canon_write_parent.starts_with(canon_root) || resolved == canon_root || !resolved.starts_with(canon_root) {
                        return Err("target symlink escapes the active workspace".into());
                    }
                    return Ok((canon_write_parent, resolved, Some(meta.permissions())));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let link_target = std::fs::read_link(&candidate).map_err(|e| io_fail("cannot read symlink target", &e))?;
                    let link_str = link_target.to_str().ok_or("symlink target is not valid UTF-8")?;
                    opencode_plugin_runtime::watcher::validate_raw_path(link_str, true)?;
                    current = resolve_symlink_hop(canon_root, &canon_parent, &link_target)?;
                }
                Err(e) => return Err(io_fail("cannot resolve symlink target", &e)),
            },
        }
    }
    Err("symlink resolution exceeded hop limit".into())
}

#[cfg(not(target_arch = "wasm32"))]
fn write_confined_atomic(root: &str, path: &str, bytes: &[u8], create_dirs: bool) -> Result<(), String> {
    use std::io::Write as _;
    opencode_plugin_runtime::watcher::validate_raw_path(path.trim(), true)?;
    let (canon_root, initial_target) = opencode_plugin_runtime::watcher::confine_parent(root, path, true)
        .or_else(|_| opencode_plugin_runtime::watcher::confine_path(root, path, true))?;
    let (canon_write_parent, final_target, existing_perms) = resolve_write_target(&canon_root, initial_target, create_dirs)?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = canon_write_parent.join(format!(".opencode-tmp-{}-{seq}.tmp", std::process::id()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    if existing_perms.is_some() {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp_path).map_err(|e| io_fail("failed to create temp file", &e))?;
    let write_res = (|| -> std::io::Result<()> {
        #[cfg(unix)]
        if let Some(perms) = existing_perms.as_ref() {
            file.set_permissions(perms.clone()).ok();
        }
        file.write_all(bytes)?;
        file.sync_all()
    })();
    drop(file);
    if let Err(e) = write_res {
        std::fs::remove_file(&tmp_path).ok();
        return Err(format!("write failed: {e}"));
    }
    #[cfg(not(unix))]
    if let Some(perms) = existing_perms {
        std::fs::set_permissions(&tmp_path, perms).ok();
    }
    if let Err(e) = rename_with_retry(&tmp_path, &final_target) {
        #[cfg(windows)]
        if let Ok(mut p) = std::fs::metadata(&tmp_path).map(|m| m.permissions())
            && p.readonly()
        {
            p.set_readonly(false);
            std::fs::set_permissions(&tmp_path, p).ok();
        }
        std::fs::remove_file(&tmp_path).ok();
        return Err(format!("atomic rename failed: {e}"));
    }
    Ok(())
}

/// `<what>: <error>` for a failed step of [`write_confined_atomic`], kept off its happy path.
#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn io_fail(what: &str, e: &std::io::Error) -> String {
    format!("{what}: {e}")
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn rename_with_retry(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        const DELAYS_MS: [u64; 2] = [15, 40];
        for delay in DELAYS_MS {
            match std::fs::rename(src, dst) {
                Ok(()) => return Ok(()),
                Err(e)
                    if matches!(e.kind(), std::io::ErrorKind::PermissionDenied)
                        || matches!(e.raw_os_error(), Some(5 | 32)) =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(delay));
                }
                Err(e) => return Err(e),
            }
        }
    }
    std::fs::rename(src, dst)
}

#[cfg(not(target_arch = "wasm32"))]
fn confined_meta(canon_root: &Path, path: &Path) -> Option<std::fs::Metadata> {
    let canon = std::fs::canonicalize(path).ok()?;
    canon.starts_with(canon_root).then(|| std::fs::metadata(&canon).ok()).flatten()
}

/// Fast-path directory-entry metadata for an already-canonicalized parent inside `canon_root`:
/// avoids per-entry `canonicalize` + `stat` syscalls on regular files and directories while
/// falling back to `confined_meta` for symlinks and Windows reparse points/junctions.
#[cfg(not(target_arch = "wasm32"))]
fn confined_entry_meta(canon_root: &Path, entry: &std::fs::DirEntry) -> Option<std::fs::Metadata> {
    let ft = entry.file_type().ok()?;
    if ft.is_symlink() {
        return confined_meta(canon_root, &entry.path());
    }
    let meta = entry.metadata().ok()?;
    if meta.file_type().is_symlink() {
        return confined_meta(canon_root, &entry.path());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return confined_meta(canon_root, &entry.path());
        }
    }
    Some(meta)
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn cmp_ascii_icase(a: &str, b: &str) -> std::cmp::Ordering {
    a.bytes()
        .map(|byte| byte.to_ascii_lowercase())
        .cmp(b.bytes().map(|byte| byte.to_ascii_lowercase()))
}

fn list_dir(rel: String, done: TypedCompleter<Vec<spec::DirEntry>>) {
    #[cfg(not(target_arch = "wasm32"))]
    let work = move |root: String| list_dir_confined(&root, &rel);
    #[cfg(target_arch = "wasm32")]
    let work = move |_: String| {
        let _ = rel;
        Vec::new()
    };
    run_confined(done, Vec::new, work);
}

#[cfg(not(target_arch = "wasm32"))]
fn list_dir_confined(root: &str, rel: &str) -> Vec<spec::DirEntry> {
    let Ok((canon_root, target)) = opencode_plugin_runtime::watcher::confine_path(root, rel, false)
    else {
        return Vec::new();
    };
    let Some(dir_rel) = opencode_plugin_runtime::watcher::relative_slash(&canon_root, &target)
    else {
        return Vec::new();
    };
    let Ok(read_dir) = std::fs::read_dir(&target) else {
        return Vec::new();
    };
    let mut items: Vec<spec::DirEntry> = Vec::new();
    for entry in read_dir.flatten() {
        if items.len() >= MAX_LIST_ENTRIES {
            break;
        }
        let Some(meta) = confined_entry_meta(&canon_root, &entry) else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        // Report path relative to the listed directory, not an internal symlink's target.
        let rel_path = if dir_rel.is_empty() { name.clone() } else { format!("{dir_rel}/{name}") };
        let is_dir = meta.is_dir();
        items.push(spec::DirEntry {
            name,
            path: rel_path,
            is_dir,
            size: if is_dir { 0.0 } else { meta.len() as f64 },
            modified: mtime_ms(&meta),
        });
    }
    // Names are unique within one directory, so the byte-order tie-break keeps the unstable
    // sort deterministic for names that only differ in ASCII case.
    items.sort_unstable_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| cmp_ascii_icase(&a.name, &b.name))
            .then_with(|| a.name.cmp(&b.name))
    });
    items
}

fn stat_path(path: String, done: TypedCompleter<spec::StatResult>) {
    #[cfg(not(target_arch = "wasm32"))]
    let work = move |root: String| stat_confined(&root, &path);
    #[cfg(target_arch = "wasm32")]
    let work = move |_: String| {
        let _ = path;
        missing_stat()
    };
    run_confined(done, missing_stat, work);
}

fn missing_stat() -> spec::StatResult {
    spec::StatResult { exists: false, is_dir: false, size: 0.0, modified: 0.0 }
}

#[cfg(not(target_arch = "wasm32"))]
fn stat_confined(root: &str, rel: &str) -> spec::StatResult {
    let Ok((canon_root, target)) = opencode_plugin_runtime::watcher::confine_path(root, rel, false)
    else {
        return missing_stat();
    };
    let Some(meta) = confined_meta(&canon_root, &target) else {
        return missing_stat();
    };
    let is_dir = meta.is_dir();
    spec::StatResult {
        exists: true,
        is_dir,
        size: if is_dir { 0.0 } else { meta.len() as f64 },
        modified: mtime_ms(&meta),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn mtime_ms(meta: &std::fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

/// Server file search distinguishing HTTP failure (`None`) from legitimate 0 matches (`Some([])`).
fn try_live_find(
    server: &opencode_kit::client::Server,
    directory: &str,
    query: &str,
    limit: usize,
) -> Option<Vec<String>> {
    let url = format!(
        "/api/fs/find?location%5Bdirectory%5D={}&query={}&type=file&limit={limit}",
        opencode_search::query::percent_encode(directory),
        opencode_search::query::percent_encode(query)
    );
    let v = server.get(&url).ok()?;
    let arr = v["data"].as_array().or_else(|| v.as_array())?;
    let mut seen = std::collections::HashSet::with_capacity(arr.len());
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        if item["type"].as_str() == Some("directory") {
            continue;
        }
        let Some(raw) = item["path"].as_str().or_else(|| item.as_str()) else {
            continue;
        };
        let norm = crate::files::data::normalize_path(raw);
        if !norm.is_empty() && !seen.contains(&norm) {
            seen.insert(norm.clone());
            out.push(norm);
        }
    }
    Some(out)
}

fn search_local_or_empty(root: Option<&str>, query: &str, limit: usize) -> Vec<String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        root.map_or_else(Vec::new, |r| search_local_workspace(r, query, limit))
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (root, query, limit);
        Vec::new()
    }
}

fn search_files(query: String, opts: spec::SearchFilesOptions, done: TypedCompleter<Vec<String>>) {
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
            let found = try_live_find(srv, &server_dir, &query_live, limit)
                .unwrap_or_else(|| search_local_or_empty(fallback_root.as_deref(), &query_live, limit));
            done.resolve(found);
            Box::new(|_: &mut App, _: &mut rune::Tx| {}) as crate::jobs::Apply
        });
    });
    if let Some(done) = done {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(root) = local_root {
            crate::plugin_host::tasks::run(move || {
                done.resolve(search_local_workspace(&root, &query, limit));
            });
        } else {
            done.resolve(Vec::new());
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = local_root;
            done.resolve(Vec::new());
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn search_local_workspace(root: &str, query: &str, limit: usize) -> Vec<String> {
    let Ok((canon_root, _)) = opencode_plugin_runtime::watcher::confine_path(root, "", false) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    let mut stack = vec![(canon_root, String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        if files.len() >= MAX_LOCAL_WALK_FILES {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            if files.len() >= MAX_LOCAL_WALK_FILES {
                break;
            }
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            if name
                .to_str()
                .is_some_and(|s| matches!(s, ".git" | "node_modules" | "target" | ".hg" | ".svn"))
            {
                continue;
            }
            if ft.is_dir() {
                let name_s = name.to_string_lossy();
                let rel = if prefix.is_empty() {
                    name_s.into_owned()
                } else {
                    format!("{prefix}/{name_s}")
                };
                stack.push((entry.path(), rel));
            } else if ft.is_file() {
                let name_s = name.to_string_lossy();
                let rel = if prefix.is_empty() {
                    name_s.into_owned()
                } else {
                    format!("{prefix}/{name_s}")
                };
                files.push(rel);
            }
        }
    }
    let q = query.trim();
    if q.is_empty() {
        if files.len() > limit {
            files.select_nth_unstable(limit);
            files.truncate(limit);
        }
        files.sort_unstable();
        return files;
    }
    let mut ranked =
        opencode_search::file_rank::rank_file_query_with(&files, q, rune::text::compare_names);
    ranked.truncate(limit);
    ranked
}

fn picker_dialog_options(title: Option<String>) -> rune::FileDialogOptions {
    let root = resolve_local_workspace_root().ok();
    rune::FileDialogOptions {
        title: title.unwrap_or_default(),
        directory: root.as_deref().map(|r| Path::new(r).to_path_buf()),
        ..Default::default()
    }
}

fn pick_file(
    opts: spec::PickFileOptions,
    done: TypedCompleter<Option<Vec<String>>>,
    plugin: &Rc<str>,
    is_window: bool,
) {
    if !is_window {
        done.resolve(None);
        return;
    }
    let mut dialog = picker_dialog_options(opts.title);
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
    cx::ask(
        plugin,
        cx::Request::PickFile {
            options: dialog,
            multiple: opts.multiple == Some(true),
            done: done.into_raw(),
        },
    );
}

fn pick_directory(
    opts: spec::PickDirectoryOptions,
    done: TypedCompleter<Option<String>>,
    plugin: &Rc<str>,
    is_window: bool,
) {
    if !is_window {
        done.resolve(None);
        return;
    }
    cx::ask(
        plugin,
        cx::Request::PickDirectory {
            options: picker_dialog_options(opts.title),
            done: done.into_raw(),
        },
    );
}
