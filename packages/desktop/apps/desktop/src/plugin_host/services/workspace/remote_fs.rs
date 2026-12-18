//! Remote / `wasm32` read-only `/api/fs/*` fallback for `Workspace.{ReadFileAsync, ReadBytesAsync,
//! ListDirAsync, StatAsync}` when no confined local workspace root is available.

#![forbid(unsafe_code)]

use opencode_search::query::percent_encode as encode_component;
use opencode_plugin_runtime::bindings::{Bytes, TypedCompleter};
use opencode_plugin_spec as spec;
use rune_psychoscript::Data;

use super::raw_workspace_dir;
use crate::plugin_host::cx;

const MAX_REMOTE_READ_BYTES: u64 = 32 << 20;

fn clean_rel(path: &str) -> Result<String, String> {
    let norm = path.trim().replace('\\', "/");
    let norm = norm.strip_prefix("./").unwrap_or(&norm);
    if norm.is_empty() || norm == "." {
        return Ok(String::new());
    }
    if norm.starts_with('/') || norm.contains('\0') {
        return Err("path must be relative to the active workspace".to_owned());
    }
    for seg in norm.split('/') {
        if seg == ".." || seg.is_empty() {
            return Err("path escapes the active workspace".to_owned());
        }
    }
    Ok(norm.to_owned())
}

fn live_workspace() -> Option<(opencode_kit::client::Server, String)> {
    cx::with_app(|app| {
        if !app.live() {
            return None;
        }
        let srv = app.live_server_ref()?.clone();
        let dir = raw_workspace_dir(app);
        (!dir.is_empty()).then_some((srv, dir))
    })
    .flatten()
}

pub(in crate::plugin_host::services) fn try_read_file(path: &str, done: TypedCompleter<spec::ReadResult>) -> Result<(), TypedCompleter<spec::ReadResult>> {
    let Some((srv, dir)) = live_workspace() else { return Err(done) };
    let rel = match clean_rel(path) {
        Ok(r) if !r.is_empty() => r,
        Ok(_) => {
            done.resolve(spec::ReadResult { text: None, error: Some("path is empty".into()) });
            return Ok(());
        }
        Err(e) => {
            done.resolve(spec::ReadResult { text: None, error: Some(e) });
            return Ok(());
        }
    };
    let url = format!(
        "/api/fs/read/{}?location%5Bdirectory%5D={}",
        crate::review::data::encode_fs_path(&rel),
        encode_component(&dir),
    );
    crate::plugin_host::tasks::run_async(async move {
        let res = match srv.get_bytes_with_limit(&url, MAX_REMOTE_READ_BYTES).await {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => spec::ReadResult { text: Some(text), error: None },
                Err(e) => spec::ReadResult { text: None, error: Some(format!("file is not valid UTF-8: {e}")) },
            },
            Err(e) => spec::ReadResult { text: None, error: Some(e.to_string()) },
        };
        done.resolve(res);
    });
    Ok(())
}

pub(in crate::plugin_host::services) fn try_read_bytes(path: &str, done: TypedCompleter<Option<Bytes>>) -> Result<(), TypedCompleter<Option<Bytes>>> {
    let Some((srv, dir)) = live_workspace() else { return Err(done) };
    let Some(rel) = clean_rel(path).ok().filter(|r| !r.is_empty()) else {
        done.resolve(None);
        return Ok(());
    };
    let url = format!(
        "/api/fs/read/{}?location%5Bdirectory%5D={}",
        crate::review::data::encode_fs_path(&rel),
        encode_component(&dir),
    );
    crate::plugin_host::tasks::run_async(async move {
        let raw = done.into_raw();
        if !raw.is_live() {
            return;
        }
        match srv.get_bytes_with_limit(&url, MAX_REMOTE_READ_BYTES).await {
            Ok(bytes) => {
                if let Err(rune_psychoscript::CompleteError::BudgetExceeded { completer, .. }) = raw.try_complete(Data::Bytes(bytes)) {
                    completer.complete(Data::Nil);
                }
            }
            Err(_) => raw.complete(Data::Nil),
        }
    });
    Ok(())
}

pub(in crate::plugin_host::services) fn try_list_dir(rel: &str, done: TypedCompleter<Vec<spec::DirEntry>>) -> Result<(), TypedCompleter<Vec<spec::DirEntry>>> {
    let Some((srv, dir)) = live_workspace() else { return Err(done) };
    let Ok(rel) = clean_rel(rel) else {
        done.resolve(Vec::new());
        return Ok(());
    };
    let mut url = format!("/api/fs/list?location%5Bdirectory%5D={}", encode_component(&dir));
    if !rel.is_empty() {
        url.push_str("&path=");
        url.push_str(&encode_component(&rel));
    }
    crate::plugin_host::tasks::run_async(async move {
        let out = fetch_dir_entries(&srv, &url, Some(1024)).await.unwrap_or_default();
        done.resolve(out);
    });
    Ok(())
}

pub(in crate::plugin_host::services) fn try_stat(path: &str, done: TypedCompleter<spec::StatResult>) -> Result<(), TypedCompleter<spec::StatResult>> {
    let Some((srv, dir)) = live_workspace() else { return Err(done) };
    let Ok(rel) = clean_rel(path) else {
        done.resolve(missing_stat());
        return Ok(());
    };
    if rel.is_empty() {
        done.resolve(spec::StatResult { exists: true, is_dir: true, size: 0.0, modified: 0.0 });
        return Ok(());
    }
    let (parent, name) = match rel.rsplit_once('/') {
        Some((p, n)) => (p.to_owned(), n.to_owned()),
        None => (String::new(), rel.clone()),
    };
    let mut url = format!("/api/fs/list?location%5Bdirectory%5D={}", encode_component(&dir));
    if !parent.is_empty() {
        url.push_str("&path=");
        url.push_str(&encode_component(&parent));
    }
    crate::plugin_host::tasks::run_async(async move {
        let stat = fetch_dir_entries(&srv, &url, None)
            .await
            .and_then(|list| list.into_iter().find(|e| e.name == name || e.path == rel))
            .map_or_else(missing_stat, |e| spec::StatResult {
                exists: true,
                is_dir: e.is_dir,
                size: e.size,
                modified: e.modified,
            });
        done.resolve(stat);
    });
    Ok(())
}

fn missing_stat() -> spec::StatResult {
    spec::StatResult { exists: false, is_dir: false, size: 0.0, modified: 0.0 }
}

async fn fetch_dir_entries(
    srv: &opencode_kit::client::Server,
    url: &str,
    limit: Option<usize>,
) -> Option<Vec<spec::DirEntry>> {
    let v = srv.get(url).await.ok()?;
    let arr = v["data"].as_array().or_else(|| v.as_array())?;
    let cap = limit.map_or(arr.len(), |n| arr.len().min(n));
    let mut out = Vec::with_capacity(cap);
    for item in arr.iter().take(cap) {
        // `FileSystem.Entry` in the server protocol defines only `path` and `type` (no `name`).
        let raw_path = item["path"].as_str().unwrap_or_default().trim();
        let norm = if raw_path.is_empty() {
            String::new()
        } else {
            crate::files::data::normalize_path(raw_path).trim_matches('/').to_owned()
        };
        let explicit_name = item["name"].as_str().unwrap_or_default().trim();
        let derived = norm.rsplit('/').next().unwrap_or_default();
        let name = if !explicit_name.is_empty() {
            explicit_name.to_owned()
        } else {
            derived.to_owned()
        };
        if name.is_empty() {
            continue;
        }
        let path = if norm.is_empty() { name.clone() } else { norm };
        let is_dir = item["type"].as_str() == Some("directory");
        let size = item["size"].as_f64().unwrap_or(0.0);
        let modified = item["modified"].as_f64().unwrap_or(0.0);
        out.push(spec::DirEntry { name, path, is_dir, size, modified });
    }
    Some(out)
}