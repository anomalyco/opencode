//! Remote-server `/api/experimental/client-mcp?name=browse` bridge to a local `browse mcp` stdio
//! child process (native only; never used for local servers, which `opencode.browse` handles).
//!
//! - Checks `GET /api/mcp?location[directory]=...` first; skips if the remote server already lists
//!   a `browse` MCP server (user config wins, no shadowing).
//! - Reuses `opencode-kit`'s `Server::dial_client_mcp_raw` (auth, `net_trust`, and `404`
//!   `LocationNotFoundError` vs `Unsupported` classification) and backoff constants.
//! - Forwards raw MCP JSON-RPC text frames so `initialize`, `tools/*`, `skills/*`,
//!   `resources/read`, `notifications/*`, and `_meta["ai.opencode/sessionID"]` pass through intact.
//! - Enforces the **remote loopback guard**: loopback/unspecified URLs in `navigate` or `tabs`
//!   are allowed only on `browser: "in-app"` (or an existing `in-app` tab, or when `in-app` is the
//!   only connected browser). Non-loopback URLs are allowed on both external browsers and `in-app`.

use std::collections::HashMap;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use opencode_kit::client::Server;
use opencode_kit::client_mcp::{
    RECONNECT_MAX, RECONNECT_MIN, RawDialOutcome, RawWsEvent, RawWsSender, SESSION_ID_META_KEY,
    UNSUPPORTED_RETRY,
};
use serde_json::{Value, json};
use url::{Host, Url};

use super::paths::{
    configured_port_env, fetch_extension_status_for, is_in_app_browser_name, no_window,
    read_relay_token, resolve_relay_port,
};

const MCP_NAME: &str = "browse";
const WS_QUEUE_CAP: usize = 512;
const MAX_TRACKED_TABS: usize = 512;
const LOOPBACK_REFUSAL: &str =
    "Remote server loopback URLs only work in the in-app browser. Pass browser: \"in-app\".";
const UPLOAD_PATH_REFUSAL: &str =
    "Uploading files by local path is not supported on remote servers because paths refer to the remote host. Pass inline files as { name, data } with base64 data instead.";

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Explicit lifecycle state machine for one remote-folder `browse` client-MCP bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BridgeState {
    Checking,
    Dialing,
    Connected,
    Backoff { delay: Duration },
    Unsupported,
    Stopped,
}

enum BridgeEvent {
    ExistingBrowse,
    CheckOk,
    CheckFailed,
    DialConnected,
    DialUnsupported,
    DialLocationMissing,
    DialFailed,
    Disconnected { initialized: bool },
    RetryDue,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BridgeEffect {
    Check,
    Dial,
    Wait(Duration),
    Stop,
    None,
}

fn step_bridge(state: &mut BridgeState, event: BridgeEvent, cur_delay: &mut Duration) -> BridgeEffect {
    match event {
        BridgeEvent::Close | BridgeEvent::ExistingBrowse | BridgeEvent::DialLocationMissing => {
            *state = BridgeState::Stopped;
            BridgeEffect::Stop
        }
        BridgeEvent::CheckOk => {
            *state = BridgeState::Dialing;
            BridgeEffect::Dial
        }
        BridgeEvent::CheckFailed | BridgeEvent::DialFailed => {
            let wait = *cur_delay;
            *cur_delay = cur_delay.saturating_mul(2).min(RECONNECT_MAX);
            *state = BridgeState::Backoff { delay: wait };
            BridgeEffect::Wait(wait)
        }
        BridgeEvent::DialUnsupported => {
            *state = BridgeState::Unsupported;
            BridgeEffect::Wait(UNSUPPORTED_RETRY)
        }
        BridgeEvent::DialConnected => {
            *state = BridgeState::Connected;
            BridgeEffect::None
        }
        BridgeEvent::Disconnected { initialized } => {
            if initialized {
                *cur_delay = RECONNECT_MIN;
            }
            let wait = *cur_delay;
            *cur_delay = cur_delay.saturating_mul(2).min(RECONNECT_MAX);
            *state = BridgeState::Backoff { delay: wait };
            BridgeEffect::Wait(wait)
        }
        BridgeEvent::RetryDue => match *state {
            BridgeState::Backoff { .. } | BridgeState::Unsupported => {
                *state = BridgeState::Checking;
                BridgeEffect::Check
            }
            _ => BridgeEffect::None,
        },
    }
}

struct Shared {
    closed: AtomicBool,
    sender: Mutex<Option<RawWsSender>>,
    wait_lock: Mutex<()>,
    wait_cv: Condvar,
}

impl Shared {
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn sleep_or_closed(&self, dur: Duration) -> bool {
        let g = lock(&self.wait_lock);
        if self.is_closed() {
            return true;
        }
        self.wait_cv.wait_timeout(g, dur).ok();
        self.is_closed()
    }
}

/// Handle to one running remote-folder `browse` client-MCP bridge. Stops and kills its child on drop.
pub struct RemoteMcpBridge {
    shared: Arc<Shared>,
}

impl RemoteMcpBridge {
    pub fn spawn(bin: PathBuf, server: Server, directory: String) -> Self {
        let shared = Arc::new(Shared {
            closed: AtomicBool::new(false),
            sender: Mutex::new(None),
            wait_lock: Mutex::new(()),
            wait_cv: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("browse-remote-mcp".into())
            .spawn(move || run_bridge(worker_shared, bin, server, directory))
            .ok();
        Self { shared }
    }

    pub fn close(&self) {
        self.shared.closed.store(true, Ordering::Release);
        let sender = lock(&self.shared.sender).take();
        if let Some(s) = sender {
            s.close();
        }
        drop(lock(&self.shared.wait_lock));
        self.shared.wait_cv.notify_all();
    }
}

impl Drop for RemoteMcpBridge {
    fn drop(&mut self) {
        self.close();
    }
}

fn run_bridge(shared: Arc<Shared>, bin: PathBuf, server: Server, directory: String) {
    let mut state = BridgeState::Checking;
    let mut delay = RECONNECT_MIN;
    let mut effect = BridgeEffect::Check;

    loop {
        if shared.is_closed() {
            let _ = step_bridge(&mut state, BridgeEvent::Close, &mut delay);
            return;
        }
        match effect {
            BridgeEffect::Stop => return,
            BridgeEffect::None => return,
            BridgeEffect::Wait(dur) => {
                if shared.sleep_or_closed(dur) {
                    return;
                }
                effect = step_bridge(&mut state, BridgeEvent::RetryDue, &mut delay);
            }
            BridgeEffect::Check => {
                let res = opencode_kit::async_task::block_on_fast(server.mcp_servers(Some(&directory)));
                let ev = match res {
                    Ok(list) if list.iter().any(|m| m.name == MCP_NAME) => BridgeEvent::ExistingBrowse,
                    Ok(_) => BridgeEvent::CheckOk,
                    Err(_) => BridgeEvent::CheckFailed,
                };
                effect = step_bridge(&mut state, ev, &mut delay);
            }
            BridgeEffect::Dial => {
                match server.dial_client_mcp_raw(&directory, MCP_NAME, WS_QUEUE_CAP) {
                    RawDialOutcome::Connected(conn) => {
                        if shared.is_closed() {
                            conn.sender().close();
                            return;
                        }
                        let _ = step_bridge(&mut state, BridgeEvent::DialConnected, &mut delay);
                        let initialized = pump_session(&shared, &bin, conn);
                        *lock(&shared.sender) = None;
                        if shared.is_closed() {
                            return;
                        }
                        effect = step_bridge(
                            &mut state,
                            BridgeEvent::Disconnected { initialized },
                            &mut delay,
                        );
                    }
                    RawDialOutcome::Unsupported => {
                        effect = step_bridge(&mut state, BridgeEvent::DialUnsupported, &mut delay);
                    }
                    RawDialOutcome::LocationNotFound => {
                        effect = step_bridge(&mut state, BridgeEvent::DialLocationMissing, &mut delay);
                    }
                    RawDialOutcome::Http(_) | RawDialOutcome::Failed(_) => {
                        effect = step_bridge(&mut state, BridgeEvent::DialFailed, &mut delay);
                    }
                }
            }
        }
    }
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

fn spawn_browse_mcp(bin: &PathBuf) -> Option<Child> {
    let mut cmd = Command::new(bin);
    cmd.arg("mcp")
        .env("OPENCODE_BROWSER_RUNTIME", "auto-update")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(port) = configured_port_env() {
        cmd.env("OPENCODE_BROWSER_PORT", port.to_string());
    }
    no_window(&mut cmd);
    cmd.spawn().ok()
}

fn pump_session(shared: &Arc<Shared>, bin: &PathBuf, conn: opencode_kit::client_mcp::RawWsConn) -> bool {
    let Some(mut child) = spawn_browse_mcp(bin) else {
        conn.sender().close();
        return false;
    };
    let Some(mut stdin) = child.stdin.take() else {
        child.kill().ok();
        child.wait().ok();
        conn.sender().close();
        return false;
    };
    let Some(stdout) = child.stdout.take() else {
        child.kill().ok();
        child.wait().ok();
        conn.sender().close();
        return false;
    };
    let _child_guard = ChildGuard(child);

    let sender = conn.sender();
    *lock(&shared.sender) = Some(sender.clone());

    let tab_browsers: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
    let tracked_calls: Arc<Mutex<HashMap<String, ()>>> = Arc::new(Mutex::new(HashMap::new()));

    let out_sender = sender.clone();
    let out_tabs = Arc::clone(&tab_browsers);
    let out_calls = Arc::clone(&tracked_calls);
    let reader_handle = std::thread::Builder::new()
        .name("browse-mcp-stdout".into())
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let trimmed = line.trim_end_matches(['\r', '\n']);
                        if trimmed.is_empty() {
                            continue;
                        }
                        observe_tool_response(trimmed, &out_calls, &out_tabs);
                        if !out_sender.send_text(trimmed.to_owned()) {
                            break;
                        }
                    }
                }
            }
            out_sender.close();
        })
        .ok();

    let mut initialized = false;
    conn.run(|ev| match ev {
        RawWsEvent::Text(text) => {
            if let Some(rejection) = inspect_inbound(&text, &mut initialized, &tracked_calls, &tab_browsers) {
                return sender.try_send_text(rejection);
            }
            if stdin.write_all(text.as_bytes()).is_err()
                || stdin.write_all(b"\n").is_err()
                || stdin.flush().is_err()
            {
                return false;
            }
            true
        }
        RawWsEvent::Closed { .. } => false,
    });

    drop(stdin);
    drop(_child_guard);
    if let Some(h) = reader_handle {
        h.join().ok();
    }
    initialized
}

fn id_key(id: &Value) -> Option<String> {
    match id {
        Value::Number(n) => Some(format!("n:{n}")),
        Value::String(s) => Some(format!("s:{s}")),
        _ => None,
    }
}

fn tab_arg_key(val: &Value) -> Option<String> {
    match val {
        Value::Number(n) => n.as_i64().map(|i| i.to_string()),
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        _ => None,
    }
}

fn inspect_inbound(
    text: &str,
    initialized: &mut bool,
    tracked_calls: &Mutex<HashMap<String, ()>>,
    tab_browsers: &Mutex<HashMap<String, String>>,
) -> Option<String> {
    let msg: Value = serde_json::from_str(text).ok()?;
    let method = msg.get("method").and_then(Value::as_str)?;
    if method == "notifications/initialized" {
        *initialized = true;
        return None;
    }
    if method != "tools/call" {
        return None;
    }
    let params = msg.get("params")?;
    let name = params.get("name").and_then(Value::as_str)?;
    if name == "upload" {
        let args = params.get("arguments")?;
        if upload_has_path(args) {
            return Some(tool_error_reply(msg.get("id").cloned().unwrap_or(Value::Null), UPLOAD_PATH_REFUSAL));
        }
        return None;
    }
    if !matches!(name, "navigate" | "tabs") {
        return None;
    }
    let id = msg.get("id").cloned();
    if let Some(ref raw_id) = id
        && let Some(key) = id_key(raw_id)
    {
        let mut map = lock(tracked_calls);
        if map.len() >= MAX_TRACKED_TABS {
            map.clear();
        }
        map.insert(key, ());
    }
    let args = params.get("arguments")?;
    if name == "tabs" {
        let is_new = args.get("action").and_then(Value::as_str) == Some("new");
        let has_url = args.get("url").and_then(Value::as_str).is_some();
        if !is_new && !has_url {
            return None;
        }
    }
    let url = args.get("url").and_then(Value::as_str)?;
    if !is_loopback_url(url) {
        return None;
    }

    let caller_sid = params
        .get("_meta")
        .and_then(|m| m.get(SESSION_ID_META_KEY))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let allowed = if let Some(browser) = args.get("browser").and_then(Value::as_str) {
        is_in_app_browser_name(browser)
    } else if let Some(tab_key) = args.get("tab").and_then(tab_arg_key) {
        is_existing_tab_in_app(&tab_key, caller_sid, tab_browsers)
    } else {
        is_in_app_default(caller_sid)
    };

    if allowed {
        return None;
    }
    let reply_id = id.unwrap_or(Value::Null);
    if let Some(key) = id_key(&reply_id) {
        lock(tracked_calls).remove(&key);
    }
    Some(tool_error_reply(reply_id, LOOPBACK_REFUSAL))
}

fn tool_error_reply(id: Value, text: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "content": [{ "type": "text", "text": text }],
            "isError": true,
        }
    })
    .to_string()
}

/// True when a remote `upload` call passes any filesystem path instead of inline `{ name, data }`
/// base64 objects (prevents `browse`'s `via: "copy"` fallback from reading the local laptop disk).
fn upload_has_path(args: &Value) -> bool {
    if args.get("path").is_some_and(|v| !v.is_null())
        || args.get("paths").is_some_and(|v| !v.is_null())
    {
        return true;
    }
    match args.get("files") {
        Some(Value::String(_)) => true,
        Some(Value::Array(items)) => items.iter().any(|item| !item.is_object()),
        Some(Value::Object(_)) | None | Some(Value::Null) => false,
        Some(_) => true,
    }
}

fn is_existing_tab_in_app(
    tab_key: &str,
    session_id: Option<&str>,
    tab_browsers: &Mutex<HashMap<String, String>>,
) -> bool {
    let cached = lock(tab_browsers).get(tab_key).cloned();
    if let Some(browser) = cached {
        return is_in_app_browser_name(&browser);
    }
    let Some(token) = read_relay_token() else { return false };
    let Ok(status) = fetch_extension_status_for(resolve_relay_port(), &token, true, session_id) else {
        return false;
    };
    let mut found = None;
    {
        let mut map = lock(tab_browsers);
        for (k, b) in status.targets {
            if k == tab_key {
                found = Some(b.clone());
            }
            if map.len() < MAX_TRACKED_TABS {
                map.insert(k, b);
            }
        }
    }
    found.is_some_and(|b| is_in_app_browser_name(&b))
}

fn is_in_app_default(session_id: Option<&str>) -> bool {
    let Some(token) = read_relay_token() else { return false };
    let Ok(status) = fetch_extension_status_for(resolve_relay_port(), &token, true, session_id) else {
        return false;
    };
    status.in_app_is_default
}

fn observe_tool_response(
    text: &str,
    tracked_calls: &Mutex<HashMap<String, ()>>,
    tab_browsers: &Mutex<HashMap<String, String>>,
) {
    if lock(tracked_calls).is_empty() {
        return;
    }
    let Ok(msg) = serde_json::from_str::<Value>(text) else { return };
    let Some(key) = msg.get("id").and_then(id_key) else { return };
    if lock(tracked_calls).remove(&key).is_none() {
        return;
    }
    let Some(result) = msg.get("result") else { return };
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        return;
    }
    let payload: Option<Value> = result
        .get("structuredContent")
        .filter(|v| v.is_object())
        .cloned()
        .or_else(|| {
            result
                .get("content")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|c| c.get("text"))
                .and_then(Value::as_str)
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
        });
    let Some(data) = payload else { return };
    let mut map = lock(tab_browsers);
    if map.len() >= MAX_TRACKED_TABS {
        map.clear();
    }
    record_tab_entry(&data, &mut map);
    if let Some(tabs) = data.get("tabs").and_then(Value::as_array) {
        for entry in tabs {
            record_tab_entry(entry, &mut map);
        }
    }
}

fn record_tab_entry(entry: &Value, map: &mut HashMap<String, String>) {
    let Some(browser) = entry.get("browser").and_then(Value::as_str) else { return };
    if let Some(tab) = entry.get("tab").and_then(Value::as_i64) {
        map.insert(tab.to_string(), browser.to_owned());
    }
    if let Some(slug) = entry.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        map.insert(slug.to_owned(), browser.to_owned());
    }
}

/// True when `raw` names a loopback or unspecified host (`localhost`, `*.localhost`,
/// `127.0.0.0/8`, `::1`, `0.0.0.0`, `::`, or IPv4-mapped IPv6 `::ffff:127.x.x.x` /
/// `::ffff:0.0.0.0`), case-insensitive, including bracketed IPv6 and trailing dots.
pub fn is_loopback_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let parsed = if trimmed.contains("://") {
        Url::parse(trimmed)
    } else {
        Url::parse(&format!("http://{trimmed}"))
    };
    let Ok(url) = parsed else { return false };
    let Some(host) = url.host() else { return false };
    match host {
        Host::Ipv4(ip) => is_loopback_v4(ip),
        Host::Ipv6(ip) => is_loopback_v6(ip),
        Host::Domain(dom) => {
            let clean = dom.trim_end_matches('.').trim_matches(['[', ']']);
            let bytes = clean.as_bytes();
            if clean.eq_ignore_ascii_case("localhost")
                || (bytes.len() > 10 && bytes[bytes.len() - 10..].eq_ignore_ascii_case(b".localhost"))
            {
                return true;
            }
            match clean.parse::<IpAddr>() {
                Ok(IpAddr::V4(ip)) => is_loopback_v4(ip),
                Ok(IpAddr::V6(ip)) => is_loopback_v6(ip),
                Err(_) => false,
            }
        }
    }
}

fn is_loopback_v4(ip: Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_unspecified()
}

fn is_loopback_v6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() {
        return true;
    }
    ip.to_ipv4_mapped().is_some_and(is_loopback_v4)
}

pub(super) type FolderKey = ((String, u64), String);

pub(super) fn normalize_folder_key(server: &Server, dir: &str) -> FolderKey {
    let norm = if cfg!(windows) && (dir.as_bytes().get(1) == Some(&b':') || dir.starts_with("\\\\")) {
        dir.replace('\\', "/").trim_end_matches('/').to_ascii_lowercase()
    } else {
        dir.trim_end_matches('/').to_owned()
    };
    (server.endpoint_key(), norm)
}

/// Reconciles shared remote-server `client-mcp` bridges against the currently wanted remote
/// folders, returning removed bridges so the caller can drop them outside its mutex.
pub(super) fn reconcile_bridges(
    bridges: &mut HashMap<FolderKey, RemoteMcpBridge>,
    bin: Option<&PathBuf>,
    wanted: HashMap<FolderKey, (Server, String)>,
) -> Vec<RemoteMcpBridge> {
    let mut dropped = Vec::new();
    let stale: Vec<FolderKey> = bridges.keys().filter(|k| !wanted.contains_key(*k)).cloned().collect();
    for k in stale {
        if let Some(b) = bridges.remove(&k) {
            dropped.push(b);
        }
    }
    if let Some(bin) = bin {
        for (k, (server, dir)) in wanted {
            bridges.entry(k).or_insert_with(|| RemoteMcpBridge::spawn(bin.clone(), server, dir));
        }
    }
    dropped
}
