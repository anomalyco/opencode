//! Single-writer, bounded, privacy-safe JSONL diagnostics logger for browser page crashes,
//! fatal proxy closes, and remote tunnel failures (`browser-page.log` & `browser-tunnel.log`
//! under `crate::dirs::logs()`, picked up automatically by Export Logs).
//!
//! Design invariants:
//! - One lazily-initialized serial `rune::task::queue` capped at `CHANNEL_CAP` (256) pending items
//!   (borrowing a shared task-pool worker only while flushing, holding zero idle OS threads at
//!   rest), so UI and proxy worker threads never block or spawn per-event threads.
//! - Single `write_all` per JSONL line (no interleaved partial writes).
//! - Rotates to `.prev.log` at 1 MiB instead of deleting crash history.
//! - Collapses repeated identical events inside a 30 s window into one `{"repeated": n}` summary.
//! - Never logs credentials, tickets, query strings, cookies, project paths, or free-text URLs.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use browser_pane::PageDiagnostic;
use opencode_kit::browser_rpc::{TunnelDiag, TunnelDiagSink, TunnelUpgradeFailureKind};
use rune::time::{Instant, SystemTime, UNIX_EPOCH};
use serde_json::{Value, json};

const MAX_LOG_BYTES: u64 = 1024 * 1024;
const CHANNEL_CAP: usize = 256;
const DEDUPE_WINDOW: Duration = Duration::from_secs(30);
const MAX_DEDUPE_KEYS: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogFile {
    Page,
    Tunnel,
}

impl LogFile {
    const fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::Page => ("browser-page.log", "browser-page.prev.log"),
            Self::Tunnel => ("browser-tunnel.log", "browser-tunnel.prev.log"),
        }
    }
}

struct PendingSlot;

impl Drop for PendingSlot {
    fn drop(&mut self) {
        PENDING.fetch_sub(1, Ordering::AcqRel);
    }
}

struct LogItem {
    file: LogFile,
    dedupe_key: Option<String>,
    line: String,
    _slot: PendingSlot,
}

#[derive(Default)]
struct DedupeState {
    entries: HashMap<(LogFile, String), (Instant, u64)>,
}

static LOGS_DIR: OnceLock<fn() -> Option<PathBuf>> = OnceLock::new();
static WRITER: OnceLock<rune::task::Queue<LogItem>> = OnceLock::new();
static PENDING: AtomicUsize = AtomicUsize::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Registers the host callback returning the diagnostics log directory.
pub fn configure(logs: fn() -> Option<PathBuf>) {
    let _ = LOGS_DIR.set(logs);
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn sender() -> Option<&'static rune::task::Queue<LogItem>> {
    let logs_fn = *LOGS_DIR.get()?;
    let logs_dir = logs_fn()?;
    Some(WRITER.get_or_init(|| spawn_writer(logs_dir)))
}

fn spawn_writer(logs_dir: PathBuf) -> rune::task::Queue<LogItem> {
    let mut dedupe = DedupeState::default();
    rune::task::queue("browser-diag-log", move |item: LogItem| {
        let now = Instant::now();
        flush_expired(&logs_dir, &mut dedupe.entries, now);
        let dropped = DROPPED.swap(0, Ordering::AcqRel);
        if dropped > 0 {
            let drop_line = json!({
                "ts": now_ms(),
                "level": "warn",
                "event": "diag log queue overflow",
                "dropped": dropped,
            })
            .to_string();
            append_line(&logs_dir, item.file, &drop_line);
        }
        if let Some(key) = item.dedupe_key {
            let map_key = (item.file, key);
            if let Some((first_at, count)) = dedupe.entries.get_mut(&map_key) {
                if now.saturating_duration_since(*first_at) < DEDUPE_WINDOW {
                    *count = count.saturating_add(1);
                    return ControlFlow::Continue(());
                }
                let repeated = *count;
                *first_at = now;
                *count = 0;
                if repeated > 0 {
                    emit_repeated(&logs_dir, item.file, &map_key.1, repeated);
                }
            } else {
                if dedupe.entries.len() >= MAX_DEDUPE_KEYS {
                    for (k, (_, c)) in dedupe.entries.drain() {
                        if c > 0 {
                            emit_repeated(&logs_dir, k.0, &k.1, c);
                        }
                    }
                }
                dedupe.entries.insert(map_key, (now, 0));
            }
        }
        if dedupe.entries.is_empty() && dedupe.entries.capacity() > 32 {
            dedupe.entries.shrink_to_fit();
        }
        append_line(&logs_dir, item.file, &item.line);
        ControlFlow::Continue(())
    })
}

fn flush_expired(logs_dir: &Path, dedupe: &mut HashMap<(LogFile, String), (Instant, u64)>, now: Instant) {
    let mut expired = Vec::new();
    for (k, &(first_at, count)) in dedupe.iter() {
        if now.saturating_duration_since(first_at) >= DEDUPE_WINDOW {
            expired.push((k.clone(), count));
        }
    }
    for (k, count) in expired {
        dedupe.remove(&k);
        if count > 0 {
            emit_repeated(logs_dir, k.0, &k.1, count);
        }
    }
}

fn emit_repeated(logs_dir: &Path, file: LogFile, key: &str, repeated: u64) {
    let line = json!({
        "ts": now_ms(),
        "level": "warn",
        "event": "repeated",
        "key": key,
        "repeated": repeated,
    })
    .to_string();
    append_line(logs_dir, file, &line);
}

fn append_line(logs_dir: &Path, file: LogFile, line: &str) {
    if std::fs::create_dir_all(logs_dir).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(logs_dir, std::fs::Permissions::from_mode(0o700)).ok();
    }
    let (active_name, prev_name) = file.names();
    let path = logs_dir.join(active_name);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() >= MAX_LOG_BYTES) {
        let prev = logs_dir.join(prev_name);
        std::fs::remove_file(&prev).ok();
        std::fs::rename(&path, &prev).ok();
    }
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    if let Ok(mut f) = opts.open(&path) {
        // One exact-size buffer keeps the line and its newline in a single append write.
        let buf = [line, "\n"].concat();
        f.write_all(buf.as_bytes()).ok();
    }
}

fn try_reserve_slot() -> bool {
    let mut cur = PENDING.load(Ordering::Acquire);
    while cur < CHANNEL_CAP {
        match PENDING.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return true,
            Err(next) => cur = next,
        }
    }
    false
}

fn enqueue(persists: bool, file: LogFile, dedupe_key: Option<String>, line: String) {
    if !persists {
        return;
    }
    let Some(tx) = sender() else { return };
    if !try_reserve_slot() {
        DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    if tx.send(LogItem { file, dedupe_key, line, _slot: PendingSlot }).is_err() {
        DROPPED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Logs CEF/engine page diagnostics (load failures, renderer crashes, OOMs) into `browser-page.log`.
pub fn log_page_diagnostics(persists: bool, records: Vec<PageDiagnostic>) {
    for rec in records {
        let line = json!({
            "ts": now_ms(),
            "level": rec.level,
            "event": rec.event,
            "tab": rec.tab_id,
            "data": rec.fields,
        })
        .to_string();
        opencode_kernel::diag_eprintln!("browser-page: {line}");
        enqueue(persists, LogFile::Page, None, line);
    }
}

/// Logs desktop-side browser lifecycle crashes or fatal proxy tab closes into `browser-page.log`.
pub fn log_page_event(persists: bool, level: &'static str, event: &'static str, tab: Option<u64>, data: Value) {
    let line = json!({
        "ts": now_ms(),
        "level": level,
        "event": event,
        "tab": tab,
        "data": data,
    })
    .to_string();
    opencode_kernel::diag_eprintln!("browser-page: {line}");
    enqueue(persists, LogFile::Page, None, line);
}

/// Logs remote tunnel lifecycle events (proxy start error, SSE suspend, rotation, clear) into
/// `browser-tunnel.log`.
pub fn log_tunnel_lifecycle(
    persists: bool,
    level: &'static str,
    event: &'static str,
    server: &str,
    data: Value,
) {
    let line = json!({
        "ts": now_ms(),
        "level": level,
        "event": event,
        "server": server,
        "data": data,
    })
    .to_string();
    opencode_kernel::diag_eprintln!("browser-tunnel: {line}");
    enqueue(persists, LogFile::Tunnel, None, line);
}

/// Builds a non-blocking `TunnelDiagSink` bound to `server_label` that persists typed, PII-free
/// tunnel prewarm/close/rejection events to `browser-tunnel.log`.
pub fn tunnel_sink(persists: bool, server_label: String) -> TunnelDiagSink {
    Arc::new(move |diag: TunnelDiag| {
        let (level, event, dedupe_key, data) = format_tunnel_diag(&diag);
        let line = json!({
            "ts": now_ms(),
            "level": level,
            "event": event,
            "server": server_label,
            "data": data,
        })
        .to_string();
        opencode_kernel::diag_eprintln!("browser-tunnel: {line}");
        enqueue(persists, LogFile::Tunnel, dedupe_key, line);
    })
}

fn kind_str(kind: TunnelUpgradeFailureKind) -> &'static str {
    match kind {
        TunnelUpgradeFailureKind::Auth => "auth",
        TunnelUpgradeFailureKind::Tls => "tls",
        TunnelUpgradeFailureKind::Blocked => "blocked",
        TunnelUpgradeFailureKind::Protocol => "protocol",
        TunnelUpgradeFailureKind::Ticket => "ticket",
        TunnelUpgradeFailureKind::Transport => "transport",
    }
}

fn format_tunnel_diag(diag: &TunnelDiag) -> (&'static str, &'static str, Option<String>, Value) {
    match diag {
        TunnelDiag::PrewarmStarted { attempt } => (
            "info",
            "tunnel prewarm started",
            None,
            json!({ "attempt": attempt }),
        ),
        TunnelDiag::PrewarmSucceeded { attempt } => (
            "info",
            "tunnel prewarm succeeded",
            None,
            json!({ "attempt": attempt }),
        ),
        TunnelDiag::PrewarmRetrying { attempt, max_attempts, delay_ms, kind, phase, status, cause } => (
            "warn",
            "tunnel prewarm retrying",
            None,
            json!({
                "attempt": attempt,
                "maxAttempts": max_attempts,
                "delayMs": delay_ms,
                "kind": kind_str(*kind),
                "phase": phase.as_str(),
                "status": status,
                "cause": cause,
            }),
        ),
        TunnelDiag::PrewarmFailed { attempt, kind, phase, status, cause, retryable } => (
            "error",
            "tunnel prewarm failed",
            None,
            json!({
                "attempt": attempt,
                "kind": kind_str(*kind),
                "phase": phase.as_str(),
                "status": status,
                "cause": cause,
                "retryable": retryable,
            }),
        ),
        TunnelDiag::StreamClosed { code, replaced } => (
            if *replaced { "info" } else { "warn" },
            "tunnel stream closed",
            None,
            json!({
                "code": code,
                "replaced": replaced,
            }),
        ),
        TunnelDiag::SuspendedChanged { suspended } => (
            "info",
            "tunnel proxy suspended changed",
            None,
            json!({ "suspended": suspended }),
        ),
        TunnelDiag::ProxyRejected { status, method, host, port, mode, suspended, cause } => {
            let host_str = host.as_deref().unwrap_or("-");
            let port_num = port.unwrap_or(0);
            let key = format!(
                "reject:{}:{}:{}:{}:{}",
                status,
                cause.as_str(),
                mode.as_str(),
                host_str,
                port_num
            );
            (
                "warn",
                "tunnel proxy rejected",
                Some(key),
                json!({
                    "status": status,
                    "method": method.as_str(),
                    "host": host,
                    "port": port,
                    "mode": mode.as_str(),
                    "suspended": suspended,
                    "cause": cause.as_str(),
                }),
            )
        }
        TunnelDiag::StreamReset { host, port, code } => {
            let key = format!("reset:{:?}:{}:{}", code, host, port);
            (
                "warn",
                "tunnel stream reset",
                Some(key),
                json!({
                    "host": host,
                    "port": port,
                    "code": format!("{code:?}"),
                }),
            )
        }
    }
}
