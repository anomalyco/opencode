//! `Workspace` filesystem mutations, bounded confined reads, and native Save-As:
//! `ReadFileAsync`, `CreateDirAsync`, `DeleteFileAsync`, `RenameFileAsync`, `ReadBytesAsync`,
//! `SaveFileAsAsync`. Every filesystem operation enforces pre-syscall confinement (`confine_path`
//! / `confine_parent` + `pinned_local_root` + `App::persists`) and refuses root deletion or
//! symlink escapes.

#![forbid(unsafe_code)]

use std::path::Path;

#[cfg(not(target_arch = "wasm32"))]
use super::workspace::rename_with_retry;
use super::workspace::resolve_local_workspace_root;
use opencode_plugin_runtime::bindings::{Bytes, TypedCompleter};
use opencode_plugin_spec as spec;

#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_runtime::js::Data;

use super::fs_net_adapter::{fs_net_env, with_host_opt};
use super::fs_net_host::{Caller, FsNetRequest};

#[cfg(not(target_arch = "wasm32"))]
const MAX_READ_BYTES: u64 = 32 << 20;

fn fs_result(res: Result<(), String>) -> spec::WriteFileResult {
    match res {
        Ok(()) => spec::WriteFileResult { ok: true, error: None },
        Err(e) => spec::WriteFileResult { ok: false, error: Some(e) },
    }
}

fn require_writable_root(caller: Caller<'_>, api: &str) -> Result<String, String> {
    if !caller.allows(spec::Capability::WorkspaceWrite) {
        return Err(opencode_plugin_runtime::capabilities::denied_error(
            caller.id,
            api,
            spec::Capability::WorkspaceWrite,
        ));
    }
    let persists = with_host_opt(|host| host.persists()).unwrap_or(false);
    if !persists {
        return Err("this window does not persist workspace writes".into());
    }
    resolve_local_workspace_root()
}

pub(super) fn create_dir_spec(
    caller: Caller<'_>,
    path: String,
    recursive: bool,
    done: TypedCompleter<spec::WriteFileResult>,
) {
    let root = match require_writable_root(caller, "Workspace.CreateDirAsync") {
        Ok(r) => r,
        Err(e) => {
            done.resolve(fs_result(Err(e)));
            return;
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    opencode_plugin_runtime::tasks::run(move || {
        done.resolve(fs_result(create_dir_confined(&root, &path, recursive)));
    });
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (path, recursive, root);
        done.resolve(fs_result(Err(
            "Workspace.CreateDirAsync is not available on wasm32".into(),
        )));
    }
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
        while ancestor != canon_root && std::fs::symlink_metadata(ancestor).is_err() {
            let Some(p) = ancestor.parent() else {
                return Err("directory escapes the active workspace".into());
            };
            ancestor = p;
        }
        if ancestor != canon_root {
            let canon_ancestor = std::fs::canonicalize(ancestor)
                .map_err(|e| format!("cannot resolve ancestor directory: {e}"))?;
            if !canon_ancestor.starts_with(&canon_root) {
                return Err("directory escapes the active workspace".into());
            }
        }
        std::fs::create_dir_all(&target).map_err(|e| format!("failed to create directory: {e}"))
    } else {
        let (_, final_target) =
            opencode_plugin_runtime::watcher::confine_parent(root, trimmed, true)?;
        std::fs::create_dir(&final_target).map_err(|e| format!("failed to create directory: {e}"))
    }
}

pub(super) fn delete_file_spec(
    caller: Caller<'_>,
    path: String,
    recursive: bool,
    done: TypedCompleter<spec::WriteFileResult>,
) {
    let root = match require_writable_root(caller, "Workspace.DeleteFileAsync") {
        Ok(r) => r,
        Err(e) => {
            done.resolve(fs_result(Err(e)));
            return;
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    opencode_plugin_runtime::tasks::run(move || {
        done.resolve(fs_result(delete_confined(&root, &path, recursive)));
    });
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (path, recursive, root);
        done.resolve(fs_result(Err(
            "Workspace.DeleteFileAsync is not available on wasm32".into(),
        )));
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn delete_confined(root: &str, raw_path: &str, recursive: bool) -> Result<(), String> {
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

pub(super) fn rename_file_spec(
    caller: Caller<'_>,
    from: String,
    to: String,
    overwrite: bool,
    done: TypedCompleter<spec::WriteFileResult>,
) {
    let root = match require_writable_root(caller, "Workspace.RenameFileAsync") {
        Ok(r) => r,
        Err(e) => {
            done.resolve(fs_result(Err(e)));
            return;
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    opencode_plugin_runtime::tasks::run(move || {
        done.resolve(fs_result(rename_confined(&root, &from, &to, overwrite)));
    });
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (from, to, overwrite, root);
        done.resolve(fs_result(Err(
            "Workspace.RenameFileAsync is not available on wasm32".into(),
        )));
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn is_case_only_same_dir_rename(
    src: &Path,
    dst: &Path,
    #[cfg_attr(not(unix), allow(unused_variables))] src_meta: &std::fs::Metadata,
    #[cfg_attr(not(unix), allow(unused_variables))] dst_meta: &std::fs::Metadata,
) -> bool {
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
        src_meta.dev() == dst_meta.dev() && src_meta.ino() == dst_meta.ino()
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
    let Ok(src_meta) = std::fs::symlink_metadata(&src_final) else {
        return Err("source path does not exist".into());
    };
    if src_final == dst_final {
        return Ok(());
    }
    if !overwrite
        && let Ok(dst_meta) = std::fs::symlink_metadata(&dst_final)
        && !is_case_only_same_dir_rename(&src_final, &dst_final, &src_meta, &dst_meta)
    {
        return Err("destination already exists".into());
    }
    rename_with_retry(&src_final, &dst_final).map_err(|e| format!("rename failed: {e}"))
}

pub(super) fn read_file_spec(path: String, done: TypedCompleter<spec::ReadResult>) {
    let (root, done) = match resolve_local_workspace_root() {
        Ok(r) => (r, done),
        Err(e) => {
            if let Err(done) = super::workspace::remote_fs::try_read_file(&path, done) {
                done.resolve(spec::ReadResult { text: None, error: Some(e) });
            }
            return;
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    opencode_plugin_runtime::tasks::run(move || {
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

pub(super) fn read_bytes_spec(path: String, done: TypedCompleter<Option<Bytes>>) {
    let (root, done) = match resolve_local_workspace_root() {
        Ok(r) => (r, done),
        Err(_) => {
            if let Err(done) = super::workspace::remote_fs::try_read_bytes(&path, done) {
                done.resolve(None);
            }
            return;
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    opencode_plugin_runtime::tasks::run(move || {
        let done = done.into_raw();
        if !done.is_live() {
            return;
        }
        let Ok(bytes) = read_bytes_confined_limit(&root, &path, MAX_READ_BYTES) else {
            done.complete(Data::Nil);
            return;
        };
        match done.try_complete(Data::Bytes(bytes)) {
            Ok(()) | Err(rune_psychoscript::CompleteError::Closed) => {}
            Err(rune_psychoscript::CompleteError::BudgetExceeded { completer, .. }) => {
                completer.complete(Data::Nil);
            }
        }
    });
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (path, root);
        done.resolve(None);
    }
}

/// Reads a regular file strictly confined inside `root` up to `max_bytes`. Enforces pre-syscall
/// lexical validation, symlink/junction canonicalization containment, pre-open `is_file()`
/// (preventing FIFO/named-pipe stalls), post-open `fstat`, and a bounded `take` against TOCTOU
/// growth. Returns `Err((observed_size, message))` without leaking canonical host paths.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn read_bytes_confined_limit(
    root: &str,
    rel: &str,
    max_bytes: u64,
) -> Result<Vec<u8>, (u64, String)> {
    use std::io::Read as _;
    let (canon_root, target) =
        opencode_plugin_runtime::watcher::confine_path(root, rel, false).map_err(|e| (0, e))?;
    // `confine_path` already canonicalized existing paths inside `canon_root`; stat once via
    // `symlink_metadata` and only re-canonicalize on symlinks or Windows reparse points.
    let link_meta = std::fs::symlink_metadata(&target)
        .map_err(|e| (0, format!("cannot resolve file: {e}")))?;
    let (canon, pre_meta) = if is_symlink_or_reparse(&link_meta) {
        let canon =
            std::fs::canonicalize(&target).map_err(|e| (0, format!("cannot resolve file: {e}")))?;
        if !canon.starts_with(&canon_root) {
            return Err((0, "path escapes the active workspace".into()));
        }
        let meta = std::fs::metadata(&canon).map_err(|e| (0, format!("cannot stat file: {e}")))?;
        (canon, meta)
    } else {
        (target, link_meta)
    };
    // Check metadata.is_file() BEFORE opening so a FIFO/named pipe cannot block forever.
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
    let mut bytes = Vec::with_capacity((meta.len().min(max_bytes) as usize).saturating_add(1));
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| (0, format!("cannot read file: {e}")))?;
    if bytes.len() as u64 > max_bytes {
        return Err((bytes.len() as u64, format!("file exceeds {max_bytes} byte limit")));
    }
    Ok(bytes)
}

pub(super) fn save_file_as_spec(
    caller: Caller<'_>,
    name: String,
    bytes: Vec<u8>,
    done: TypedCompleter<bool>,
) {
    if !caller.allows(spec::Capability::WorkspaceWrite) {
        done.resolve(false);
        return;
    }
    let persists = with_host_opt(|host| host.persists()).unwrap_or(false);
    if !persists {
        done.resolve(false);
        return;
    }
    let clean_name = Path::new(&name)
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty() && s != "." && s != "..")
        .unwrap_or_else(|| "download".to_owned());
    let env = fs_net_env();
    let options = rune::FileDialogOptions {
        title: opencode_i18n::t!("desktop.dialog.saveFile").to_owned(),
        file_name: Some(clean_name),
        directory: (env.downloads_dir)(),
        ..Default::default()
    };
    (env.ask)(caller.id, FsNetRequest::SaveFileAs { options, bytes, done: done.into_raw() });
}
