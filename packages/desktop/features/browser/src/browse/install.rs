//! Silent `browse` discovery, `--no-setup` background installation, and one-time post-install
//! live `PUT /api/experimental/mcp/browse` registration for open local server folders.
//!
//! Never edits `opencode.jsonc`, never modifies `PATH`, and never opens a pairing popup.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use opencode_kit::client::{PluginEndpoint, Server};
use opencode_kit::model::PluginState;
use rune::time::Instant;
use serde_json::{Map, Value, json};

use super::paths::{configured_port_env, discover_binary, home_dir, no_window};

#[cfg(windows)]
const INSTALL_URL: &str = "https://opencode.ai/browse/install.ps1";
#[cfg(not(windows))]
const INSTALL_URL: &str = "https://opencode.ai/browse/install";

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_SCRIPT_BYTES: u64 = 1 << 20;
const RETRY_BASE: Duration = Duration::from_secs(60);
const RETRY_MAX: Duration = Duration::from_secs(900);

/// Explicit lifecycle state machine for `browse` discovery and silent `--no-setup` install.
#[derive(Clone, Debug, Default)]
pub enum InstallState {
    #[default]
    Idle,
    Discovering {
        attempt: u32,
    },
    Installing {
        attempt: u32,
    },
    Ready {
        bin: PathBuf,
        freshly_installed: bool,
    },
    Failed {
        reason: String,
        retry_at: Instant,
        attempt: u32,
    },
    Disabled,
}

pub enum InstallEvent {
    Start { allow_install: bool },
    Disable,
    Found(PathBuf),
    Missing { allow_install: bool },
    Installed(PathBuf),
    InstallFailed { reason: String, now: Instant },
    RetryTick { now: Instant, allow_install: bool },
    Registered,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallEffect {
    None,
    SpawnDiscover { allow_install: bool },
    SpawnInstall,
    Ready { bin: PathBuf, register_live: bool },
}

fn retry_delay(attempt: u32) -> Duration {
    let shift = attempt.min(4);
    RETRY_BASE.saturating_mul(1u32 << shift).min(RETRY_MAX)
}

pub fn step_install(state: &mut InstallState, event: InstallEvent) -> InstallEffect {
    match event {
        InstallEvent::Disable => {
            *state = InstallState::Disabled;
            InstallEffect::None
        }
        InstallEvent::Start { allow_install } => {
            if !matches!(*state, InstallState::Idle) {
                return InstallEffect::None;
            }
            *state = InstallState::Discovering { attempt: 0 };
            InstallEffect::SpawnDiscover { allow_install }
        }
        InstallEvent::Found(bin) => {
            if !matches!(*state, InstallState::Discovering { .. }) {
                return InstallEffect::None;
            }
            *state = InstallState::Ready { bin: bin.clone(), freshly_installed: false };
            InstallEffect::Ready { bin, register_live: false }
        }
        InstallEvent::Missing { allow_install } => {
            let InstallState::Discovering { attempt } = *state else {
                return InstallEffect::None;
            };
            if allow_install {
                *state = InstallState::Installing { attempt };
                InstallEffect::SpawnInstall
            } else {
                *state = InstallState::Disabled;
                InstallEffect::None
            }
        }
        InstallEvent::Installed(bin) => {
            if !matches!(*state, InstallState::Installing { .. }) {
                return InstallEffect::None;
            }
            *state = InstallState::Ready { bin: bin.clone(), freshly_installed: true };
            InstallEffect::Ready { bin, register_live: true }
        }
        InstallEvent::InstallFailed { reason, now } => {
            let attempt = match *state {
                InstallState::Installing { attempt } | InstallState::Failed { attempt, .. } => {
                    attempt.saturating_add(1)
                }
                _ => return InstallEffect::None,
            };
            *state = InstallState::Failed {
                reason,
                retry_at: now + retry_delay(attempt.saturating_sub(1)),
                attempt,
            };
            InstallEffect::None
        }
        InstallEvent::RetryTick { now, allow_install } => {
            let InstallState::Failed { retry_at, attempt, .. } = *state else {
                return InstallEffect::None;
            };
            if !allow_install || now < retry_at {
                return InstallEffect::None;
            }
            *state = InstallState::Discovering { attempt };
            InstallEffect::SpawnDiscover { allow_install }
        }
        InstallEvent::Registered => {
            if let InstallState::Ready { freshly_installed, .. } = state {
                *freshly_installed = false;
            }
            InstallEffect::None
        }
    }
}

/// Maps Desktop's `OPENCODE_RUNE_BUILD_CHANNEL` to `browse`'s installer `--channel` value.
pub fn browse_channel_for(build_channel: &str) -> &'static str {
    match build_channel.trim() {
        "dev" => "dev",
        "stable" | "latest" => "stable",
        _ if cfg!(debug_assertions) => "dev",
        _ => "stable",
    }
}

fn download_installer_script() -> Result<Vec<u8>, String> {
    let cfg = net_trust::agent_config_for(INSTALL_URL)
        .http_status_as_error(false)
        .max_redirects(5)
        .max_idle_connections(0)
        .timeout_connect(Some(DOWNLOAD_TIMEOUT))
        .timeout_global(Some(DOWNLOAD_TIMEOUT))
        .build();
    let agent = net_trust::build_agent(cfg);
    let mut resp = agent.get(INSTALL_URL).call().map_err(|e| format!("download failed: {e}"))?;
    let status = resp.status().as_u16();
    if status != 200 {
        return Err(format!("installer returned HTTP {status}"));
    }
    let mut body = Vec::new();
    resp.body_mut()
        .as_reader()
        .take(MAX_SCRIPT_BYTES + 1)
        .read_to_end(&mut body)
        .map_err(|e| format!("read failed: {e}"))?;
    if body.is_empty() || body.len() as u64 > MAX_SCRIPT_BYTES {
        return Err("installer script size out of bounds".into());
    }
    Ok(body)
}

struct TempScript(PathBuf);

impl Drop for TempScript {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).ok();
    }
}

fn write_temp_script(bytes: &[u8]) -> Result<TempScript, String> {
    let mut nonce = [0u8; 8];
    getrandom::fill(&mut nonce).map_err(|e| format!("rng failed: {e}"))?;
    let hex: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
    let ext = if cfg!(windows) { "ps1" } else { "sh" };
    let path = std::env::temp_dir().join(format!("opencode-browse-install-{hex}.{ext}"));
    std::fs::write(&path, bytes).map_err(|e| format!("write temp script failed: {e}"))?;
    Ok(TempScript(path))
}

#[cfg(windows)]
fn find_powershell() -> &'static str {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if dir.join("pwsh.exe").is_file() {
                return "pwsh.exe";
            }
        }
    }
    "powershell.exe"
}

#[cfg(not(windows))]
fn find_shell() -> &'static str {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if dir.join("bash").is_file() {
                return "bash";
            }
        }
    }
    "sh"
}

/// Downloads and executes `browse`'s official installer with `--no-setup --channel <channel>`,
/// then verifies the installed binary via [`discover_binary`].
pub fn run_silent_install(build_channel: &str) -> Result<PathBuf, String> {
    let channel = browse_channel_for(build_channel);
    let bytes = download_installer_script()?;
    let script = write_temp_script(&bytes)?;

    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new(find_powershell());
        c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&script.0)
            .args(["--no-setup", "--channel", channel]);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = Command::new(find_shell());
        c.arg(&script.0).args(["--no-setup", "--channel", channel]);
        c
    };

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    no_window(&mut cmd);

    let out = cmd.output().map_err(|e| format!("spawn installer failed: {e}"))?;
    if !out.status.success() {
        let code = out.status.code().unwrap_or(-1);
        let snippet = output_tail(&out.stderr, &out.stdout);
        return Err(if snippet.is_empty() {
            format!("installer exited with code {code}")
        } else {
            format!("installer exited with code {code}: {snippet}")
        });
    }
    discover_binary().ok_or_else(|| {
        // `install.ps1` prints errors via `Write-Host` (stdout) and can exit 0 without installing.
        let snippet = output_tail(&out.stderr, &out.stdout);
        if snippet.is_empty() {
            "installer succeeded but browse binary was not found".into()
        } else {
            format!("installer succeeded but browse binary was not found: {snippet}")
        }
    })
}

fn output_tail(stderr: &[u8], stdout: &[u8]) -> String {
    const MAX_CHARS: usize = 300;
    let tail = |raw: &[u8]| {
        let text = String::from_utf8_lossy(raw);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        let len = trimmed.chars().count();
        trimmed.chars().skip(len.saturating_sub(MAX_CHARS)).collect()
    };
    let err = tail(stderr);
    if !err.is_empty() { err } else { tail(stdout) }
}

/// Builds the `Mcp.LocalConfig` JSON object for `PUT /api/experimental/mcp/browse`.
pub fn local_mcp_config(bin: &Path) -> Value {
    let mut env = Map::new();
    env.insert("OPENCODE_BROWSER_RUNTIME".into(), Value::String("auto-update".into()));
    if let Some(port) = configured_port_env() {
        env.insert("OPENCODE_BROWSER_PORT".into(), Value::String(port.to_string()));
    }
    let mut cfg = json!({
        "type": "local",
        "command": [bin.to_string_lossy().into_owned(), "mcp"],
        "pool": true,
        "environment": env,
    });
    if let Some(home) = home_dir() {
        cfg["cwd"] = Value::String(home.to_string_lossy().into_owned());
    }
    cfg
}

/// One-time post-install live registration on each currently open **local** server folder.
/// Respects `plugins: ["-opencode.browse"]` and any existing user `mcp.servers.browse`.
/// Future restarts skip this because `opencode.browse` loads `browse` at startup.
pub fn register_fresh_install(bin: PathBuf, local_folders: Vec<(Server, String)>) {
    if local_folders.is_empty() {
        return;
    }
    std::thread::Builder::new()
        .name("browse-mcp-register".into())
        .spawn(move || {
            let config = local_mcp_config(&bin);
            for (server, dir) in local_folders {
                if dir.is_empty() || !server.is_local() {
                    continue;
                }
                let plugins = opencode_kit::async_task::block_on_fast(server.list_plugins(Some(&dir)));
                let browse_plugin_active = match plugins {
                    Ok(PluginEndpoint::Supported(list)) => list.iter().any(|p| {
                        p.id.as_deref() == Some("opencode.browse")
                            && matches!(p.state, PluginState::Active)
                    }),
                    _ => false,
                };
                if !browse_plugin_active {
                    continue;
                }
                let Ok(existing) =
                    opencode_kit::async_task::block_on_fast(server.mcp_servers(Some(&dir)))
                else {
                    continue;
                };
                if existing.iter().any(|m| m.name == "browse") {
                    continue;
                }
                opencode_kit::async_task::block_on_fast(server.mcp_add(
                    "browse",
                    Some(&dir),
                    config.clone(),
                ))
                .ok();
            }
        })
        .ok();
}
