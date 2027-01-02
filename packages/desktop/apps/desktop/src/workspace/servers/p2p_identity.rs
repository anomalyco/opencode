//! Persistent Desktop `blood-p2p` client identity (`p2p-identity.key`, `0600`) and helpers for
//! constructing `opencode_kit::client::Server::p2p(...)` connections from saved `p2p://` entries.

#![forbid(unsafe_code)]

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

use opencode_kit::client::{P2pServerConfig, Server, parse_p2p_url};
use opencode_servers::ServerConn;

const IDENTITY_FILE: &str = "p2p-identity.key";

static SEED: OnceLock<[u8; 32]> = OnceLock::new();
static SEED_LOCK: Mutex<()> = Mutex::new(());

fn identity_path() -> Result<PathBuf, String> {
    let dir = (super::adapter::server_env().data_dir)()
        .ok_or_else(|| "cannot resolve Desktop data directory for p2p identity".to_owned())?;
    Ok(dir.join(IDENTITY_FILE))
}

fn parse_seed_bytes(raw: &[u8]) -> Option<[u8; 32]> {
    if raw.len() == 32 {
        let mut out = [0u8; 32];
        out.copy_from_slice(raw);
        return Some(out);
    }
    let text = std::str::from_utf8(raw).ok()?.trim();
    opencode_p2p::hex_decode_exact::<32>(text).ok()
}

fn write_seed_atomic(path: &Path, seed: &[u8; 32]) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let nonce = opencode_p2p::random_bytes::<8>()
        .map(|b| opencode_p2p::hex_encode(&b))
        .map_err(|e| io::Error::other(e.to_string()))?;
    let tmp = parent.join(format!("{IDENTITY_FILE}.tmp.{}.{nonce}", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_res = (|| -> io::Result<()> {
        let mut file = opts.open(&tmp)?;
        let hex = opencode_p2p::hex_encode(seed);
        file.write_all(hex.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_res
}

/// Loads or creates Desktop's persistent 32-byte Ed25519 P2P client seed (`0600` on Unix),
/// cached process-wide so every paired server shares one stable device identity.
pub(crate) fn load_or_create_seed() -> Result<[u8; 32], String> {
    if let Some(seed) = SEED.get() {
        return Ok(*seed);
    }
    let _guard = SEED_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(seed) = SEED.get() {
        return Ok(*seed);
    }
    let path = identity_path()?;
    match fs::read(&path) {
        Ok(raw) => {
            let seed = parse_seed_bytes(&raw)
                .ok_or_else(|| format!("corrupt p2p identity file {}", path.display()))?;
            let _ = SEED.set(seed);
            return Ok(*SEED.get().unwrap_or(&seed));
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("failed to read {}: {err}", path.display())),
    }
    let generated = opencode_p2p::random_bytes::<32>()
        .map_err(|e| format!("failed to generate p2p identity seed: {e}"))?;
    write_seed_atomic(&path, &generated)
        .map_err(|err| format!("failed to persist {}: {err}", path.display()))?;
    let _ = SEED.set(generated);
    Ok(*SEED.get().unwrap_or(&generated))
}

/// Disconnects any pooled `blood-p2p` connection for a removed `p2p://<64-hex>` server without
/// creating a local identity if none has been loaded yet.
pub(crate) fn disconnect_url(url: &str, relays: Option<&[String]>) {
    let (Some(server_pub), Some(&seed)) = (parse_p2p_url(url), SEED.get()) else { return };
    let relays = relays.filter(|r| !r.is_empty()).map(<[String]>::to_vec).unwrap_or_else(default_relays);
    opencode_p2p::P2pClient::shared().disconnect(&opencode_p2p::P2pTarget::new(server_pub, relays, seed));
}

/// Default `blood-p2p` signaling/relay URLs (`OPENCODE_P2P_RELAY` env override or
/// `wss://p2p.anoma.ly/ws`).
pub(crate) fn default_relays() -> Vec<String> {
    if let Some(raw) = std::env::var_os("OPENCODE_P2P_RELAY").and_then(|v| v.into_string().ok()) {
        let parsed: Vec<String> = raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if !parsed.is_empty() {
            return parsed;
        }
    }
    vec![opencode_p2p::DEFAULT_RELAY_URL.to_owned()]
}

/// Best-effort local hostname for device enrollment display names.
pub(crate) fn local_hostname() -> String {
    for var in ["HOSTNAME", "COMPUTERNAME"] {
        if let Some(val) = std::env::var_os(var)
            .and_then(|v| v.into_string().ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
        {
            return val;
        }
    }
    #[cfg(target_os = "linux")]
    if let Ok(text) = fs::read_to_string("/etc/hostname") {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    if let Ok(out) = std::process::Command::new("hostname").output()
        && out.status.success()
        && let Ok(text) = String::from_utf8(out.stdout)
    {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    "desktop".to_owned()
}

/// Platform identifier matching `opencode-link` (`darwin/arm64`, `linux/x64`, `win32/x64`, …).
pub(crate) fn local_platform() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "darwin/arm64",
        ("macos", "x86_64") => "darwin/x64",
        ("linux", "x86_64") => "linux/x64",
        ("linux", "aarch64") => "linux/arm64",
        ("windows", "x86_64") => "win32/x64",
        ("windows", "aarch64") => "win32/arm64",
        _ => concat!(env!("CARGO_PKG_NAME")),
    }
}

/// Builds a direct `blood-p2p` [`Server`] for a `p2p://<64-hex>` [`ServerConn`], or `None` for
/// non-P2P connections or if the local P2P identity cannot be loaded.
pub(crate) fn client_server(conn: &ServerConn) -> Option<Server> {
    let server_pub = conn.p2p_pub()?;
    let relays = if conn.relays().is_empty() {
        default_relays()
    } else {
        conn.relays().to_vec()
    };
    let seed = load_or_create_seed().ok()?;
    Some(Server::p2p(P2pServerConfig::new(server_pub, relays, seed)))
}

/// Builds a direct `blood-p2p` [`Server`] from a raw `p2p://<64-hex>` URL and optional relay list.
pub(crate) fn client_server_for_url(url: &str, relays: Option<&[String]>) -> Option<Server> {
    let server_pub = parse_p2p_url(url)?;
    let relays = relays
        .filter(|r| !r.is_empty())
        .map(<[String]>::to_vec)
        .unwrap_or_else(default_relays);
    let seed = load_or_create_seed().ok()?;
    Some(Server::p2p(P2pServerConfig::new(server_pub, relays, seed)))
}