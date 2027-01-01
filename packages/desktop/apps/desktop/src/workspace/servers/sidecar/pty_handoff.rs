//! Persistent terminal handoff across background service replacements
//! (`packages/client/src/pty-handoff.ts`). Best-effort: any failure falls back to replacing the
//! service without a handoff.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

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
    #[serde(default)]
    failed: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SidecarRef<'a> {
    source: SourceRef<'a>,
    handoff: Option<&'a Handoff>,
    expires_at: i64,
    #[serde(skip_serializing_if = "is_false")]
    failed: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn handoff_path(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_os_string();
    name.push(".pty-handoff");
    PathBuf::from(name)
}

fn same_source(source: &Source, info: &Info) -> bool {
    source.id == info.id && source.pid == info.pid && source.url == info.url
}

enum ReadOutcome<T> {
    Ok(T),
    Absent,
    Invalid,
    Unreadable,
}

fn read_json_state<T: DeserializeOwned>(path: &Path) -> ReadOutcome<T> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return ReadOutcome::Absent,
        Err(_) => return ReadOutcome::Unreadable,
    };
    let mut buf = Vec::new();
    if file.take(MAX_JSON_FILE_BYTES + 1).read_to_end(&mut buf).is_err() {
        return ReadOutcome::Unreadable;
    }
    if (buf.len() as u64) > MAX_JSON_FILE_BYTES {
        return ReadOutcome::Invalid;
    }
    match serde_json::from_slice(&buf) {
        Ok(value) => ReadOutcome::Ok(value),
        Err(_) => ReadOutcome::Invalid,
    }
}

fn read_json_file<T: DeserializeOwned>(path: &Path) -> Option<T> {
    match read_json_state(path) {
        ReadOutcome::Ok(value) => Some(value),
        ReadOutcome::Absent | ReadOutcome::Invalid | ReadOutcome::Unreadable => None,
    }
}

fn read_state(file: &Path) -> ReadOutcome<Sidecar> {
    read_json_state(&handoff_path(file))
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

const LOCK_STALE: Duration = Duration::from_secs(5);
const LOCK_RETRY: Duration = Duration::from_millis(10);
const LOCK_TIMEOUT: Duration = Duration::from_millis(200);

struct SidecarLock {
    dir: PathBuf,
    token: String,
}

impl Drop for SidecarLock {
    fn drop(&mut self) {
        std::fs::remove_file(self.dir.join(&self.token)).ok();
        std::fs::remove_dir(&self.dir).ok();
    }
}

fn random_hex() -> Option<String> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut nonce = [0u8; 8];
    getrandom::fill(&mut nonce).ok()?;
    let mut out = String::with_capacity(16);
    for b in nonce {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    Some(out)
}

fn is_stale(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|mtime| SystemTime::now().duration_since(mtime).ok())
        .is_some_and(|age| age > LOCK_STALE)
}

fn reclaim_stale_lock(lock: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(lock) else {
        return false;
    };
    let mut empty = true;
    let mut removed = false;
    for entry in entries {
        empty = false;
        let Ok(entry) = entry else { continue };
        let entry_path = entry.path();
        if !is_stale(&entry_path) {
            continue;
        }
        match std::fs::remove_file(&entry_path) {
            Ok(()) => removed = true,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => removed = true,
            Err(_) => {}
        }
    }
    if (empty && is_stale(lock)) || removed {
        return std::fs::remove_dir(lock).is_ok();
    }
    false
}

fn acquire_lock(file: &Path) -> Option<SidecarLock> {
    let mut name = file.as_os_str().to_os_string();
    name.push(".pty-handoff.lock");
    let path = PathBuf::from(name);
    let token = random_hex()?;
    let mut staging_name = path.as_os_str().to_os_string();
    staging_name.push(".");
    staging_name.push(&token);
    let staging = PathBuf::from(staging_name);
    std::fs::create_dir(&staging).ok()?;
    let mut lock = SidecarLock { dir: staging, token };
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(lock.dir.join(&lock.token)).ok()?;
    let deadline = Instant::now() + LOCK_TIMEOUT;
    loop {
        match std::fs::rename(&lock.dir, &path) {
            Ok(()) => {
                lock.dir = path;
                return Some(lock);
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::AlreadyExists
                        | std::io::ErrorKind::DirectoryNotEmpty
                        | std::io::ErrorKind::PermissionDenied
                ) => {}
            Err(_) => return None,
        }
        if reclaim_stale_lock(&path) && Instant::now() < deadline {
            continue;
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(LOCK_RETRY);
    }
}

enum PublishOutcome {
    Written,
    Prepared,
    Skipped,
    Failed,
}

fn publish(file: &Path, info: &Info, handoff: Option<Handoff>, failed: bool) -> PublishOutcome {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let Some(_lock) = acquire_lock(file) else { return PublishOutcome::Failed };
    if failed {
        match read_state(file) {
            ReadOutcome::Unreadable => return PublishOutcome::Skipped,
            ReadOutcome::Ok(existing) if should_keep(&existing, info) => {
                return if is_prepared(&existing, info) { PublishOutcome::Prepared } else { PublishOutcome::Skipped };
            }
            ReadOutcome::Ok(_) | ReadOutcome::Absent | ReadOutcome::Invalid => {}
        }
    }
    let Some(nonce) = random_hex() else { return PublishOutcome::Failed };
    let mut tmp_name = file.as_os_str().to_os_string();
    tmp_name.push(".pty-handoff.");
    tmp_name.push(&nonce);
    tmp_name.push(".tmp");
    let tmp = PathBuf::from(tmp_name);
    let expires_at = handoff.as_ref().map_or_else(|| now_ms() + 30_000, |h| h.expires_at);
    let sidecar = SidecarRef {
        source: SourceRef { id: info.id.as_deref(), pid: info.pid, url: &info.url },
        handoff: handoff.as_ref(),
        expires_at,
        failed,
    };
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let Ok(file_handle) = opts.open(&tmp) else { return PublishOutcome::Failed };
    let write_ok = {
        let mut writer = std::io::BufWriter::new(file_handle);
        serde_json::to_writer(&mut writer, &sidecar).is_ok()
            && std::io::Write::flush(&mut writer).is_ok()
    };
    let published = write_ok && std::fs::rename(&tmp, handoff_path(file)).is_ok();
    if !published {
        std::fs::remove_file(&tmp).ok();
        return PublishOutcome::Failed;
    }
    PublishOutcome::Written
}

fn is_prepared(record: &Sidecar, info: &Info) -> bool {
    !record.failed && record.expires_at > now_ms() && same_source(&record.source, info)
}

fn should_keep(record: &Sidecar, info: &Info) -> bool {
    !record.failed
        && record.expires_at > now_ms()
        && (record.handoff.is_some() || same_source(&record.source, info))
}

fn prepared(file: &Path, info: &Info) -> bool {
    read(file).is_some_and(|existing| is_prepared(&existing, info))
}

fn clear_if_unprepared(file: &Path, info: &Info) -> bool {
    let sidecar = handoff_path(file);
    if !sidecar.exists() {
        return false;
    }
    // If another caller holds the lock (likely publishing), skip unlinking.
    let Some(_lock) = acquire_lock(file) else {
        return prepared(file, info);
    };
    match read_state(file) {
        ReadOutcome::Absent | ReadOutcome::Unreadable => return false,
        ReadOutcome::Ok(record) if is_prepared(&record, info) => return true,
        ReadOutcome::Ok(record) if should_keep(&record, info) => return false,
        ReadOutcome::Ok(_) | ReadOutcome::Invalid => {}
    }
    clear(file);
    false
}

/// `PtyHandoff.prepare` (`packages/client/src/pty-handoff.ts`). Returns whether the server
/// answered (or another caller had already prepared its ticket).
pub(super) fn prepare(file: &Path, info: &Info, timeout: Duration) -> bool {
    if prepared(file, info) {
        return true;
    }
    let (ok, handoff) = match post_pty(info, "/api/experimental/persistent-pty/handoff", timeout)
        .and_then(|v| parse_handoff(&v))
    {
        Ok(handoff) => (true, handoff),
        Err(_) => {
            if prepared(file, info) {
                return true;
            }
            post_pty(info, "/api/experimental/persistent-pty/shutdown", timeout).ok();
            if prepared(file, info) {
                return true;
            }
            (false, None)
        }
    };
    match publish(file, info, handoff, !ok) {
        PublishOutcome::Written => ok,
        PublishOutcome::Prepared => true,
        PublishOutcome::Skipped | PublishOutcome::Failed => false,
    }
}

/// `PtyHandoff.tryPrepare` (`packages/client/src/pty-handoff.ts`): bounded recovery preparation
/// for the unresponsive-eviction path. One handoff attempt, no `/shutdown` fallback, no failed
/// marker, and on failure only clears a sidecar that is not a concurrent caller's fresh ticket.
pub(super) fn prepare_for_recovery(file: &Path, info: &Info, timeout: Duration) -> bool {
    if prepared(file, info) {
        return true;
    }
    match post_pty(info, "/api/experimental/persistent-pty/handoff", timeout)
        .and_then(|v| parse_handoff(&v))
    {
        Ok(handoff) => match publish(file, info, handoff, false) {
            PublishOutcome::Written | PublishOutcome::Prepared => true,
            PublishOutcome::Skipped => false,
            PublishOutcome::Failed => clear_if_unprepared(file, info),
        },
        Err(_) => {
            if prepared(file, info) {
                return true;
            }
            clear_if_unprepared(file, info)
        }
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
    let valid = !record.failed
        && record.expires_at > now_ms()
        && current.as_ref().is_none_or(|c| same_source(&record.source, c));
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
