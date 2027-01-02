//! Automatic Desktop -> `opencode-link` handoff (`POST/DELETE /api/experimental/device/self/worker`
//! + `opencode-link pubkey / add-server / remove-server / start`).
//!
//! All handoff operations run strictly in FIFO order on one dedicated background thread so
//! rapid Remove -> Undo or Enable -> Disable sequences can never race out of order.

#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::mpsc::{Sender, channel};

use opencode_kit::client::{Server, parse_p2p_url};
use opencode_kit::servers::key::base64_url_decode;
use serde::Deserialize;
use serde_json::{Value, json};

#[cfg(windows)]
const WORKER_BIN_NAME: &str = "opencode-link.exe";
#[cfg(not(windows))]
const WORKER_BIN_NAME: &str = "opencode-link";

type EnableCallback = Box<dyn FnOnce(Result<Option<String>, String>) + Send + 'static>;

enum HandoffOp {
    Enable {
        server_key: String,
        server: Server,
        server_pub_hex: Option<String>,
        relays: Vec<String>,
        on_done: EnableCallback,
    },
    Disable {
        server_key: String,
        server: Option<Server>,
        server_pub_hex: Option<String>,
    },
}

static QUEUE: OnceLock<Sender<HandoffOp>> = OnceLock::new();

fn queue() -> &'static Sender<HandoffOp> {
    QUEUE.get_or_init(|| {
        let (tx, rx) = channel::<HandoffOp>();
        let _ = std::thread::Builder::new()
            .name("opencode-link-handoff".to_owned())
            .spawn(move || {
                let mut known_pubs: HashMap<String, String> = HashMap::new();
                while let Ok(op) = rx.recv() {
                    match op {
                        HandoffOp::Enable { server_key, server, server_pub_hex, relays, on_done } => {
                            let prev_cached = known_pubs.get(&server_key).cloned();
                            let prior_keys = if server_pub_hex.is_some() || prev_cached.is_some() {
                                collect_pub_keys(
                                    [server_pub_hex.as_deref(), prev_cached.as_deref()],
                                    Some(&server_key),
                                )
                            } else {
                                BTreeSet::new()
                            };
                            let res = run_enable(server, server_pub_hex, relays);
                            match &res {
                                Ok(Some(resolved_pub)) => {
                                    known_pubs.insert(server_key, resolved_pub.clone());
                                    for old in &prior_keys {
                                        if old != resolved_pub {
                                            remove_local_server(old);
                                        }
                                    }
                                }
                                Ok(None) => {
                                    known_pubs.remove(&server_key);
                                    for old in &prior_keys {
                                        remove_local_server(old);
                                    }
                                }
                                Err(err) => {
                                    eprintln!("opencode-rune: worker handoff failed: {err}");
                                    known_pubs.remove(&server_key);
                                    for old in &prior_keys {
                                        remove_local_server(old);
                                    }
                                }
                            }
                            on_done(res);
                        }
                        HandoffOp::Disable { server_key, server, server_pub_hex } => {
                            let cached_pub = known_pubs.remove(&server_key);
                            let keys = collect_pub_keys(
                                [server_pub_hex.as_deref(), cached_pub.as_deref()],
                                Some(&server_key),
                            );
                            run_disable(server, &keys);
                        }
                    }
                }
            });
        tx
    })
}

/// Locates the `opencode-link` binary (`OPENCODE_LINK_BIN` -> executable dir ->
/// `~/.local/bin/opencode-link` -> `PATH`).
pub(crate) fn find_worker_binary() -> Option<PathBuf> {
    if let Some(env_path) = std::env::var_os("OPENCODE_LINK_BIN")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        && env_path.is_file()
    {
        return Some(env_path);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(WORKER_BIN_NAME);
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    let home = crate::dirs::home();
    if !home.is_empty() {
        let local_bin = PathBuf::from(&home).join(".local").join("bin").join(WORKER_BIN_NAME);
        if local_bin.is_file() {
            return Some(local_bin);
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(WORKER_BIN_NAME);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Whether `opencode-link` is installed on this machine and available for automatic handoff.
pub(crate) fn is_worker_available() -> bool {
    find_worker_binary().is_some()
}

#[derive(Deserialize)]
struct PubkeyOutput {
    pubkey: String,
    #[serde(default)]
    hostname: Option<String>,
    #[serde(default)]
    platform: Option<String>,
}

#[derive(Deserialize)]
struct AddServerOutput {
    #[serde(default)]
    reloaded: bool,
}

fn decode_server_pub_bytes(raw: &str) -> Option<[u8; 32]> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(bytes) = opencode_p2p::hex_decode_exact::<32>(raw) {
        return Some(bytes);
    }
    let bytes = base64_url_decode(raw)?;
    <[u8; 32]>::try_from(bytes.as_slice()).ok()
}

fn decode_server_pub_hex(raw: Option<&str>) -> Option<String> {
    decode_server_pub_bytes(raw?).map(|b| opencode_p2p::hex_encode(&b))
}

fn collect_pub_keys<'a>(
    candidates: impl IntoIterator<Item = Option<&'a str>>,
    server_url: Option<&str>,
) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for raw in candidates {
        if let Some(hex) = decode_server_pub_hex(raw) {
            keys.insert(hex);
        }
    }
    if let Some(url) = server_url
        && let Some(bytes) = parse_p2p_url(url)
    {
        keys.insert(opencode_p2p::hex_encode(&bytes));
    }
    keys
}

fn resolve_server_pub(
    server_base: &str,
    prior_hex: Option<&str>,
    resp_field: Option<&Value>,
) -> Result<String, String> {
    let resp_pub = match resp_field {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(
            decode_server_pub_bytes(s)
                .ok_or_else(|| "server response contained an invalid serverPub".to_owned())?,
        ),
        Some(_) => return Err("server response contained an invalid serverPub".to_owned()),
    };
    let resolved = if let Some(expected) = parse_p2p_url(server_base) {
        if resp_pub.is_some_and(|got| got != expected) {
            return Err("server public key does not match p2p:// address".to_owned());
        }
        expected
    } else if let Some(got) = resp_pub {
        got
    } else {
        prior_hex
            .and_then(decode_server_pub_bytes)
            .ok_or_else(|| "could not determine 64-hex server public key".to_owned())?
    };
    Ok(opencode_p2p::hex_encode(&resolved))
}

fn run_enable(server: Server, server_pub_hex: Option<String>, relays: Vec<String>) -> Result<Option<String>, String> {
    let Some(worker_bin) = find_worker_binary() else {
        return Err("opencode-link is not installed on this computer.".to_owned());
    };

    // 1. Read worker's public key only (never touches worker's private key file).
    let pub_out = Command::new(&worker_bin)
        .args(["pubkey", "--json"])
        .output()
        .map_err(|e| format!("failed to run {} pubkey --json: {e}", worker_bin.display()))?;
    if !pub_out.status.success() {
        let stderr = String::from_utf8_lossy(&pub_out.stderr);
        return Err(format!("opencode-link pubkey failed ({}): {}", pub_out.status, stderr.trim()));
    }
    let pk: PubkeyOutput = serde_json::from_slice(&pub_out.stdout)
        .map_err(|e| format!("invalid opencode-link pubkey JSON: {e}"))?;
    let hostname = pk
        .hostname
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(super::p2p_identity::local_hostname);
    let platform = pk
        .platform
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| super::p2p_identity::local_platform());

    // 2. Register worker's public key under this paired client device.
    let body = json!({
        "key": pk.pubkey,
        "name": hostname,
        "platform": platform,
    });
    let resp = match opencode_kit::async_task::block_on_fast(server.write(
        "POST",
        "/api/experimental/device/self/worker",
        Some(body),
    )) {
        Ok(resp) => resp,
        Err(e) if e.status() == Some(404)
            || (e.status() == Some(403) && e.message().is_some_and(|m| m.starts_with("Devices are disabled"))) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(format!("POST /api/experimental/device/self/worker failed: {e}")),
    };

    let data = resp.get("data").unwrap_or(&resp);
    let Some(worker_id) = data
        .get("workerId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        rollback_enable(&server, None);
        return Err("server response missing data.workerId".to_owned());
    };
    let assigned_name = data
        .get("assignedName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(worker_id);
    let resolved_pub = match resolve_server_pub(&server.base, server_pub_hex.as_deref(), data.get("serverPub")) {
        Ok(hex) => hex,
        Err(err) => {
            rollback_enable(&server, None);
            return Err(err);
        }
    };

    let first_relay = data
        .get("relayUrls")
        .and_then(Value::as_array)
        .and_then(|arr| arr.iter().filter_map(Value::as_str).map(str::trim).find(|s| !s.is_empty()))
        .map(str::to_owned)
        .or_else(|| relays.into_iter().map(|s| s.trim().to_owned()).find(|s| !s.is_empty()))
        .or_else(|| super::p2p_identity::default_relays().into_iter().next())
        .unwrap_or_else(|| opencode_p2p::DEFAULT_RELAY_URL.to_owned());

    // 3. Hand off server coordinates to opencode-link and reload running daemon.
    let add_out = match Command::new(&worker_bin)
        .args([
            "add-server",
            "--pub",
            &resolved_pub,
            "--relay",
            &first_relay,
            "--name",
            assigned_name,
            "--device-id",
            worker_id,
            "--reload",
            "--json",
        ])
        .output()
    {
        Ok(out) => out,
        Err(e) => {
            rollback_enable(&server, Some(&resolved_pub));
            return Err(format!("failed to run opencode-link add-server: {e}"));
        }
    };
    if !add_out.status.success() {
        let stderr = String::from_utf8_lossy(&add_out.stderr);
        rollback_enable(&server, Some(&resolved_pub));
        return Err(format!("opencode-link add-server failed ({}): {}", add_out.status, stderr.trim()));
    }

    let reloaded = serde_json::from_slice::<AddServerOutput>(&add_out.stdout)
        .map(|o| o.reloaded)
        .unwrap_or(false);

    // 4. Start background worker daemon immediately if no running daemon picked up the reload.
    if !reloaded {
        let start_out = match Command::new(&worker_bin).arg("start").output() {
            Ok(out) => out,
            Err(e) => {
                rollback_enable(&server, Some(&resolved_pub));
                return Err(format!("failed to run opencode-link start: {e}"));
            }
        };
        if !start_out.status.success() {
            let stderr = String::from_utf8_lossy(&start_out.stderr);
            rollback_enable(&server, Some(&resolved_pub));
            return Err(format!("opencode-link start failed ({}): {}", start_out.status, stderr.trim()));
        }
    }
    Ok(Some(resolved_pub))
}

fn remove_local_server(pub_hex: &str) {
    let Some(hex) = decode_server_pub_hex(Some(pub_hex)) else { return };
    let Some(worker_bin) = find_worker_binary() else { return };
    match Command::new(&worker_bin)
        .args(["remove-server", "--pub", &hex, "--reload", "--json"])
        .output()
    {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            eprintln!(
                "opencode-rune: opencode-link remove-server failed for {hex} ({}): {}",
                out.status,
                stderr.trim()
            );
        }
        Err(e) => {
            eprintln!("opencode-rune: failed to run opencode-link remove-server for {hex}: {e}");
        }
    }
}

fn delete_remote_worker(server: &Server) {
    if let Err(e) = opencode_kit::async_task::block_on_fast(server.write(
        "DELETE",
        "/api/experimental/device/self/worker",
        None,
    )) {
        eprintln!("opencode-rune: DELETE /api/experimental/device/self/worker failed: {e}");
    }
}

fn rollback_enable(server: &Server, server_pub_hex: Option<&str>) {
    if let Some(hex) = server_pub_hex {
        remove_local_server(hex);
    }
    delete_remote_worker(server);
}

fn run_disable(server: Option<Server>, keys: &BTreeSet<String>) {
    // Revoke locally first so a slow or unreachable server cannot delay removing local access.
    for hex in keys {
        remove_local_server(hex);
    }
    if let Some(server) = server {
        delete_remote_worker(&server);
    }
}

/// Enqueues serialized worker registration (`POST /api/experimental/device/self/worker` +
/// `opencode-link add-server --reload` + `start` if needed) and invokes `on_done` with the
/// resolved 64-hex `serverPub`, None for unsupported servers, or an error description.
pub(crate) fn enable_worker_for_server(
    server_key: String,
    server: Server,
    server_pub_hex: Option<String>,
    relays: Vec<String>,
    on_done: impl FnOnce(Result<Option<String>, String>) + Send + 'static,
) {
    let _ = queue().send(HandoffOp::Enable {
        server_key,
        server,
        server_pub_hex,
        relays,
        on_done: Box::new(on_done),
    });
}

/// Enqueues serialized worker unlinking: revokes every known local `opencode-link` key (supplied,
/// queue-cached, and `p2p://` URL key) first, then calls `DELETE /api/experimental/device/self/worker`
/// when a client `Server` is available.
pub(crate) fn disable_worker_for_server(
    server_key: String,
    server: Option<Server>,
    server_pub_hex: Option<String>,
) {
    let _ = queue().send(HandoffOp::Disable { server_key, server, server_pub_hex });
}
