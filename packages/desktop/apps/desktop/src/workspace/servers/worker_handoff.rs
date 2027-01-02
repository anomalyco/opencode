//! Automatic Desktop -> `opencode-link` handoff on initial server pairing/add.
//!
//! When `opencode-link` is installed and the server advertises
//! `experimental.devices.p2pPairing === true` with a non-empty `relays` list, Desktop requests a
//! single-use worker-only pairing code (`POST /api/experimental/pair` `{ workerOnly: true }`) and
//! runs `opencode-link join --install [--relay <first>] -- <code>`. The worker is stored as its
//! own `device` row on the server, separate from this Desktop client.
//!
//! All handoff operations run strictly in FIFO order on one dedicated background thread so
//! rapid Remove -> Undo sequences can never race out of order.

#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::Duration;

use opencode_kit::client::{Server, parse_p2p_url};
use serde_json::{Value, json};

#[cfg(windows)]
const WORKER_BIN_NAME: &str = "opencode-link.exe";
#[cfg(not(windows))]
const WORKER_BIN_NAME: &str = "opencode-link";

const JOIN_TIMEOUT: Duration = Duration::from_secs(60);
const REMOVE_TIMEOUT: Duration = Duration::from_secs(15);
const STDERR_CAP: u64 = 64 << 10;
const WAIT_SLICE: Duration = Duration::from_millis(250);

/// Result of attempting an initial `opencode-link` join for a newly added server.
pub(crate) enum EnableOutcome {
    /// `opencode-link join --install` succeeded.
    Joined { server_pub: Option<String> },
    /// `opencode-link` is absent, or the server does not support P2P pairing with a relay.
    Skipped,
}

type EnableCallback = Box<dyn FnOnce(Result<EnableOutcome, String>) + Send + 'static>;

enum HandoffOp {
    Enable {
        server_key: String,
        server: Server,
        server_pub_hex: Option<String>,
        on_done: EnableCallback,
    },
    Disable {
        server_key: String,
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
                        HandoffOp::Enable { server_key, server, server_pub_hex, on_done } => {
                            let res = run_enable(server, server_pub_hex);
                            match &res {
                                Ok(EnableOutcome::Joined { server_pub: Some(resolved_pub) }) => {
                                    known_pubs.insert(server_key, resolved_pub.clone());
                                }
                                Ok(EnableOutcome::Joined { server_pub: None } | EnableOutcome::Skipped) => {}
                                Err(err) => {
                                    // Never delete an existing local opencode-link server entry on failure.
                                    eprintln!("opencode-rune: worker handoff failed: {err}");
                                }
                            }
                            on_done(res);
                        }
                        HandoffOp::Disable { server_key, server_pub_hex } => {
                            let cached_pub = known_pubs.remove(&server_key);
                            let keys = collect_pub_keys(
                                [server_pub_hex.as_deref(), cached_pub.as_deref()],
                                Some(&server_key),
                            );
                            for hex in &keys {
                                remove_local_server(hex);
                            }
                        }
                    }
                }
            });
        tx
    })
}

/// Locates the `opencode-link` binary (`OPENCODE_LINK_BIN` -> bundled executable dir /
/// Linux `../lib/<exe>/` -> `~/.local/bin/opencode-link` -> absolute `PATH` entries).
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
        #[cfg(all(unix, not(target_os = "macos")))]
        if let (Some(prefix_dir), Some(exe_name)) = (dir.parent(), exe.file_name()) {
            let bundled = prefix_dir.join("lib").join(exe_name).join(WORKER_BIN_NAME);
            if bundled.is_file() {
                return Some(bundled);
            }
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
            if !dir.is_absolute() {
                continue;
            }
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

fn decode_server_pub_hex(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    opencode_p2p::hex_decode_exact::<32>(raw).ok().map(|b| opencode_p2p::hex_encode(&b))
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

fn encode_path_segment(raw: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn run_worker_cmd(worker_bin: &Path, args: &[&str], timeout: Duration) -> Result<(), String> {
    let sub = args.first().copied().unwrap_or("");
    let mut cmd = Command::new(worker_bin);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to run {} {sub}: {e}", worker_bin.display()))?;
    let mut stderr = child.stderr.take();
    let (tx, rx) = channel();
    let _ = std::thread::Builder::new()
        .name("opencode-link-stderr".to_owned())
        .spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut err) = stderr {
                let _ = err.take(STDERR_CAP).read_to_end(&mut buf);
            }
            let _ = tx.send(buf);
        });

    let deadline = rune::time::Instant::now() + timeout;
    let mut stderr_bytes: Option<Vec<u8>> = None;
    let status = loop {
        let now = rune::time::Instant::now();
        if now >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("opencode-link {sub} timed out after {}s", timeout.as_secs()));
        }
        let slice = deadline.saturating_duration_since(now).min(WAIT_SLICE);
        if stderr_bytes.is_none() {
            match rx.recv_timeout(slice) {
                Ok(buf) => stderr_bytes = Some(buf),
                Err(RecvTimeoutError::Disconnected) => stderr_bytes = Some(Vec::new()),
                Err(RecvTimeoutError::Timeout) => {}
            }
        } else {
            std::thread::sleep(slice.min(Duration::from_millis(20)));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("failed waiting for opencode-link {sub}: {e}"));
            }
        }
    };

    if status.success() {
        return Ok(());
    }
    let bytes = stderr_bytes.unwrap_or_else(|| rx.recv_timeout(WAIT_SLICE).unwrap_or_default());
    let detail = String::from_utf8_lossy(&bytes);
    let detail = detail.trim();
    if detail.is_empty() {
        Err(format!("opencode-link {sub} failed ({status})"))
    } else {
        Err(format!("opencode-link {sub} failed ({status}): {detail}"))
    }
}

fn cancel_pair(server: &Server, id: &str) {
    let path = format!("/api/experimental/pair/{}", encode_path_segment(id));
    let _ = opencode_kit::async_task::block_on_fast(server.write("DELETE", &path, None));
}

fn run_enable(server: Server, server_pub_hex: Option<String>) -> Result<EnableOutcome, String> {
    let Some(worker_bin) = find_worker_binary() else {
        return Ok(EnableOutcome::Skipped);
    };

    // 1. Confirm the server advertises P2P pairing and at least one relay (never substitute a
    //    default relay when `relays` is empty).
    let info = opencode_kit::async_task::block_on_fast(server.get("/api/info"))
        .map_err(|e| format!("GET /api/info failed: {e}"))?;
    let Some(devices) = info.get("experimental").and_then(|e| e.get("devices")) else {
        return Ok(EnableOutcome::Skipped);
    };
    if devices.get("p2pPairing").and_then(Value::as_bool) != Some(true) {
        return Ok(EnableOutcome::Skipped);
    }
    let Some(first_relay) = devices
        .get("relays")
        .and_then(Value::as_array)
        .and_then(|arr| arr.iter().filter_map(Value::as_str).map(str::trim).find(|s| !s.is_empty()))
        .map(str::to_owned)
    else {
        return Ok(EnableOutcome::Skipped);
    };

    // 2. Issue a single-use worker-only pairing code.
    let resp = match opencode_kit::async_task::block_on_fast(server.write(
        "POST",
        "/api/experimental/pair",
        Some(json!({ "workerOnly": true })),
    )) {
        Ok(resp) => resp,
        Err(e)
            if e.status() == Some(404)
                || (e.status() == Some(403)
                    && e.message().is_some_and(|m| m.starts_with("Devices are disabled"))) =>
        {
            return Ok(EnableOutcome::Skipped);
        }
        Err(e) => return Err(format!("POST /api/experimental/pair failed: {e}")),
    };

    let data = resp.get("data").unwrap_or(&resp);
    let pair_id = data
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let Some(code) = data
        .get("code")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        if let Some(id) = pair_id.as_deref() {
            cancel_pair(&server, id);
        }
        return Err("server response missing data.code".to_owned());
    };

    // 3. Join via `opencode-link join --install` so the worker registers as its own row and
    //    survives a reboot.
    let mut args = vec!["join", "--install"];
    if first_relay != opencode_p2p::DEFAULT_RELAY_URL {
        args.push("--relay");
        args.push(&first_relay);
    }
    args.push("--");
    args.push(code);

    if let Err(err) = run_worker_cmd(&worker_bin, &args, JOIN_TIMEOUT) {
        if let Some(id) = pair_id.as_deref() {
            cancel_pair(&server, id);
        }
        return Err(err);
    }

    let server_pub = decode_server_pub_hex(data.get("serverPub").and_then(Value::as_str))
        .or_else(|| parse_p2p_url(&server.base).map(|b| opencode_p2p::hex_encode(&b)))
        .or_else(|| decode_server_pub_hex(server_pub_hex.as_deref()));
    Ok(EnableOutcome::Joined { server_pub })
}

fn remove_local_server(pub_hex: &str) {
    let Some(hex) = decode_server_pub_hex(Some(pub_hex)) else { return };
    let Some(worker_bin) = find_worker_binary() else { return };
    if let Err(err) = run_worker_cmd(&worker_bin, &["remove-server", "--pub", &hex, "--reload", "--json"], REMOVE_TIMEOUT) {
        eprintln!("opencode-rune: {err} (server {hex})");
    }
}

/// Enqueues serialized worker enrollment (`POST /api/experimental/pair` `{ workerOnly: true }` +
/// `opencode-link join --install`) for a newly added server.
pub(crate) fn enable_worker_for_server(
    server_key: String,
    server: Server,
    server_pub_hex: Option<String>,
    on_done: impl FnOnce(Result<EnableOutcome, String>) + Send + 'static,
) {
    let _ = queue().send(HandoffOp::Enable {
        server_key,
        server,
        server_pub_hex,
        on_done: Box::new(on_done),
    });
}

/// Enqueues serialized local `opencode-link remove-server --pub <hex>` for every known server key
/// (supplied, queue-cached, and `p2p://` URL key).
pub(crate) fn disable_worker_for_server(server_key: String, server_pub_hex: Option<String>) {
    let _ = queue().send(HandoffOp::Disable { server_key, server_pub_hex });
}
