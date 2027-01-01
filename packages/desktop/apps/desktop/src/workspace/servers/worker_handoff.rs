//! Automatic Desktop -> `opencode-link` handoff (`POST/DELETE /api/experimental/device/self/worker`
//! + `opencode-link pubkey / add-server / remove-server / start`).
//!
//! All handoff operations run strictly in FIFO order on one dedicated background thread so
//! rapid Remove -> Undo or Enable -> Disable sequences can never race out of order.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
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
        server: Server,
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
                let mut known_pubs: std::collections::HashMap<String, String> =
                    std::collections::HashMap::new();
                while let Ok(op) = rx.recv() {
                    match op {
                        HandoffOp::Enable { server_key, server, server_pub_hex, relays, on_done } => {
                            let res = run_enable(server, server_pub_hex, relays);
                            match &res {
                                Ok(None) => {}
                                Ok(Some(resolved_pub)) => {
                                    known_pubs.insert(server_key, resolved_pub.clone());
                                }
                                Err(err) => {
                                    eprintln!("opencode-rune: worker handoff failed: {err}");
                                }
                            }
                            on_done(res);
                        }
                        HandoffOp::Disable { server_key, server, server_pub_hex } => {
                            let cached_pub = known_pubs.remove(&server_key);
                            let effective_pub = server_pub_hex.or(cached_pub);
                            run_disable(server, effective_pub);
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

fn decode_server_pub_hex(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    if opencode_p2p::hex_decode_exact::<32>(raw).is_ok() {
        return Some(raw.to_ascii_lowercase());
    }
    let bytes = base64_url_decode(raw)?;
    if bytes.len() != 32 {
        return None;
    }
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&bytes);
    Some(opencode_p2p::hex_encode(&arr))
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
    let resolved_pub = decode_server_pub_hex(data.get("serverPub").and_then(Value::as_str))
        .or_else(|| server_pub_hex.as_deref().and_then(|s| decode_server_pub_hex(Some(s))))
        .or_else(|| parse_p2p_url(&server.base).map(|b| opencode_p2p::hex_encode(&b)));
    let Some(worker_id) = data
        .get("workerId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        rollback_enable(&server, &worker_bin, None);
        return Err("server response missing data.workerId".to_owned());
    };
    let assigned_name = data
        .get("assignedName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(worker_id);
    let Some(resolved_pub) = resolved_pub else {
        rollback_enable(&server, &worker_bin, None);
        return Err("could not determine 64-hex server public key".to_owned());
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
            rollback_enable(&server, &worker_bin, Some(&resolved_pub));
            return Err(format!("failed to run opencode-link add-server: {e}"));
        }
    };
    if !add_out.status.success() {
        let stderr = String::from_utf8_lossy(&add_out.stderr);
        rollback_enable(&server, &worker_bin, Some(&resolved_pub));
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
                rollback_enable(&server, &worker_bin, Some(&resolved_pub));
                return Err(format!("failed to run opencode-link start: {e}"));
            }
        };
        if !start_out.status.success() {
            let stderr = String::from_utf8_lossy(&start_out.stderr);
            rollback_enable(&server, &worker_bin, Some(&resolved_pub));
            return Err(format!("opencode-link start failed ({}): {}", start_out.status, stderr.trim()));
        }
    }
    Ok(Some(resolved_pub))
}

fn rollback_enable(server: &Server, worker_bin: &Path, server_pub_hex: Option<&str>) {
    if let Some(hex) = server_pub_hex {
        let _ = Command::new(worker_bin)
            .args(["remove-server", "--pub", hex, "--reload", "--json"])
            .output();
    }
    let _ = opencode_kit::async_task::block_on_fast(server.write(
        "DELETE",
        "/api/experimental/device/self/worker",
        None,
    ));
}

fn run_disable(server: Server, server_pub_hex: Option<String>) {
    let pub_hex = server_pub_hex
        .as_deref()
        .and_then(|s| decode_server_pub_hex(Some(s)))
        .or_else(|| parse_p2p_url(&server.base).map(|b| opencode_p2p::hex_encode(&b)));
    let _ = opencode_kit::async_task::block_on_fast(server.write(
        "DELETE",
        "/api/experimental/device/self/worker",
        None,
    ));
    if let (Some(hex), Some(worker_bin)) = (pub_hex, find_worker_binary()) {
        let _ = Command::new(&worker_bin)
            .args(["remove-server", "--pub", &hex, "--reload", "--json"])
            .output();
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

/// Enqueues serialized worker unlinking (`DELETE /api/experimental/device/self/worker` +
/// `opencode-link remove-server --pub <hex> --reload`), best-effort. Falls back to the
/// queue-cached `resolved_pub` for `server_key` when a preceding `Enable` was still in flight.
pub(crate) fn disable_worker_for_server(
    server_key: String,
    server: Server,
    server_pub_hex: Option<String>,
) {
    let _ = queue().send(HandoffOp::Disable { server_key, server, server_pub_hex });
}