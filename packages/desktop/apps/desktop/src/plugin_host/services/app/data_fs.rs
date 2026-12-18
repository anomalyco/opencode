//! Confined per-plugin file I/O under `PluginDataDir` or `TempDir` (`App.*Data*Async`).
//! Desktop-only, requires zero extra capability because every path is strictly confined to
//! the calling plugin's own directory with symlink/reparse-point checks and a serialized
//! combined 64 MiB per-plugin quota across persistent and temporary roots.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Component, Path};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Mutex, OnceLock};

use opencode_plugin_runtime::bindings::{Bytes, TypedCompleter};
use opencode_plugin_spec as spec;

#[cfg(not(target_arch = "wasm32"))]
use super::super::app_meta;
#[cfg(not(target_arch = "wasm32"))]
use super::super::workspace::{list_dir_confined, write_confined_atomic};
#[cfg(not(target_arch = "wasm32"))]
use super::super::workspace_fs::{delete_confined, read_bytes_confined_limit};

#[cfg(not(target_arch = "wasm32"))]
const MAX_PLUGIN_DATA_BYTES: u64 = 64 << 20;
#[cfg(not(target_arch = "wasm32"))]
const MAX_WALK_ENTRIES: usize = 16_384;

/// Process-global per-plugin write serialization & byte reservation across workers and windows.
#[cfg(not(target_arch = "wasm32"))]
static QUOTA_LOCKS: OnceLock<Mutex<HashMap<String, std::sync::Arc<Mutex<()>>>>> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
fn plugin_quota_lock(plugin_id: &str) -> std::sync::Arc<Mutex<()>> {
    let map_lock = QUOTA_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = map_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    map.entry(plugin_id.to_owned())
        .or_insert_with(|| std::sync::Arc::new(Mutex::new(())))
        .clone()
}

#[cfg(not(target_arch = "wasm32"))]
fn validate_rel_path(rel_path: &str, allow_empty: bool) -> Result<(), String> {
    if rel_path.contains('\0') {
        return Err("path must not contain NUL bytes".to_owned());
    }
    if rel_path.is_empty() {
        return if allow_empty { Ok(()) } else { Err("path is empty".to_owned()) };
    }
    // Reject Windows drive-relative (`C:foo`), drive-absolute (`C:\foo`), UNC/extended (`\\?\`),
    // and POSIX root paths before calling the confinement helper.
    if rel_path.starts_with('/') || rel_path.starts_with('\\') {
        return Err("path must be relative to the plugin data directory".to_owned());
    }
    if rel_path.len() >= 2 && rel_path.as_bytes()[1] == b':' {
        return Err("drive-qualified paths are not allowed".to_owned());
    }
    for comp in Path::new(rel_path).components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("path escapes the plugin data directory".to_owned());
            }
        }
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn plugin_roots(plugin_id: &str, temp: bool) -> Result<(String, Option<String>), String> {
    let data = app_meta::plugin_data_dir(plugin_id).filter(|d| !d.is_empty());
    let tmp = app_meta::plugin_temp_dir(plugin_id).filter(|d| !d.is_empty());
    let (primary, other) = if temp { (tmp, data) } else { (data, tmp) };
    let primary = primary.ok_or_else(|| "plugin storage directory unavailable".to_owned())?;
    Ok((primary, other))
}

#[cfg(not(target_arch = "wasm32"))]
fn dir_usage_bytes(root: &Path, skip_canon: Option<&Path>) -> Result<u64, String> {
    if !root.exists() {
        return Ok(0);
    }
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir)
            .map_err(|e| format!("failed to scan plugin storage directory: {e}"))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("failed to read plugin storage entry: {e}"))?;
            visited += 1;
            if visited > MAX_WALK_ENTRIES {
                return Err(format!("plugin storage entry limit ({MAX_WALK_ENTRIES}) exceeded"));
            }
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path)
                .map_err(|e| format!("failed to stat plugin storage entry: {e}"))?;
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                if let Some(skip) = skip_canon
                    && std::fs::canonicalize(&path).ok().as_deref() == Some(skip)
                {
                    continue;
                }
                total = total.saturating_add(meta.len());
            }
        }
    }
    Ok(total)
}

pub(super) fn read_text(plugin_id: &str, rel_path: String, opts: Option<spec::DataFileOptions>, done: TypedCompleter<Option<String>>) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (plugin_id, rel_path, opts);
        done.resolve(None);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if validate_rel_path(&rel_path, false).is_err() {
            done.resolve(None);
            return;
        }
        let temp = opts.as_ref().and_then(|o| o.temp) == Some(true);
        let Ok((root, _)) = plugin_roots(plugin_id, temp) else {
            done.resolve(None);
            return;
        };
        crate::plugin_host::tasks::run(move || {
            let text = std::fs::create_dir_all(&root)
                .ok()
                .and_then(|()| read_bytes_confined_limit(&root, &rel_path, MAX_PLUGIN_DATA_BYTES).ok())
                .and_then(|b| String::from_utf8(b).ok());
            done.resolve(text);
        });
    }
}

pub(super) fn read_bytes(plugin_id: &str, rel_path: String, opts: Option<spec::DataFileOptions>, done: TypedCompleter<Option<Bytes>>) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (plugin_id, rel_path, opts);
        done.resolve(None);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if validate_rel_path(&rel_path, false).is_err() {
            done.resolve(None);
            return;
        }
        let temp = opts.as_ref().and_then(|o| o.temp) == Some(true);
        let Ok((root, _)) = plugin_roots(plugin_id, temp) else {
            done.resolve(None);
            return;
        };
        crate::plugin_host::tasks::run(move || {
            let res = std::fs::create_dir_all(&root)
                .ok()
                .and_then(|()| read_bytes_confined_limit(&root, &rel_path, MAX_PLUGIN_DATA_BYTES).ok())
                .map(Bytes);
            done.resolve(res);
        });
    }
}

pub(super) fn write_file(
    plugin_id: &str,
    rel_path: String,
    bytes: Vec<u8>,
    opts: Option<spec::DataFileOptions>,
    done: TypedCompleter<spec::WriteFileResult>,
) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (plugin_id, rel_path, bytes, opts);
        done.resolve(spec::WriteFileResult { ok: false, error: Some("App data storage is desktop-only".into()) });
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Err(e) = validate_rel_path(&rel_path, false) {
            done.resolve(spec::WriteFileResult { ok: false, error: Some(e) });
            return;
        }
        let create_dirs = opts.as_ref().and_then(|o| o.create_dirs) != Some(false);
        let temp = opts.as_ref().and_then(|o| o.temp) == Some(true);
        let (root, other_root) = match plugin_roots(plugin_id, temp) {
            Ok(pair) => pair,
            Err(e) => {
                done.resolve(spec::WriteFileResult { ok: false, error: Some(e) });
                return;
            }
        };
        let lock = plugin_quota_lock(plugin_id);
        crate::plugin_host::tasks::run(move || {
            let _guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let res = (|| -> Result<(), String> {
                std::fs::create_dir_all(&root).map_err(|e| format!("cannot prepare plugin directory: {e}"))?;
                let (canon_root, target) = opencode_plugin_runtime::watcher::confine_parent(&root, &rel_path, create_dirs)?;
                let skip = std::fs::canonicalize(&target).ok();
                let mut used = dir_usage_bytes(&canon_root, skip.as_deref())?;
                if let Some(other) = other_root.as_deref() {
                    let other_path = Path::new(other);
                    if other_path.exists() {
                        let other_canon = std::fs::canonicalize(other_path)
                            .map_err(|e| format!("cannot resolve peer storage directory: {e}"))?;
                        if other_canon != canon_root {
                            used = used.saturating_add(dir_usage_bytes(&other_canon, None)?);
                        }
                    }
                }
                let next = used.saturating_add(bytes.len() as u64);
                if next > MAX_PLUGIN_DATA_BYTES {
                    return Err(format!("plugin data quota ({} MiB combined) exceeded", MAX_PLUGIN_DATA_BYTES / (1024 * 1024)));
                }
                write_confined_atomic(&root, &rel_path, &bytes, create_dirs)
            })();
            done.resolve(match res {
                Ok(()) => spec::WriteFileResult { ok: true, error: None },
                Err(e) => spec::WriteFileResult { ok: false, error: Some(e) },
            });
        });
    }
}

pub(super) fn list_dir(plugin_id: &str, rel_path: Option<String>, opts: Option<spec::DataFileOptions>, done: TypedCompleter<Option<Vec<spec::DirEntry>>>) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (plugin_id, rel_path, opts);
        done.resolve(None);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let rel = rel_path.unwrap_or_default();
        if validate_rel_path(&rel, true).is_err() {
            done.resolve(None);
            return;
        }
        let temp = opts.as_ref().and_then(|o| o.temp) == Some(true);
        let Ok((root, _)) = plugin_roots(plugin_id, temp) else {
            done.resolve(None);
            return;
        };
        crate::plugin_host::tasks::run(move || {
            if std::fs::create_dir_all(&root).is_err()
                || opencode_plugin_runtime::watcher::confine_path(&root, &rel, false).is_err()
            {
                done.resolve(None);
                return;
            }
            done.resolve(Some(list_dir_confined(&root, &rel)));
        });
    }
}

pub(super) fn delete_file(plugin_id: &str, rel_path: String, opts: Option<spec::DataFileOptions>, done: TypedCompleter<bool>) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (plugin_id, rel_path, opts);
        done.resolve(false);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if validate_rel_path(&rel_path, false).is_err() {
            done.resolve(false);
            return;
        }
        let temp = opts.as_ref().and_then(|o| o.temp) == Some(true);
        let Ok((root, _)) = plugin_roots(plugin_id, temp) else {
            done.resolve(false);
            return;
        };
        let lock = plugin_quota_lock(plugin_id);
        crate::plugin_host::tasks::run(move || {
            let _guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if !Path::new(&root).exists() {
                done.resolve(false);
                return;
            }
            done.resolve(delete_confined(&root, &rel_path, false).is_ok());
        });
    }
}