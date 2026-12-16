//! Resolves, stages, and cleans up the opencode CLI executable used to run
//! opencode serve --service (packages/desktop/src/main/service/desktop-cli.ts,
//! desktop-cli-state.ts, cli-version.ts, cli-stages.ts).
//!
//! When a bundled opencode-cli is shipped alongside the app, it is resolved, version-checked,
//! and atomically staged into <data>/cli/<version>-<arch>-<fingerprint>/ so same-version rebuilds
//! with different binaries never reuse a stale stage.
//! Until release packaging bundles opencode-cli, resolution falls back cleanly to the user's
//! installed opencode binary (on PATH / login-shell PATH, ~/.opencode/bin,
//! ~/.bun/bin, ~/.local/bin) or official OpenCode Desktop's staged/bundled CLI.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::{Duration, UNIX_EPOCH};

use opencode_servers::sidecar::ConnectMode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Canonical internal error returned when no OpenCode CLI executable can be resolved.
pub(super) const ERR_CLI_NOT_FOUND: &str =
    "OpenCode CLI executable not found. Install OpenCode or run opencode serve --service.";

/// The first --version after an update can take several seconds while antivirus scans it
/// (desktop-cli.ts:17).
const RUN_TIMEOUT: Duration = Duration::from_secs(30);
const STAGE_HASH_CHUNK: usize = 64 * 1024;
const STAGE_SAMPLE_THRESHOLD: u64 = 256 * 1024;
const STAGE_FINGERPRINT_BYTES: usize = 6;
const STAGE_CACHE_FILE: &str = "stage-cache.json";
const STAGE_TMP_PREFIX: &str = ".stage-tmp-";

/// Resolved (packages/desktop/src/main/service/desktop-cli.ts:19-23).
#[derive(Clone, Debug)]
pub(super) struct ResolvedCli {
    pub(super) version: Option<String>,
    pub(super) command: Vec<String>,
    /// Set only when we staged a bundled binary into <data>/cli/<stage>/, so clean_stages
    /// never touches external/official-Desktop directories.
    pub(super) staged_binary: Option<PathBuf>,
    /// True when resolved from a bundled binary or OPENCODE_DESKTOP_CLI_DEV.
    pub(super) bundled: bool,
}

/// Explicit state machine mirroring packages/desktop/src/main/service/desktop-cli-state.ts:
/// concurrent callers share one lookup, successes are cached, and failures return to Idle.
#[derive(Default)]
enum ResolveState {
    #[default]
    Idle,
    Resolving(Vec<mpsc::Sender<Result<ResolvedCli, String>>>),
    Resolved(ResolvedCli),
}

static CLI_STATE: OnceLock<Mutex<ResolveState>> = OnceLock::new();
static BUNDLED_VERSION_FILE: OnceLock<Option<String>> = OnceLock::new();
static STAGE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Resolves the CLI executable (caching successes, retrying failures on the next call).
pub(super) fn resolve(env: &BTreeMap<String, String>, isolated: bool) -> Result<ResolvedCli, String> {
    let lock = CLI_STATE.get_or_init(|| Mutex::new(ResolveState::Idle));
    let rx = {
        let mut state = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match &mut *state {
            ResolveState::Resolved(cli) => return Ok(cli.clone()),
            ResolveState::Resolving(waiters) => {
                let (tx, rx) = mpsc::channel();
                waiters.push(tx);
                Some(rx)
            }
            ResolveState::Idle => {
                *state = ResolveState::Resolving(Vec::new());
                None
            }
        }
    };
    if let Some(rx) = rx {
        return rx.recv().unwrap_or_else(|_| Err("CLI resolution cancelled".into()));
    }
    let result = resolve_uncached(env, isolated);
    let waiters = {
        let mut state = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev = std::mem::replace(
            &mut *state,
            match &result {
                Ok(cli) => ResolveState::Resolved(cli.clone()),
                Err(_) => ResolveState::Idle,
            },
        );
        match prev {
            ResolveState::Resolving(w) => w,
            _ => Vec::new(),
        }
    };
    for tx in waiters {
        tx.send(result.clone()).ok();
    }
    result
}

/// Fast non-spawning CLI lookup for `App:CliCommand()`: returns the cached resolved CLI command
/// when already resolved, else checks dev/bundled/system paths without running `--version`.
pub(super) fn resolve_fast(env: &BTreeMap<String, String>, isolated: bool) -> Option<Vec<String>> {
    if let Some(lock) = CLI_STATE.get()
        && let Ok(state) = lock.lock()
        && let ResolveState::Resolved(cli) = &*state
    {
        return Some(cli.command.clone());
    }
    if !packaged()
        && let Some(dev_dir) = env.get("OPENCODE_DESKTOP_CLI_DEV").map(String::as_str).filter(|s| !s.is_empty())
    {
        return Some(vec![
            "bun".into(),
            "run".into(),
            "--cwd".into(),
            dev_dir.into(),
            "--define=OPENCODE_VERSION=process.env.OPENCODE_VERSION".into(),
            "src/index.ts".into(),
        ]);
    }
    if let Some(bundled) = find_bundled_cli(isolated) {
        return Some(vec![bundled.to_string_lossy().into_owned()]);
    }
    find_system_or_official_cli(env)
}

/// Fast non-spawning CLI version lookup for `Server.Version()`: returns the cached resolved
/// CLI version when already resolved, else caches a single read of `opencode-cli.version`
/// beside a bundled CLI (including on the `beta` channel) without running `--version`.
pub(super) fn resolve_version_fast(isolated: bool) -> Option<String> {
    if let Some(lock) = CLI_STATE.get()
        && let Ok(state) = lock.lock()
        && let ResolveState::Resolved(cli) = &*state
        && let Some(version) = cli.version.as_deref().map(str::trim).filter(|v| !v.is_empty())
    {
        return Some(version.to_owned());
    }
    if isolated {
        return find_bundled_cli(true).and_then(|p| read_bundled_version_file(&p));
    }
    BUNDLED_VERSION_FILE
        .get_or_init(|| find_bundled_cli(false).and_then(|p| read_bundled_version_file(&p)))
        .clone()
}

/// Synchronous read of opencode-cli.version beside a bundled CLI for the fast initial probe
/// (packages/desktop/src/main/service/sidecar-probe.ts:18-36). Returns None when no bundled
/// CLI is present or when running on the beta channel.
pub(super) fn bundled_probe_version() -> Option<String> {
    if build_channel() == "beta" {
        return None;
    }
    let bundled = find_bundled_cli(false)?;
    read_bundled_version_file(&bundled)
}

fn build_channel() -> &'static str {
    option_env!("OPENCODE_RUNE_BUILD_CHANNEL").unwrap_or("dev")
}

fn packaged() -> bool {
    !cfg!(debug_assertions)
}

fn executable_name() -> &'static str {
    if cfg!(windows) { "opencode-cli.exe" } else { "opencode-cli" }
}

fn dev_executable_name() -> &'static str {
    if cfg!(windows) { "opencode-cli-dev.exe" } else { "opencode-cli-dev" }
}

fn cli_binary_name() -> &'static str {
    if cfg!(windows) { "opencode.exe" } else { "opencode" }
}

fn current_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    }
}

/// parseCliVersion (packages/desktop/src/main/service/cli-version.ts:1-8).
pub(super) fn parse_cli_version(output: &str) -> Result<String, String> {
    let trimmed = output.trim();
    let version = match trimmed.rfind(" v") {
        Some(idx) => &trimmed[idx + 2..],
        None => trimmed,
    };
    if version.is_empty() {
        return Err("V2 CLI did not provide a version".into());
    }
    Ok(version.to_owned())
}

/// serviceVersion (packages/desktop/src/main/service/cli-version.ts:10-22).
pub(super) fn service_version(isolated: bool, mode: ConnectMode, version: &str) -> Option<String> {
    if mode == ConnectMode::Reconnect {
        return None;
    }
    if build_channel() == "beta" && !isolated {
        return None;
    }
    Some(version.to_owned())
}

/// shouldRetryEnsure (packages/desktop/src/main/service/cli-version.ts:25-32).
pub(super) fn should_retry_ensure(version: Option<&str>, message: &str) -> bool {
    if version.is_some() {
        return false;
    }
    message == super::service::ERR_START_FAILED || super::service::is_timed_out_error(message)
}

/// stageName (packages/desktop/src/main/service/cli-version.ts:34-36).
pub(super) fn stage_name(version: &str) -> String {
    format!("{version}-{}", current_arch())
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' })
        .collect()
}

/// Content-addressed stage directory name: `<version>-<arch>-<fingerprint>`.
pub(super) fn stage_dir_name(version: &str, fingerprint: &str) -> String {
    format!("{}-{fingerprint}", stage_name(version))
}

fn stage_binary(cli_root: &Path, version: &str, fingerprint: &str) -> PathBuf {
    cli_root.join(stage_dir_name(version, fingerprint)).join(executable_name())
}

enum AdoptedKeep {
    None,
    #[cfg(target_os = "linux")]
    Exact(String),
    Prefix(String),
}

impl AdoptedKeep {
    fn matches(&self, name: &str) -> bool {
        match self {
            Self::None => false,
            #[cfg(target_os = "linux")]
            Self::Exact(stage) => name == stage,
            Self::Prefix(prefix) => {
                name == prefix || name.strip_prefix(prefix.as_str()).is_some_and(|rest| rest.starts_with('-'))
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn linux_adopted_stage(root: &Path, pid: u32) -> Option<AdoptedKeep> {
    let mut exe = fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    if let Some(stripped) = exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")).map(PathBuf::from) {
        exe = stripped;
    }
    let canonical_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let rel = exe.strip_prefix(&canonical_root).or_else(|_| exe.strip_prefix(root));
    match rel.ok().and_then(|r| r.components().next()) {
        Some(std::path::Component::Normal(stage)) => stage.to_str().map(|n| AdoptedKeep::Exact(n.to_owned())),
        _ => Some(AdoptedKeep::None),
    }
}

fn adopted_stage_keep(root: &Path, running_version: Option<&str>, pid: u32) -> Option<AdoptedKeep> {
    #[cfg(target_os = "linux")]
    if let Some(keep) = linux_adopted_stage(root, pid) {
        return Some(keep);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (root, pid);
    running_version.map(|rv| AdoptedKeep::Prefix(stage_name(rv)))
}

/// Spawns background stage cleanup on initial launch when a bundled CLI was staged.
pub(super) fn spawn_clean_stages(
    mode: ConnectMode,
    resolved: &ResolvedCli,
    running_version: Option<&str>,
    pid: u32,
    adopted_existing: bool,
) {
    if mode != ConnectMode::Initial {
        return;
    }
    let Some(staged) = resolved.staged_binary.clone() else { return };
    let running_version = running_version.map(str::to_owned);
    let _ = std::thread::Builder::new()
        .name("opencode-cli-clean".into())
        .spawn(move || clean_stages(&staged, running_version.as_deref(), pid, adopted_existing));
}

fn lock_stale_stage_tmp(path: &Path, name: &str) -> Option<File> {
    let (pid, seq) = name.strip_prefix(STAGE_TMP_PREFIX)?.split_once('-')?;
    seq.parse::<u64>().ok()?;
    pid.parse::<u32>().ok().filter(|&p| p != std::process::id() && !super::process::is_alive(p))?;
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file()).then_some(())?;
    File::options().write(true).open(path).ok().filter(|f| f.try_lock().is_ok())
}

/// cleanStages (packages/desktop/src/main/service/cli-stages.ts:6-31): removes old staged
/// directories beside `staged_binary` except the current stage (and, when adopting an existing
/// server, its backing stage), plus unlocked `.stage-tmp-*` files from exited processes.
pub(super) fn clean_stages(staged_binary: &Path, running_version: Option<&str>, pid: u32, adopted_existing: bool) {
    let Some(current) = staged_binary.parent() else { return };
    let Some(root) = current.parent() else { return };
    let extra_keep = if adopted_existing {
        let Some(keep) = adopted_stage_keep(root, running_version, pid) else { return };
        keep
    } else {
        AdoptedKeep::None
    };
    let current_name = current.file_name().and_then(|n| n.to_str());
    let Ok(entries) = fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else { continue };
        if current_name == Some(name_str) || extra_keep.matches(name_str) {
            continue;
        }
        let target = entry.path();
        if target.is_dir() {
            let _ = fs::remove_dir_all(&target);
        } else if let Some(_lock) = lock_stale_stage_tmp(&target, name_str) {
            fs::remove_file(&target).ok();
        }
    }
}

fn resolve_uncached(env: &BTreeMap<String, String>, isolated: bool) -> Result<ResolvedCli, String> {
    // 1. Development CLI override (desktop-cli.ts:55-68).
    if !packaged()
        && let Some(dev_dir) = env.get("OPENCODE_DESKTOP_CLI_DEV").map(String::as_str).filter(|s| !s.is_empty())
    {
        let version = env
            .get("OPENCODE_VERSION")
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "local".into());
        return Ok(ResolvedCli {
            version: Some(version),
            command: vec![
                "bun".into(),
                "run".into(),
                "--cwd".into(),
                dev_dir.into(),
                "--define=OPENCODE_VERSION=process.env.OPENCODE_VERSION".into(),
                "src/index.ts".into(),
            ],
            staged_binary: None,
            bundled: true,
        });
    }

    // 2. Bundled opencode-cli shipped alongside this app (desktop-cli.ts:74-86).
    if let Some(bundled) = find_bundled_cli(isolated) {
        let version = bundled_version(&bundled)?;
        let (binary, staged) = if packaged() || isolated {
            let dest = stage_cli(&bundled, &version)?;
            (dest.clone(), Some(dest))
        } else {
            (bundled, None)
        };
        return Ok(ResolvedCli {
            version: Some(version),
            command: vec![binary.to_string_lossy().into_owned()],
            staged_binary: staged,
            bundled: true,
        });
    }

    // 3. System-installed opencode CLI or official OpenCode Desktop's CLI.
    if let Some(command) = find_system_or_official_cli(env) {
        return Ok(ResolvedCli { version: None, command, staged_binary: None, bundled: false });
    }

    Err(ERR_CLI_NOT_FOUND.into())
}

fn find_bundled_cli(isolated: bool) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?;
    let name = if !packaged() && isolated { dev_executable_name() } else { executable_name() };
    let mut candidates = Vec::new();
    #[cfg(target_os = "macos")]
    if let Some(contents) = exe_dir.parent() {
        candidates.push(contents.join("Resources").join(name));
    }
    candidates.push(exe_dir.join(name));
    #[cfg(target_os = "linux")]
    if let Some(prefix) = exe_dir.parent() {
        if let Some(stem) = exe.file_stem().and_then(|s| s.to_str()) {
            candidates.push(prefix.join("share").join(stem).join(name));
        }
        if build_channel() == "stable" {
            candidates.push(prefix.join("share").join("opencode").join(name));
        } else {
            candidates.push(prefix.join("share").join("opencode-dev").join(name));
        }
        candidates.push(prefix.join("share").join("opencode-rune").join(name));
    }
    candidates.into_iter().find(|p| p.is_file())
}

fn read_bundled_version_file(bundled: &Path) -> Option<String> {
    let text = std::fs::read_to_string(bundled.parent()?.join("opencode-cli.version")).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn bundled_version(bundled: &Path) -> Result<String, String> {
    if let Some(shipped) = read_bundled_version_file(bundled) {
        return Ok(shipped);
    }
    let output = run_version(bundled)?;
    parse_cli_version(&output)
}

fn run_version(binary: &Path) -> Result<String, String> {
    let mut cmd = Command::new(binary);
    cmd.arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Failed to run {}: {e}", binary.display()))?;
    let mut stdout = child.stdout.take();
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("opencode-cli-ver".into())
        .spawn(move || {
            let mut buf = Vec::new();
            if let Some(ref mut out) = stdout {
                let _ = out.take(64 << 10).read_to_end(&mut buf);
            }
            tx.send(buf).ok();
        })
        .ok();
    let deadline = rune::time::Instant::now() + RUN_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if rune::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("Timed out reading CLI version".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("Failed waiting for CLI version: {e}"));
            }
        }
    };
    if !status.success() {
        return Err(format!("CLI --version exited with status {status}"));
    }
    let bytes = rx.recv_timeout(Duration::from_millis(250)).unwrap_or_default();
    Ok(String::from_utf8_lossy(&bytes).trim().to_owned())
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
struct StageCacheKey {
    path: String,
    len: u64,
    modified_nanos: Option<String>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
    sample: String,
}

#[derive(Serialize, Deserialize)]
struct StageCache {
    key: StageCacheKey,
    fingerprint: String,
}

fn hex_prefix(bytes: &[u8], len: usize) -> String {
    bytes.iter().take(len).map(|b| format!("{b:02x}")).collect()
}

fn is_valid_fingerprint(fp: &str) -> bool {
    fp.len() == STAGE_FINGERPRINT_BYTES * 2 && fp.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn copy_and_hash(src: &mut File, dst: &mut File, buf: &mut [u8]) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    loop {
        match src.read(buf) {
            Ok(0) => break,
            Ok(n) => {
                let chunk = &buf[..n];
                hasher.update(chunk);
                dst.write_all(chunk)?;
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    dst.flush()?;
    Ok(hex_prefix(&hasher.finalize(), STAGE_FINGERPRINT_BYTES))
}

fn hash_sample(file: &mut File, len: u64, buf: &mut [u8]) -> std::io::Result<String> {
    let window = buf.len() as u64;
    let mut hasher = Sha256::new();
    for offset in [0, (len - window) / 2, len - window] {
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(buf)?;
        hasher.update(&*buf);
    }
    Ok(hex_prefix(&hasher.finalize(), 32))
}

fn stage_cache_key(source: &Path, meta: &fs::Metadata, file: &mut File, buf: &mut [u8]) -> Option<StageCacheKey> {
    let path = fs::canonicalize(source).ok()?.to_str()?.to_owned();
    let len = meta.len();
    let sample = hash_sample(file, len, buf).ok()?;
    let modified_nanos =
        meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos().to_string());
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    Some(StageCacheKey {
        path,
        len,
        modified_nanos,
        #[cfg(unix)]
        dev: meta.dev(),
        #[cfg(unix)]
        ino: meta.ino(),
        #[cfg(unix)]
        ctime: meta.ctime(),
        #[cfg(unix)]
        ctime_nsec: meta.ctime_nsec(),
        sample,
    })
}

fn read_stage_cache(cli_root: &Path) -> Option<StageCache> {
    let raw = fs::read_to_string(cli_root.join(STAGE_CACHE_FILE)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn write_stage_cache(cli_root: &Path, entry: &StageCache) {
    let Ok(bytes) = serde_json::to_vec(entry) else { return };
    if fs::create_dir_all(cli_root).is_err() {
        return;
    }
    let temp = cli_root.join(format!("{STAGE_CACHE_FILE}.{}.tmp", std::process::id()));
    if fs::write(&temp, bytes).is_err() || fs::rename(&temp, cli_root.join(STAGE_CACHE_FILE)).is_err() {
        let _ = fs::remove_file(&temp);
    }
}

fn same_file_meta(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    let same = a.len() == b.len() && a.modified().ok() == b.modified().ok();
    #[cfg(unix)]
    let same = same && a.dev() == b.dev() && a.ino() == b.ino() && a.ctime() == b.ctime() && a.ctime_nsec() == b.ctime_nsec();
    same
}

/// installCli (packages/desktop/src/main/service/desktop-cli.ts:132-155): atomically stages
/// the bundled CLI to `<data>/cli/<version>-<arch>-<fingerprint>/opencode-cli[.exe]` via a
/// single-pass copy+hash over one open handle (so concurrent replacements cannot mismatch the
/// fingerprint), with a metadata + 192 KiB sample cache in `stage-cache.json` for large binaries.
fn stage_cli(source: &Path, version: &str) -> Result<PathBuf, String> {
    let data = crate::dirs::data().ok_or_else(|| "App data directory unavailable".to_owned())?;
    let cli_root = data.join("cli");
    let mut file = File::open(source).map_err(|e| format!("Failed opening bundled CLI: {e}"))?;
    let meta = file.metadata().map_err(|e| format!("Failed reading bundled CLI metadata: {e}"))?;
    let mut buf = vec![0u8; STAGE_HASH_CHUNK];
    let mut cache_key = None;
    if meta.len() > STAGE_SAMPLE_THRESHOLD {
        cache_key = stage_cache_key(source, &meta, &mut file, &mut buf);
        if let Some(key_ref) = cache_key.as_ref()
            && let Some(cached) = read_stage_cache(&cli_root)
            && cached.key == *key_ref
            && is_valid_fingerprint(&cached.fingerprint)
        {
            let destination = stage_binary(&cli_root, version, &cached.fingerprint);
            if destination.is_file() {
                return Ok(destination);
            }
        }
        file.seek(SeekFrom::Start(0)).map_err(|e| format!("Failed seeking bundled CLI: {e}"))?;
    }
    fs::create_dir_all(&cli_root).map_err(|e| format!("Failed creating CLI stage dir: {e}"))?;
    let (temp, mut out) = loop {
        let path = cli_root.join(format!("{STAGE_TMP_PREFIX}{}-{}", std::process::id(), STAGE_TMP_SEQ.fetch_add(1, Ordering::Relaxed)));
        match File::create_new(&path) {
            Ok(out) => break (path, out),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Failed creating CLI stage temp file: {e}")),
        }
    };
    let staged = (|| -> Result<(String, PathBuf), String> {
        out.try_lock().map_err(|e| format!("Failed locking CLI stage temp file: {e}"))?;
        let fingerprint = copy_and_hash(&mut file, &mut out, &mut buf).map_err(|e| format!("Failed copying CLI to stage: {e}"))?;
        let directory = cli_root.join(stage_dir_name(version, &fingerprint));
        let destination = directory.join(executable_name());
        if destination.is_file() {
            drop(out);
            fs::remove_file(&temp).ok();
            return Ok((fingerprint, destination));
        }
        fs::create_dir_all(&directory).map_err(|e| format!("Failed creating CLI stage dir: {e}"))?;
        #[cfg(unix)]
        out.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o755)).map_err(|e| format!("Failed setting CLI permissions: {e}"))?;
        drop(out);
        if let Err(e) = fs::rename(&temp, &destination) {
            // Another instance/window may have won the rename race.
            if destination.is_file() {
                fs::remove_file(&temp).ok();
                return Ok((fingerprint, destination));
            }
            return Err(format!("Failed staging CLI executable: {e}"));
        }
        Ok((fingerprint, destination))
    })();
    let (fingerprint, destination) = staged.inspect_err(|_| { fs::remove_file(&temp).ok(); })?;
    if let Some(key) = cache_key
        && file.metadata().is_ok_and(|after| same_file_meta(&meta, &after))
    {
        write_stage_cache(&cli_root, &StageCache { key, fingerprint });
    }
    Ok(destination)
}

/// Looks up the user's installed opencode CLI (resolved PATH, standard install dirs, then
/// official OpenCode Desktop's staged/bundled CLI).
fn find_system_or_official_cli(env: &BTreeMap<String, String>) -> Option<Vec<String>> {
    let current_exe = std::env::current_exe().ok().and_then(|p| std::fs::canonicalize(p).ok());
    let current_exe = current_exe.as_deref();
    // 1. Search PATH (using the login-shell PATH loaded on Unix).
    if let Some(path_var) = env.get("PATH").or_else(|| env.get("Path"))
        && let Some(cmd) = search_path(path_var, current_exe)
    {
        return Some(cmd);
    }

    // 2. Standard user install locations.
    let bin_name = cli_binary_name();
    let mut candidates = Vec::new();
    if let Some(home) = rune::dirs::home_from(|k| std::env::var_os(k)) {
        candidates.push(home.join(".opencode").join("bin").join(bin_name));
        candidates.push(home.join(".bun").join("bin").join(bin_name));
        candidates.push(home.join(".local").join("bin").join(bin_name));
    }
    #[cfg(target_os = "macos")]
    {
        candidates.push(PathBuf::from("/opt/homebrew/bin/opencode"));
        candidates.push(PathBuf::from("/usr/local/bin/opencode"));
    }
    #[cfg(target_os = "linux")]
    {
        candidates.push(PathBuf::from("/usr/local/bin/opencode"));
        candidates.push(PathBuf::from("/usr/bin/opencode"));
    }
    if let Some(found) = candidates.into_iter().find(|p| p.is_file() && !is_desktop_self_or_packaged_gui(p, current_exe)) {
        return Some(command_for_path(&found));
    }

    // 3. Official OpenCode Desktop's staged CLI (<official_userData>/cli/<newest>/opencode-cli).
    if let Some(staged) = find_official_staged_cli() {
        return Some(command_for_path(&staged));
    }

    // 4. Official OpenCode Desktop's bundled app resources.
    find_official_app_cli().map(|p| command_for_path(&p))
}

/// The desktop app's own executable, or the packaged desktop's `<prefix>/bin/opencode` (the Linux
/// stable package, which always ships `<prefix>/share/opencode/apparmor-profile`, and its bundled
/// CLI `<prefix>/share/opencode/opencode-cli` unless built without one): neither is a
/// standalone CLI to start as the server. `current_exe` is already canonical.
fn is_desktop_self_or_packaged_gui(path: &Path, current_exe: Option<&Path>) -> bool {
    let canonical = std::fs::canonicalize(path).ok();
    if let (Some(cur), Some(real)) = (current_exe, canonical.as_deref())
        && real == cur
    {
        return true;
    }
    #[cfg(target_os = "linux")]
    for p in [Some(path), canonical.as_deref()].into_iter().flatten() {
        if let Some(slug) = p.file_name().and_then(|n| n.to_str()).filter(|n| matches!(*n, "opencode" | "opencode-dev" | "opencode-dev-local"))
            && let Some(bin) = p.parent().filter(|b| b.file_name().is_some_and(|n| n == "bin"))
            && let Some(prefix) = bin.parent()
        {
            let share = prefix.join("share").join(slug);
            if share.join("apparmor-profile").is_file() || share.join("opencode-cli").is_file() {
                return true;
            }
        }
    }
    false
}

fn search_path(path_var: &str, current_exe: Option<&Path>) -> Option<Vec<String>> {
    #[cfg(windows)]
    let mut fallback_cmd: Option<PathBuf> = None;
    for dir in std::env::split_paths(path_var) {
        let exe = dir.join(cli_binary_name());
        if exe.is_file() && !is_desktop_self_or_packaged_gui(&exe, current_exe) {
            return Some(command_for_path(&exe));
        }
        #[cfg(windows)]
        if fallback_cmd.is_none() {
            for ext in ["opencode.cmd", "opencode.bat"] {
                let candidate = dir.join(ext);
                if candidate.is_file() {
                    fallback_cmd = Some(candidate);
                    break;
                }
            }
        }
    }
    #[cfg(windows)]
    return fallback_cmd.map(|p| command_for_path(&p));
    #[cfg(not(windows))]
    None
}

fn command_for_path(path: &Path) -> Vec<String> {
    let s = path.to_string_lossy().into_owned();
    #[cfg(windows)]
    {
        let lower = s.to_ascii_lowercase();
        if lower.ends_with(".cmd") || lower.ends_with(".bat") {
            return vec!["cmd.exe".into(), "/c".into(), s];
        }
    }
    vec![s]
}

fn find_official_staged_cli() -> Option<PathBuf> {
    let exe_name = executable_name();
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for dir in crate::dirs::official() {
        let cli_root = dir.join("cli");
        let Ok(entries) = std::fs::read_dir(&cli_root) else { continue };
        for entry in entries.flatten() {
            let candidate = entry.path().join(exe_name);
            let Ok(meta) = std::fs::metadata(&candidate) else { continue };
            if !meta.is_file() {
                continue;
            }
            let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
            if best.as_ref().is_none_or(|(prev, _)| modified > *prev) {
                best = Some((modified, candidate));
            }
        }
    }
    best.map(|(_, path)| path)
}

fn find_official_app_cli() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    #[cfg(target_os = "macos")]
    for app in ["OpenCode.app", "OpenCode Beta.app", "OpenCode Dev.app"] {
        candidates.push(PathBuf::from("/Applications").join(app).join("Contents/Resources/opencode-cli"));
        if let Some(home) = rune::dirs::home_from(|k| std::env::var_os(k)) {
            candidates.push(home.join("Applications").join(app).join("Contents/Resources/opencode-cli"));
        }
    }
    #[cfg(windows)]
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        for app in ["OpenCode", "OpenCode Beta", "OpenCode Dev"] {
            candidates.push(local.join("Programs").join(app).join("resources").join("opencode-cli.exe"));
        }
    }
    #[cfg(target_os = "linux")]
    for dir in ["/opt/OpenCode", "/opt/OpenCode Beta", "/opt/OpenCode Dev"] {
        candidates.push(PathBuf::from(dir).join("resources").join("opencode-cli"));
    }
    candidates.into_iter().find(|p| p.is_file())
}
