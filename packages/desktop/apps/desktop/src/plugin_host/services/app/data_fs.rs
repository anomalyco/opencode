//! Confined per-plugin file I/O under `PluginDataDir` or `TempDir` (`App.*Data*Async`).
//! Desktop-only, requires zero extra capability because every path is strictly confined to
//! the calling plugin's own directory with symlink/reparse-point checks and a 64 MiB quota.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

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
fn resolve_root(plugin_id: &str, opts: Option<&spec::DataFileOptions>) -> Result<String, String> {
    let temp = opts.and_then(|o| o.temp) == Some(true);
    let dir = if temp {
        app_meta::plugin_temp_dir(plugin_id)
    } else {
        app_meta::plugin_data_dir(plugin_id)
    };
    let dir = dir.filter(|d| !d.is_empty()).ok_or_else(|| "plugin storage directory unavailable".to_owned())?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot prepare plugin directory: {e}"))?;
    Ok(dir)
}

#[cfg(not(target_arch = "wasm32"))]
fn dir_usage_bytes(root: &Path, skip_canon: Option<&Path>) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            visited += 1;
            if visited > 16_384 {
                return MAX_PLUGIN_DATA_BYTES;
            }
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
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
    total
}

pub(super) fn read_text(plugin_id: &str, rel_path: String, opts: Option<spec::DataFileOptions>, done: TypedCompleter<Option<String>>) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (plugin_id, rel_path, opts);
        done.resolve(None);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Ok(root) = resolve_root(plugin_id, opts.as_ref()) else {
            done.resolve(None);
            return;
        };
        crate::plugin_host::tasks::run(move || {
            let text = read_bytes_confined_limit(&root, &rel_path, MAX_PLUGIN_DATA_BYTES)
                .ok()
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
        let Ok(root) = resolve_root(plugin_id, opts.as_ref()) else {
            done.resolve(None);
            return;
        };
        crate::plugin_host::tasks::run(move || {
            let res = read_bytes_confined_limit(&root, &rel_path, MAX_PLUGIN_DATA_BYTES).ok().map(Bytes);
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
        let create_dirs = opts.as_ref().and_then(|o| o.create_dirs) != Some(false);
        let root = match resolve_root(plugin_id, opts.as_ref()) {
            Ok(r) => r,
            Err(e) => {
                done.resolve(spec::WriteFileResult { ok: false, error: Some(e) });
                return;
            }
        };
        crate::plugin_host::tasks::run(move || {
            let res = (|| -> Result<(), String> {
                let (canon_root, target) = opencode_plugin_runtime::watcher::confine_parent(&root, &rel_path, create_dirs)?;
                let skip = std::fs::canonicalize(&target).ok();
                let used = dir_usage_bytes(&canon_root, skip.as_deref());
                let next = used.saturating_add(bytes.len() as u64);
                if next > MAX_PLUGIN_DATA_BYTES {
                    return Err(format!("plugin data quota ({} MiB) exceeded", MAX_PLUGIN_DATA_BYTES / (1024 * 1024)));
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
        let Ok(root) = resolve_root(plugin_id, opts.as_ref()) else {
            done.resolve(None);
            return;
        };
        let rel = rel_path.unwrap_or_default();
        crate::plugin_host::tasks::run(move || {
            if opencode_plugin_runtime::watcher::confine_path(&root, &rel, false).is_err() {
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
        let Ok(root) = resolve_root(plugin_id, opts.as_ref()) else {
            done.resolve(false);
            return;
        };
        crate::plugin_host::tasks::run(move || {
            done.resolve(delete_confined(&root, &rel_path, false).is_ok());
        });
    }
}