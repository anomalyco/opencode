//! Memory diagnostics: one JSONL sample per interval, written from a thread of their own.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use rune::time::Instant;

use super::{debug_build, iso, stamp};

const DEFAULT_INTERVAL: Duration = Duration::from_secs(30);

/// Memory diagnostics (`memory-machine.ts`): off, or writing a sample every interval to one
/// file, until stopped. The environment's interval keeps them on for the launch.
enum MemoryLog {
    Off,
    On { file: PathBuf, env: bool, stop: mpsc::Sender<()> },
}

impl MemoryLog {
    fn word(&self) -> &'static str {
        match self {
            MemoryLog::Off => "off",
            MemoryLog::On { env: true, .. } => "env",
            MemoryLog::On { env: false, .. } => "on",
        }
    }
}

thread_local! {
    static LOG: RefCell<MemoryLog> = const { RefCell::new(MemoryLog::Off) };
}

/// The `memoryLog` setting as a plugin reads it: `"off"`, `"on"` or `"env"`.
pub(super) fn log_word() -> &'static str {
    LOG.with_borrow(|l| l.word())
}

/// Whether continuous memory diagnostics logging is currently active (`"on"` or `"env"`).
pub(crate) fn memory_log_active() -> bool {
    debug_build() && LOG.with_borrow(|l| matches!(l, MemoryLog::On { .. }))
}

/// `OPENCODE_DESKTOP_MEMORY_LOG=<seconds>`, read once: invalid values disable diagnostics rather
/// than turning a bad interval into a hot timer.
fn env_interval() -> Option<Duration> {
    static ENV: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
    *ENV.get_or_init(|| {
        #[allow(clippy::disallowed_methods)]
        let v = std::env::var("OPENCODE_DESKTOP_MEMORY_LOG").ok()?;
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let well_formed =
            v.split_once('.').map_or(digits(&v), |(a, b)| digits(a) && digits(b));
        let seconds: f64 = v.parse().ok().filter(|_| well_formed)?;
        (1.0..=2_147_483.0).contains(&seconds).then(|| Duration::from_secs_f64(seconds))
    })
}

/// Starts memory diagnostics, or stops them unless the environment keeps them on.
pub fn memory_log(enabled: bool, now_ms: i64) {
    let env = env_interval();
    let want = enabled || env.is_some();
    LOG.with_borrow_mut(|log| match (std::mem::replace(log, MemoryLog::Off), want) {
        (MemoryLog::On { file, env, stop }, true) => *log = MemoryLog::On { file, env, stop },
        (MemoryLog::On { file, stop, .. }, false) => {
            stop.send(()).ok();
            crate::plugin_host::tasks::log(format!(
                "memory diagnostics stopped: {}",
                file.display()
            ));
        }
        (MemoryLog::Off, false) => {}
        (MemoryLog::Off, true) => {
            let Some(logs) = crate::dirs::data().map(|d| d.join("logs")) else { return };
            let file = logs.join(format!("memory-{}.jsonl", stamp(now_ms)));
            let interval = env.unwrap_or(DEFAULT_INTERVAL);
            crate::plugin_host::tasks::log(format!(
                "memory diagnostics started: {} every {} ms",
                file.display(),
                interval.as_millis()
            ));
            let (stop, stopped) = mpsc::channel();
            let path = file.clone();
            let base = (now_ms, Instant::now());
            std::thread::Builder::new()
                .name("memory-log".into())
                .spawn(move || {
                    while let Err(mpsc::RecvTimeoutError::Timeout) =
                        stopped.recv_timeout(interval)
                    {
                        let now = base.0 + base.1.elapsed().as_millis() as i64;
                        if let Err(e) = append(&path, now) {
                            crate::plugin_host::tasks::log(format!(
                                "memory diagnostics sample failed: {e}"
                            ));
                        }
                    }
                })
                .ok();
            *log = MemoryLog::On { file, env: env.is_some(), stop };
        }
    });
}

/// One sample: what the OS counts for the app's process and what its allocator holds (Desktop
/// records Electron's per-process metrics and each renderer's JavaScript heap).
fn append(file: &Path, now: i64) -> std::io::Result<()> {
    use std::io::Write as _;
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct MemorySample<'a> {
        timestamp: String,
        main_pid: u32,
        native_memory_unit: &'static str,
        process: Option<&'a serde_json::value::RawValue>,
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let report = crate::plugin_host::memory::report();
    let sample = MemorySample {
        timestamp: iso(now),
        main_pid: std::process::id(),
        native_memory_unit: "bytes",
        process: serde_json::from_str::<&serde_json::value::RawValue>(&report).ok(),
    };
    let file = std::fs::OpenOptions::new().create(true).append(true).open(file)?;
    let mut out = std::io::BufWriter::new(file);
    serde_json::to_writer(&mut out, &sample)?;
    out.write_all(b"\n")?;
    out.flush()
}
