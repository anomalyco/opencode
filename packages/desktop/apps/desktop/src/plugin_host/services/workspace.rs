//! Desktop `Workspace` service parity (`1.14`): workspace-confined atomic writes, directory
//! listing, stat, file search, native file/folder pickers, and workspace-confined file watching.

pub(super) mod remote_fs;

use std::path::Path;
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::time::UNIX_EPOCH;

use opencode_plugin_runtime::bindings::{EncodeData, HostHandle, TypedCompleter};
use opencode_plugin_runtime::js::{HostCtx, JsError, JsFn, JsResult};
use opencode_plugin_runtime::watcher::Watchers;
use opencode_plugin_spec as spec;

pub(super) use super::fs_net_adapter::raw_workspace_dir;
pub use super::fs_net_adapter::{
    build_workspace as build, drain_watchers as drain, reap_watchers as reap,
};
use super::fs_net_adapter::{fs_net_env, with_host_opt};
use super::fs_net_host::{FsNetRequest, PluginFsNetHost};

#[cfg(not(target_arch = "wasm32"))]
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[cfg(not(target_arch = "wasm32"))]
const MAX_LOCAL_WALK_FILES: usize = 20_000;

#[cfg(not(target_arch = "wasm32"))]
const MAX_LIST_ENTRIES: usize = 10_000;

pub(super) fn watch_path(
    ctx: &mut HostCtx<'_>,
    watchers: &Rc<Watchers>,
    vm: u64,
    script_signal: &JsFn,
    path: String,
) -> JsResult<HostHandle<spec::WatchHandle>> {
    let root = resolve_local_workspace_root()
        .map_err(|e| JsError::runtime(format!("Workspace.WatchPath: {e}")))?;
    let waker = with_host_opt(|host| host.plugin_waker()).flatten();
    watchers.watch(ctx, vm, script_signal, waker, &root, &path).map(HostHandle::new)
}

/// Active workspace directory for the current route: delegates to `App::composer_directory` so
/// sessions never fall back to `draft_dir()`, while `Home`/`Automations` keep `draft_dir()`
/// locally (non-live or local sidecar) and return empty on remote live servers.
pub(super) fn raw_workspace_dir_host(host: &dyn PluginFsNetHost) -> String {
    host.composer_directory()
}

/// Resolves the active workspace's verified local physical root, refusing remote servers
/// (`!app.can_reveal_outside()`), `$HOME`, broad roots, and symlinked/UNC roots (matching
/// `surfaces/files/mod.rs` `pinned_local_root`).
pub(super) fn resolve_local_workspace_root() -> Result<String, String> {
    with_host_opt(|host| {
        if !host.can_reveal_outside() {
            return Err("local filesystem access is unavailable for remote workspaces".into());
        }
        let dir = raw_workspace_dir_host(host);
        if dir.is_empty() {
            return Err("no active workspace directory".into());
        }
        host.pinned_local_root(&dir)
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
    opencode_plugin_runtime::tasks::run(move || done.resolve(work(root)));
    #[cfg(target_arch = "wasm32")]
    {
        let _ = root;
        done.resolve(fallback());
    }
}

pub(super) fn write_file(
    path: String,
    bytes: Vec<u8>,
    opts: spec::WriteFileOptions,
    done: TypedCompleter<spec::WriteFileResult>,
) {
    let create_dirs = opts.create_dirs == Some(true);
    if !with_host_opt(|host| host.persists()).unwrap_or(false) {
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
    opencode_plugin_runtime::tasks::run(move || {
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
            if !std::fs::metadata(&to_create).is_ok_and(|m| m.is_dir()) {
                return Err("parent path is not a directory".into());
            }
            for part in missing.into_iter().rev() {
                to_create.push(part);
                if !to_create.starts_with(canon_root) {
                    return Err("parent directory escapes the active workspace".into());
                }
                if let Err(e) = std::fs::create_dir(&to_create)
                    && e.kind() != std::io::ErrorKind::AlreadyExists
                {
                    return Err(io_fail("failed to create directories", &e));
                }
                let meta = std::fs::symlink_metadata(&to_create)
                    .map_err(|e| io_fail("cannot inspect parent directory", &e))?;
                if super::workspace_fs::is_symlink_or_reparse(&meta) {
                    return Err("parent directory must not be a symlink".into());
                }
                if !meta.is_dir() {
                    return Err("parent path is not a directory".into());
                }
                let canon = std::fs::canonicalize(&to_create)
                    .map_err(|e| io_fail("cannot resolve parent directory", &e))?;
                if !canon.starts_with(canon_root) {
                    return Err("parent directory escapes the active workspace".into());
                }
                to_create = canon;
            }
            Ok(to_create)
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
pub(super) fn write_confined_atomic(root: &str, path: &str, bytes: &[u8], create_dirs: bool) -> Result<(), String> {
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

pub(super) fn list_dir(rel: String, done: TypedCompleter<Vec<spec::DirEntry>>) {
    let done = if resolve_local_workspace_root().is_err() {
        match remote_fs::try_list_dir(&rel, done) { Ok(()) => return, Err(d) => d }
    } else { done };
    #[cfg(not(target_arch = "wasm32"))]
    let work = move |root: String| list_dir_confined(&root, &rel);
    #[cfg(target_arch = "wasm32")]
    let work = move |_: String| { let _ = rel; Vec::new() };
    run_confined(done, Vec::new, work);
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn list_dir_confined(root: &str, rel: &str) -> Vec<spec::DirEntry> {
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

pub(super) fn stat_path(path: String, done: TypedCompleter<spec::StatResult>) {
    let done = if resolve_local_workspace_root().is_err() {
        match remote_fs::try_stat(&path, done) { Ok(()) => return, Err(d) => d }
    } else { done };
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
    // `confine_path` already canonicalized existing paths inside `canon_root`; stat once via
    // `symlink_metadata` and only re-canonicalize on symlinks or Windows reparse points (TOCTOU).
    let Ok(link_meta) = std::fs::symlink_metadata(&target) else {
        return missing_stat();
    };
    let meta = if super::workspace_fs::is_symlink_or_reparse(&link_meta) {
        let Some(meta) = confined_meta(&canon_root, &target) else {
            return missing_stat();
        };
        meta
    } else {
        link_meta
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
async fn try_live_find(
    server: &opencode_kit::client::Server,
    directory: &str,
    query: &str,
    limit: usize,
) -> Option<Vec<String>> {
    let raw = opencode_kit::servers::fs::find_paths_opt(server, directory, query, true, Some(limit))
        .await
        .ok()??;
    let mut seen = std::collections::HashSet::with_capacity(raw.len());
    let mut out = Vec::with_capacity(raw.len());
    for path in raw {
        let norm = opencode_search::file_rank::normalize_path(&path);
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

pub(super) fn search_files(query: String, opts: spec::SearchFilesOptions, done: TypedCompleter<Vec<String>>) {
    let limit = opts.limit.unwrap_or(100).clamp(1, 1000) as usize;
    let local_root = resolve_local_workspace_root().ok();
    let mut done = Some(done);
    with_host_opt(|host| {
        if !host.live() {
            return;
        }
        let server_dir = raw_workspace_dir_host(host);
        if server_dir.is_empty() {
            return;
        }
        let Some(done) = done.take() else { return };
        let fallback_root = local_root.clone();
        let query_live = query.clone();
        host.spawn_server_job(Box::new(move |srv| {
            Box::pin(async move {
                let found = try_live_find(&srv, &server_dir, &query_live, limit)
                    .await
                    .unwrap_or_else(|| search_local_or_empty(fallback_root.as_deref(), &query_live, limit));
                done.resolve(found);
            })
        }));
    });
    if let Some(done) = done {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(root) = local_root {
            opencode_plugin_runtime::tasks::run(move || {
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
    opencode_search::file_rank::rank_file_query_top_k_with(
        &files,
        q,
        limit,
        rune::text::compare_names,
    )
}

fn picker_dialog_options(title: Option<String>) -> rune::FileDialogOptions {
    let root = resolve_local_workspace_root().ok();
    rune::FileDialogOptions {
        title: title.unwrap_or_default(),
        directory: root.as_deref().map(|r| Path::new(r).to_path_buf()),
        ..Default::default()
    }
}

pub(super) fn pick_file(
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
    (fs_net_env().ask)(
        plugin,
        FsNetRequest::PickFile {
            options: dialog,
            multiple: opts.multiple == Some(true),
            done: done.into_raw(),
        },
    );
}

pub(super) fn pick_directory(
    opts: spec::PickDirectoryOptions,
    done: TypedCompleter<Option<String>>,
    plugin: &Rc<str>,
    is_window: bool,
) {
    if !is_window {
        done.resolve(None);
        return;
    }
    (fs_net_env().ask)(
        plugin,
        FsNetRequest::PickDirectory {
            options: picker_dialog_options(opts.title),
            done: done.into_raw(),
        },
    );
}
