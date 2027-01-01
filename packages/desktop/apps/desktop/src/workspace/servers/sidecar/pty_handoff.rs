//! Persistent terminal handoff across background service replacements
//! (`packages/client/src/pty-handoff.ts`). Best-effort: any failure falls back to replacing the
//! service without a handoff.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::service::{Info, auth_header, normalize_origin};

/// Upper bound on sidecar and handoff JSON files (~200-500 B in practice).
const MAX_JSON_FILE_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
struct Source {
    id: Option<String>,
    pid: u32,
    url: String,
}

#[derive(Serialize)]
struct SourceRef<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a str>,
    pid: u32,
    url: &'a str,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Handoff {
    directory: String,
    #[serde(rename = "instanceID")]
    instance_id: String,
    ticket: String,
    expires_at: i64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sidecar {
    source: Source,
    handoff: Option<Handoff>,
    expires_at: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SidecarRef<'a> {
    source: SourceRef<'a>,
    handoff: Option<&'a Handoff>,
    expires_at: i64,
}

fn handoff_path(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_os_string();
    name.push(".pty-handoff");
    PathBuf::from(name)
}

fn same_source(source: &Source, info: &Info) -> bool {
    source.id == info.id && source.pid == info.pid && source.url == info.url
}

fn read_json_file<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let file = std::fs::File::open(path).ok()?;
    let mut buf = String::new();
    file.take(MAX_JSON_FILE_BYTES + 1).read_to_string(&mut buf).ok()?;
    if (buf.len() as u64) > MAX_JSON_FILE_BYTES {
        return None;
    }
    serde_json::from_str(&buf).ok()
}

fn read(file: &Path) -> Option<Sidecar> {
    read_json_file(&handoff_path(file))
}

fn now_ms() -> i64 {
    opencode_platform::wall_ms()
}

fn post_pty(info: &Info, path: &str, timeout: Duration) -> Result<Value, String> {
    let base = normalize_origin(&info.url).unwrap_or_else(|| info.url.trim_end_matches('/').to_owned());
    let agent = net_trust::build_agent(
        net_trust::agent_config_for(&base)
            .timeout_global(Some(timeout))
            .http_status_as_error(true)
            .max_redirects(0)
            .proxy(None)
            .build(),
    );
    let mut url = base;
    url.push_str(path);
    let mut req = agent.post(url).header("Content-Type", "application/json");
    if let Some(auth) = auth_header(info.password.as_deref()) {
        req = req.header("Authorization", &auth);
    }
    let mut resp = req.send(&b"{}"[..]).map_err(|e| e.to_string())?;
    let bytes = net_trust::read_body_bytes_limited(resp.body_mut(), 1 << 20).map_err(|e| e.to_string())?;
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    let text = std::str::from_utf8(&bytes).map_err(|e| e.to_string())?;
    serde_json::from_str(text).map_err(|e| e.to_string())
}

fn parse_handoff(body: &Value) -> Result<Option<Handoff>, String> {
    let Some(obj) = body.as_object() else {
        return Err("Invalid persistent terminal handoff response".into());
    };
    let Some(val) = obj.get("handoff") else {
        return Err("Invalid persistent terminal handoff response".into());
    };
    if val.is_null() {
        return Ok(None);
    }
    let handoff = Handoff::deserialize(val).map_err(|_| "Invalid persistent terminal handoff".to_owned())?;
    if handoff.expires_at <= now_ms() {
        return Err("Expired persistent terminal handoff".into());
    }
    Ok(Some(handoff))
}

fn publish(file: &Path, info: &Info, handoff: Option<Handoff>) -> bool {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut nonce = [0u8; 8];
    getrandom::fill(&mut nonce).ok();
    let mut suffix = *b".pty-handoff.0000000000000000.tmp";
    for (i, &b) in nonce.iter().enumerate() {
        suffix[13 + i * 2] = HEX[(b >> 4) as usize];
        suffix[13 + i * 2 + 1] = HEX[(b & 0x0f) as usize];
    }
    let mut tmp_name = file.as_os_str().to_os_string();
    if let Ok(s) = std::str::from_utf8(&suffix) {
        tmp_name.push(s);
    }
    let tmp = PathBuf::from(tmp_name);
    let expires_at = handoff.as_ref().map_or_else(|| now_ms() + 30_000, |h| h.expires_at);
    let sidecar = SidecarRef {
        source: SourceRef { id: info.id.as_deref(), pid: info.pid, url: &info.url },
        handoff: handoff.as_ref(),
        expires_at,
    };
    if let Some(parent) = tmp.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let Ok(file_handle) = opts.open(&tmp) else { return false };
    let write_ok = {
        let mut writer = std::io::BufWriter::new(file_handle);
        serde_json::to_writer(&mut writer, &sidecar).is_ok()
            && std::io::Write::flush(&mut writer).is_ok()
    };
    if !write_ok || std::fs::rename(&tmp, handoff_path(file)).is_err() {
        std::fs::remove_file(&tmp).ok();
        return false;
    }
    true
}

fn prepared(file: &Path, info: &Info) -> bool {
    read(file).is_some_and(|existing| existing.expires_at > now_ms() && same_source(&existing.source, info))
}

/// `PtyHandoff.prepare` (`packages/client/src/pty-handoff.ts`).
pub(super) fn prepare(file: &Path, info: &Info, timeout: Duration) {
    if prepared(file, info) {
        return;
    }
    match post_pty(info, "/api/experimental/persistent-pty/handoff", timeout).and_then(|v| parse_handoff(&v)) {
        Ok(handoff) => {
            publish(file, info, handoff);
        }
        Err(_) => {
            if prepared(file, info) {
                return;
            }
            post_pty(info, "/api/experimental/persistent-pty/shutdown", timeout).ok();
        }
    }
}

/// `PtyHandoff.tryPrepare` (`packages/client/src/pty-handoff.ts`): bounded recovery preparation
/// for the unresponsive-eviction path. One handoff attempt, no `/shutdown` fallback, and writes
/// or removes nothing on failure.
pub(super) fn prepare_for_recovery(file: &Path, info: &Info, timeout: Duration) -> bool {
    if prepared(file, info) {
        return true;
    }
    match post_pty(info, "/api/experimental/persistent-pty/handoff", timeout).and_then(|v| parse_handoff(&v)) {
        Ok(handoff) => publish(file, info, handoff),
        Err(_) => prepared(file, info),
    }
}

/// `PtyHandoff.environment` (`packages/client/src/pty-handoff.ts:74-84`): adds
/// `OPENCODE_PTY_HANDOFF` to `base_env` when a valid handoff ticket matches the replaced owner.
pub(super) fn environment(file: &Path, base_env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut env = base_env.clone();
    let Some(record) = read(file) else {
        env.remove("OPENCODE_PTY_HANDOFF");
        return env;
    };
    let current: Option<Info> = read_json_file(file);
    let valid = record.expires_at > now_ms() && current.as_ref().is_none_or(|c| same_source(&record.source, c));
    if valid && let Some(handoff) = &record.handoff && let Ok(json) = serde_json::to_string(handoff) {
        env.insert("OPENCODE_PTY_HANDOFF".into(), json);
    } else {
        env.remove("OPENCODE_PTY_HANDOFF");
    }
    env
}

/// `PtyHandoff.complete` (`packages/client/src/pty-handoff.ts:86-89`).
pub(super) fn complete(file: &Path, info: &Info) {
    if let Some(record) = read(file)
        && !same_source(&record.source, info)
    {
        clear(file);
    }
}

/// `PtyHandoff.clear` (`packages/client/src/pty-handoff.ts:91-93`).
pub(super) fn clear(file: &Path) {
    std::fs::remove_file(handoff_path(file)).ok();
}
