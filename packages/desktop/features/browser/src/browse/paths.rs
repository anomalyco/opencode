//! `browse` CLI discovery, XDG-style relay paths, token/port resolution, relay autostart, and
//! loopback `/extension/status` queries.
//!
//! Matches `anomalyco/browse` (`browse-relay/src/{paths,port,secrets}.rs`, `browse/src/relay.rs`)
//! on all three desktop OSes.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

pub const DEFAULT_RELAY_PORT: u16 = 19988;
const STATUS_TIMEOUT: Duration = Duration::from_secs(3);
const VERSION_TIMEOUT: Duration = Duration::from_secs(2);
const BINARY_VERIFY_TIMEOUT: Duration = Duration::from_millis(1_500);
const BINARY_VERIFY_POLL: Duration = Duration::from_millis(15);
const MAX_HTTP_BODY: u64 = 1 << 20;

#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
#[cfg(windows)]
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

/// Suppresses console-window flashes on Windows for background child processes.
pub fn no_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// User home directory matching `browse` (`USERPROFILE` then `HOME` on Windows; `HOME` then
/// `USERPROFILE` on Unix).
pub fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let vars = ["USERPROFILE", "HOME"];
    #[cfg(not(windows))]
    let vars = ["HOME", "USERPROFILE"];
    for var in vars {
        if let Some(raw) = std::env::var_os(var)
            && !raw.is_empty()
        {
            let p = PathBuf::from(raw);
            if p.is_absolute() {
                return Some(p);
            }
        }
    }
    None
}

fn non_empty_env_path(name: &str) -> Option<PathBuf> {
    let raw = std::env::var_os(name)?;
    if raw.is_empty() {
        return None;
    }
    Some(PathBuf::from(raw))
}

fn abs_env_path(name: &str) -> Option<PathBuf> {
    non_empty_env_path(name).filter(|p| p.is_absolute())
}

/// XDG-style `browse` data and state directories (identical across Windows, macOS, and Linux).
#[derive(Clone, Debug)]
pub struct BrowseDirs {
    pub data: PathBuf,
    pub state: PathBuf,
}

pub fn browse_dirs() -> Option<BrowseDirs> {
    if let Some(root) = non_empty_env_path("OPENCODE_BROWSER_HOME") {
        return Some(BrowseDirs { data: root.clone(), state: root });
    }
    let home = home_dir()?;
    let data = abs_env_path("XDG_DATA_HOME")
        .map_or_else(|| home.join(".local").join("share").join("browse"), |d| d.join("browse"));
    let state = abs_env_path("XDG_STATE_HOME")
        .map_or_else(|| home.join(".local").join("state").join("browse"), |d| d.join("browse"));
    Some(BrowseDirs { data, state })
}

/// Returns `OPENCODE_BROWSER_PORT` when set to a valid non-zero `u16`.
pub fn configured_port_env() -> Option<u16> {
    let raw = std::env::var_os("OPENCODE_BROWSER_PORT")?.into_string().ok()?;
    raw.trim().parse::<u16>().ok().filter(|&p| p > 0)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RelayStateFile {
    port: u16,
    configured_port: u16,
    pid: u32,
    instance_id: String,
}

fn read_live_relay_state(dirs: &BrowseDirs, configured: u16) -> Option<RelayStateFile> {
    let path = dirs.state.join("relays").join(configured.to_string()).join("relay.json");
    let bytes = std::fs::read(path).ok()?;
    let parsed: RelayStateFile = serde_json::from_slice(&bytes).ok()?;
    if parsed.configured_port != configured
        || parsed.port == 0
        || parsed.pid == 0
        || parsed.instance_id.trim().is_empty()
    {
        return None;
    }
    browser_pane::pid_alive(parsed.pid).then_some(parsed)
}

/// Resolves the active local `browse` relay port.
pub fn resolve_relay_port() -> u16 {
    if let Some(pinned) = configured_port_env() {
        return pinned;
    }
    if let Some(dirs) = browse_dirs()
        && let Some(state) = read_live_relay_state(&dirs, DEFAULT_RELAY_PORT)
    {
        return state.port;
    }
    DEFAULT_RELAY_PORT
}

/// Reads and trims `<data>/relay-token`.
pub fn read_relay_token() -> Option<String> {
    let dirs = browse_dirs()?;
    let raw = std::fs::read_to_string(dirs.data.join("relay-token")).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn binary_name() -> &'static str {
    if cfg!(windows) { "browse.exe" } else { "browse" }
}

/// True when trimmed `stdout` matches `^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$`.
fn looks_like_semver(stdout: &str) -> bool {
    let line = stdout.trim();
    let (core, suffix) = match line.find(['-', '+']) {
        Some(idx) => (&line[..idx], &line[idx..]),
        None => (line, ""),
    };
    let mut parts = core.split('.');
    let (Some(maj), Some(min), Some(patch), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(maj) || !digits(min) || !digits(patch) {
        return false;
    }
    if suffix.is_empty() {
        return true;
    }
    let ident_ok = |s: &str| {
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    };
    if let Some(after_dash) = suffix.strip_prefix('-') {
        match after_dash.split_once('+') {
            Some((pre, build)) => ident_ok(pre) && ident_ok(build),
            None => ident_ok(after_dash),
        }
    } else if let Some(build) = suffix.strip_prefix('+') {
        ident_ok(build)
    } else {
        false
    }
}

/// Skips Debian's `browse -> xdg-open` symlink alias.
fn is_xdg_open_alias(path: &Path) -> bool {
    if let Ok(target) = std::fs::read_link(path)
        && target.file_name().is_some_and(|n| n == "xdg-open")
    {
        return true;
    }
    if let Ok(canon) = std::fs::canonicalize(path)
        && canon.file_name().is_some_and(|n| n == "xdg-open")
    {
        return true;
    }
    false
}

fn verify_browse_binary(path: &Path) -> bool {
    if !path.is_file() || is_xdg_open_alias(path) {
        return false;
    }
    let mut cmd = Command::new(path);
    cmd.arg("--version")
        .env("OPENCODE_BROWSER_AUTOSTART", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    no_window(&mut cmd);
    let Ok(mut child) = cmd.spawn() else { return false };
    let deadline = rune::time::Instant::now() + BINARY_VERIFY_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if rune::time::Instant::now() >= deadline {
                    child.kill().ok();
                    child.wait().ok();
                    return false;
                }
                std::thread::sleep(BINARY_VERIFY_POLL);
            }
            Err(_) => {
                child.kill().ok();
                child.wait().ok();
                return false;
            }
        }
    };
    if !status.success() {
        return false;
    }
    let Some(stdout) = child.stdout.take() else { return false };
    let mut buf = Vec::with_capacity(64);
    if stdout.take(256).read_to_end(&mut buf).is_err() {
        return false;
    }
    let Ok(text) = std::str::from_utf8(&buf) else { return false };
    looks_like_semver(text)
}

/// Discovers the installed `browse` binary in canonical precedence order:
/// 1. `$OPENCODE_BROWSER_HOME/bin/browse[.exe]`
/// 2. `$XDG_BIN_HOME/browse[.exe]` (if absolute)
/// 3. `<home>/.local/bin/browse[.exe]`
/// 4. `PATH` lookup (skipping `xdg-open` symlink aliases, verified via `--version`).
pub fn discover_binary() -> Option<PathBuf> {
    let name = binary_name();
    let mut candidates = Vec::with_capacity(3);
    if let Some(root) = non_empty_env_path("OPENCODE_BROWSER_HOME") {
        candidates.push(root.join("bin").join(name));
    }
    if let Some(xdg_bin) = abs_env_path("XDG_BIN_HOME") {
        candidates.push(xdg_bin.join(name));
    }
    if let Some(home) = home_dir() {
        candidates.push(home.join(".local").join("bin").join(name));
    }
    for cand in candidates {
        if verify_browse_binary(&cand) {
            return Some(cand);
        }
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let cand = dir.join(name);
        if verify_browse_binary(&cand) {
            return Some(cand);
        }
    }
    None
}

/// Builds a shared-trust `ureq::Agent` for plain loopback HTTP (no proxy, no redirects).
pub fn loopback_agent(timeout: Duration) -> ureq::Agent {
    let cfg = net_trust::agent_config_for("http://127.0.0.1")
        .http_status_as_error(false)
        .max_redirects(0)
        .max_idle_connections(0)
        .proxy(None)
        .timeout_connect(Some(timeout))
        .timeout_global(Some(timeout))
        .build();
    net_trust::build_agent(cfg)
}

/// Returns `true` if a `browse` relay responds on `GET http://127.0.0.1:<port>/version`.
pub fn relay_is_listening(port: u16) -> bool {
    let agent = loopback_agent(VERSION_TIMEOUT);
    let url = format!("http://127.0.0.1:{port}/version");
    match agent.get(&url).call() {
        Ok(resp) => resp.status().as_u16() == 200 || resp.status().as_u16() == 503,
        Err(_) => false,
    }
}

fn autostart_disabled() -> bool {
    std::env::var_os("OPENCODE_BROWSER_AUTOSTART")
        .and_then(|v| v.into_string().ok())
        .is_some_and(|v| {
        let t = v.trim();
        t == "0" || t.eq_ignore_ascii_case("false")
    })
}

/// Ensures the local `browse` relay is running when `bin` is installed, spawning `<bin> serve`
/// detached once if nothing is listening yet. Never spawns concurrently from this process.
pub fn ensure_relay_running(bin: &Path) {
    static SPAWNING: AtomicBool = AtomicBool::new(false);
    let port = resolve_relay_port();
    if relay_is_listening(port) || autostart_disabled() {
        return;
    }
    if let Some(dirs) = browse_dirs()
        && read_live_relay_state(&dirs, configured_port_env().unwrap_or(DEFAULT_RELAY_PORT)).is_some()
    {
        return;
    }
    if SPAWNING.swap(true, Ordering::AcqRel) {
        return;
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            SPAWNING.store(false, Ordering::Release);
        }
    }
    let _guard = Guard;

    if !spawn_relay_detached(bin) {
        return;
    }
    // Wait briefly (up to ~3 s) for the relay to bind and write `relay-token` / `relay.json`.
    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(100));
        let cur_port = resolve_relay_port();
        if relay_is_listening(cur_port) && read_relay_token().is_some() {
            break;
        }
    }
}

fn spawn_relay_detached(bin: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        let make = |flags: u32| {
            let mut cmd = Command::new(bin);
            cmd.arg("serve")
                .env("OPENCODE_BROWSER_MANAGED_RELAY", "1")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(flags);
            cmd
        };
        let flags = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB;
        if make(flags).spawn().is_ok() {
            return true;
        }
        make(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP).spawn().is_ok()
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        let mut cmd = Command::new(bin);
        cmd.arg("serve")
            .env("OPENCODE_BROWSER_MANAGED_RELAY", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        match cmd.spawn() {
            Ok(mut child) => {
                std::thread::Builder::new()
                    .name("browse-relay-reap".into())
                    .spawn(move || {
                        child.wait().ok();
                    })
                    .ok();
                true
            }
            Err(_) => false,
        }
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = bin;
        false
    }
}

/// Summary of `GET http://127.0.0.1:<port>/extension/status`.
#[derive(Clone, Debug, Default)]
pub struct ExtensionStatus {
    /// Chrome extension connected (`connected`).
    pub connected: bool,
    /// `pairingState` (`connected`, `paired-offline`, `unpaired`, `not-seen`, ...).
    pub pairing_state: String,
    /// True when any non-`in-app` browser/driver is currently connected.
    pub has_external_browser: bool,
    /// True when the `in-app` driver is currently connected (only populated when `include_in_app`).
    pub has_in_app: bool,
    /// True when `in-app` is connected and marked `default: true` in `browsers[]`.
    pub in_app_is_default: bool,
    /// `(tab_key, browser_id)` pairs from `targets[]` (both numeric `tab` and optional `id` slug).
    pub targets: Vec<(String, String)>,
}

impl ExtensionStatus {
    /// True when an external browser is currently connected (Chrome extension, Firefox WebExt, or
    /// another non-`in-app` driver).
    pub fn external_connected(&self) -> bool {
        self.connected || self.pairing_state == "connected" || self.has_external_browser
    }

    /// True when an external browser is already paired (connected or offline).
    pub fn external_paired_or_connected(&self) -> bool {
        self.external_connected() || self.pairing_state == "paired-offline"
    }
}

/// Queries `GET http://127.0.0.1:<port>/extension/status` with `Authorization: Bearer <token>`.
/// Pass `include_in_app = true` to send `OpenCode-Browser-Client: opencode-desktop` so `in-app`
/// and its tabs are included in `browsers[]` and `targets[]`.
pub fn fetch_extension_status(
    port: u16,
    token: &str,
    include_in_app: bool,
) -> Result<ExtensionStatus, String> {
    fetch_extension_status_for(port, token, include_in_app, None)
}

/// Like [`fetch_extension_status`], also forwarding `OpenCode-Browser-Session` when `session_id`
/// is a valid session identifier so the relay includes `in-app` and its tabs for that caller.
pub fn fetch_extension_status_for(
    port: u16,
    token: &str,
    include_in_app: bool,
    session_id: Option<&str>,
) -> Result<ExtensionStatus, String> {
    let agent = loopback_agent(STATUS_TIMEOUT);
    let url = format!("http://127.0.0.1:{port}/extension/status");
    let mut req = agent
        .get(&url)
        .header("Host", &format!("127.0.0.1:{port}"))
        .header("Authorization", &format!("Bearer {token}"));
    if include_in_app {
        req = req.header("OpenCode-Browser-Client", "opencode-desktop");
        if let Some(sid) = session_id.filter(|s| super::sessions::is_valid_session_id(s)) {
            req = req.header("OpenCode-Browser-Session", sid);
        }
    }
    let mut resp = req.call().map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    if status != 200 {
        return Err(format!("HTTP {status}"));
    }
    let mut body = Vec::new();
    resp.body_mut()
        .as_reader()
        .take(MAX_HTTP_BODY + 1)
        .read_to_end(&mut body)
        .map_err(|e| e.to_string())?;
    if body.len() as u64 > MAX_HTTP_BODY {
        return Err("extension/status response too large".into());
    }
    let val: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    let connected = val.get("connected").and_then(Value::as_bool).unwrap_or(false);
    let pairing_state = val
        .get("pairingState")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let mut has_external_browser = connected;
    let mut has_in_app = false;
    let mut in_app_is_default = false;
    if let Some(browsers) = val.get("browsers").and_then(Value::as_array) {
        for b in browsers {
            let is_conn = b.get("connected").and_then(Value::as_bool).unwrap_or(false);
            if !is_conn {
                continue;
            }
            let id = b.get("id").and_then(Value::as_str).unwrap_or("");
            if id == "in-app" {
                has_in_app = true;
                if b.get("default").and_then(Value::as_bool) == Some(true) {
                    in_app_is_default = true;
                }
            } else if !id.is_empty() {
                has_external_browser = true;
            }
        }
    }
    let mut targets = Vec::new();
    if let Some(arr) = val.get("targets").and_then(Value::as_array) {
        for t in arr {
            let Some(browser) = t.get("browser").and_then(Value::as_str) else { continue };
            if let Some(tab) = t.get("tab").and_then(Value::as_i64) {
                targets.push((tab.to_string(), browser.to_owned()));
            }
            if let Some(slug) = t.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                targets.push((slug.to_owned(), browser.to_owned()));
            }
        }
    }
    Ok(ExtensionStatus {
        connected,
        pairing_state,
        has_external_browser,
        has_in_app,
        in_app_is_default,
        targets,
    })
}

/// True when `name` refers to the embedded `in-app` driver (matching `browse`'s `is_in_app_name`).
pub fn is_in_app_browser_name(name: &str) -> bool {
    let t = name.trim();
    t.eq_ignore_ascii_case("in-app")
        || t.eq_ignore_ascii_case("OpenCode Desktop (in-app)")
        || t == "driver:in-app"
}
