//! Bounded, allocation-free, lock-free panic diagnostic formatter for `<logs>/last-fault.txt`.
//!
//! Writes only non-sensitive structural metadata (build version, UTC timestamp, thread role,
//! sanitized source location `file:line:col`, payload kind `static`/`dynamic`/`other`, and a
//! closed-set panic reason slug with optional stdio stream or trailing `os_error` code) so
//! `Export Logs` (`lastFaultLogPresent`) captures Rust panics across macOS, Linux, and Windows
//! without ever writing raw panic payload strings, session text, or local user paths.
#![forbid(unsafe_code)]

use std::sync::atomic::AtomicU32;

const MAX_LINE_BYTES: usize = 384;
const MAX_FILE_BYTES: usize = 128;
const MAX_THREAD_NAME_BYTES: usize = 32;
const MAX_MAIN_PANIC_LOGS: u32 = 8;
const MAX_WORKER_PANIC_LOGS: u32 = 4;

/// `9999-12-31` in days since `1970-01-01`; bounds `format_utc_iso` to a 4-digit UTC year.
const MAX_ISO_DAYS: u64 = 2_932_896;

/// Known static ASCII worker-thread prefixes safe to emit in `thread=worker(<name>)`.
const SAFE_THREAD_PREFIXES: &[&str] = &[
    "opencode-",
    "rune-",
    "sidecar",
    "storage",
    "plugin",
    "restore",
    "last-exit",
    "preview-",
    "browser",
    "office",
    "updater",
    "worker",
    "bg-",
    "drive-",
];

static MAIN_PANIC_LOGS: AtomicU32 = AtomicU32::new(0);
static WORKER_PANIC_LOGS: AtomicU32 = AtomicU32::new(0);

/// Formats Unix epoch milliseconds as `YYYY-MM-DDTHH:MM:SSZ` into `buf` without heap allocation,
/// locks, or panics (async-signal-safe). Returns `0` when `ms == 0` or outside `1970..=9999` so
/// callers omit `at=`.
pub(crate) fn format_utc_iso(ms: u64, buf: &mut [u8; 20]) -> usize {
    if ms == 0 {
        return 0;
    }
    let secs = ms / 1_000;
    let days = secs / 86_400;
    let rem = secs % 86_400;
    if days > MAX_ISO_DAYS {
        return 0;
    }
    // Howard Hinnant's `civil_from_days` algorithm (unsigned-safe for all `days <= MAX_ISO_DAYS`).
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + u64::from(m <= 2);
    if y > 9_999 {
        return 0;
    }
    let hour = rem / 3_600;
    let min = (rem / 60) % 60;
    let sec = rem % 60;
    let two = |v: u64| [b'0' + (v / 10) as u8, b'0' + (v % 10) as u8];
    let [y0, y1] = two(y / 100);
    let [y2, y3] = two(y % 100);
    let [m0, m1] = two(m);
    let [d0, d1] = two(d);
    let [h0, h1] = two(hour);
    let [n0, n1] = two(min);
    let [s0, s1] = two(sec);
    *buf = [
        y0, y1, y2, y3, b'-', m0, m1, b'-', d0, d1, b'T', h0, h1, b':', n0, n1, b':', s0, s1, b'Z',
    ];
    20
}

/// Fixed-capacity stack buffer reserving the final byte for `'\n'`.
struct FixedBuf {
    buf: [u8; MAX_LINE_BYTES],
    len: usize,
}

impl FixedBuf {
    fn new() -> Self {
        Self { buf: [0; MAX_LINE_BYTES], len: 0 }
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        let cap = MAX_LINE_BYTES - 1;
        let take = bytes.len().min(cap.saturating_sub(self.len));
        self.buf[self.len..self.len + take].copy_from_slice(&bytes[..take]);
        self.len += take;
    }

    fn push_str(&mut self, s: &str) {
        self.push_bytes(s.as_bytes());
    }

    fn push_u64(&mut self, mut v: u64) {
        let mut digits = [0u8; 20];
        let mut at = digits.len();
        loop {
            at -= 1;
            digits[at] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        self.push_bytes(&digits[at..]);
    }

    fn push_i32(&mut self, v: i32) {
        if v < 0 {
            self.push_bytes(b"-");
        }
        self.push_u64(u64::from(v.unsigned_abs()));
    }

    fn push_sanitized(&mut self, s: &str, max_bytes: usize) {
        let mut written = 0usize;
        let mut enc = [0u8; 4];
        for ch in s.chars() {
            let clean = if ch.is_control() { ' ' } else { ch };
            let bytes = clean.encode_utf8(&mut enc).as_bytes();
            if written + bytes.len() > max_bytes {
                self.push_bytes(b"...");
                return;
            }
            self.push_bytes(bytes);
            written += bytes.len();
        }
    }

    fn finish(mut self) -> ([u8; MAX_LINE_BYTES], usize) {
        self.buf[self.len] = b'\n';
        self.len += 1;
        (self.buf, self.len)
    }
}

/// Strips any local prefix from an absolute compile-time panic file path so `<logs>/last-fault.txt`
/// retains only a workspace/crate/stdlib-relative path (or basename) and never exposes local dirs.
fn sanitize_location_file(raw: &str) -> &str {
    for marker in [
        ".cargo/registry/src/",
        ".cargo\\registry\\src\\",
        ".cargo/git/checkouts/",
        ".cargo\\git\\checkouts\\",
    ] {
        if let Some(pos) = raw.find(marker) {
            let tail = &raw[pos + marker.len()..];
            if let Some(sep) = tail.find(['/', '\\']) {
                return &tail[sep + 1..];
            }
            return tail;
        }
    }
    let is_abs = raw.starts_with('/')
        || raw.starts_with('\\')
        || (raw.as_bytes().get(1) == Some(&b':')
            && raw.as_bytes().first().is_some_and(u8::is_ascii_alphabetic));
    if !is_abs {
        return raw;
    }
    // Check `/library/` before `/src/` so rustc stdlib paths keep `library/<crate>/src/...`.
    for anchor in [
        "/apps/",
        "\\apps\\",
        "/crates/",
        "\\crates\\",
        "/features/",
        "\\features\\",
        "/library/",
        "\\library\\",
        "/src/",
        "\\src\\",
    ] {
        if let Some(pos) = raw.rfind(anchor) {
            return &raw[pos + 1..];
        }
    }
    // Fallback for any other absolute path: basename only, never parent folders.
    if let Some(pos) = raw.rfind(['/', '\\']) {
        return &raw[pos + 1..];
    }
    raw
}

struct PanicClassification {
    reason: &'static str,
    stream: Option<&'static str>,
    os_error: Option<i32>,
}

/// Strictly parses a trailing `" (os error <i32>)"` suffix without copying any payload text.
fn extract_os_error(msg: &str) -> Option<i32> {
    const MARKER: &str = " (os error ";
    let inner = msg.strip_suffix(')')?;
    let pos = inner.rfind(MARKER)?;
    let num = &inner[pos + MARKER.len()..];
    let digits = num.strip_prefix('-').unwrap_or(num);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    num.parse::<i32>().ok()
}

fn is_core_file(path: &str, rel_slash: &str, rel_backslash: &str) -> bool {
    let has_suffix = |suffix: &str| {
        path.strip_suffix(suffix).is_some_and(|prefix| {
            prefix.is_empty() || prefix.as_bytes().last().is_some_and(|&b| b == b'/' || b == b'\\')
        })
    };
    has_suffix(rel_slash) || has_suffix(rel_backslash)
}

/// Maps a panic payload strictly into a closed set of static reason slugs; never emits raw text.
fn classify_panic(message: Option<&str>, loc_file: &str) -> PanicClassification {
    let Some(msg) = message else {
        return PanicClassification { reason: "non_string", stream: None, os_error: None };
    };
    let os_error = extract_os_error(msg);
    if let Some(rest) = msg.strip_prefix("failed printing to ") {
        let stream = if rest.starts_with("stdout") {
            Some("stdout")
        } else if rest.starts_with("stderr") {
            Some("stderr")
        } else {
            None
        };
        return PanicClassification { reason: "stdio_print_failed", stream, os_error };
    }
    let reason = if msg == "called `Option::unwrap()` on a `None` value" {
        "option_unwrap_none"
    } else if msg.starts_with("called `Result::unwrap()` on an `Err` value") {
        "result_unwrap_err"
    } else if msg.starts_with("index out of bounds")
        || msg.starts_with("range start index ")
        || msg.starts_with("range end index ")
        || msg.starts_with("slice index starts at ")
    {
        "index_out_of_bounds"
    } else if msg.starts_with("attempt to add with overflow")
        || msg.starts_with("attempt to subtract with overflow")
        || msg.starts_with("attempt to multiply with overflow")
        || msg.starts_with("attempt to negate with overflow")
        || msg.starts_with("attempt to shift left with overflow")
        || msg.starts_with("attempt to shift right with overflow")
        || msg.starts_with("attempt to divide with overflow")
        || msg.starts_with("attempt to calculate the remainder with overflow")
    {
        "arithmetic_overflow"
    } else if msg.contains("divide by zero") || msg.contains("remainder with a divisor of zero") {
        "divide_by_zero"
    } else if msg.starts_with("already borrowed")
        || msg.starts_with("already mutably borrowed")
        || msg.starts_with("RefCell already")
    {
        "refcell_borrow"
    } else if msg.starts_with("poisoned lock") {
        "sync_poison"
    } else if msg.starts_with("capacity overflow") || msg.starts_with("memory allocation of ") {
        "alloc_or_capacity"
    } else if msg.starts_with("panic in a function that cannot unwind")
        || msg.starts_with("panic in a destructor during cleanup")
    {
        "cannot_unwind"
    } else if is_core_file(loc_file, "core/src/option.rs", "core\\src\\option.rs") {
        "option_expect_none"
    } else if is_core_file(loc_file, "core/src/result.rs", "core\\src\\result.rs") {
        "result_expect_err"
    } else {
        "explicit_panic"
    };
    PanicClassification { reason, stream: None, os_error }
}

fn is_safe_thread_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_THREAD_NAME_BYTES
        && SAFE_THREAD_PREFIXES.iter().any(|p| name.starts_with(p))
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub(super) fn write_panic(info: &std::panic::PanicHookInfo<'_>, on_main: bool) {
    // Keep main-thread and worker panic budgets separate so caught worker panics cannot starve
    // a later fatal main-thread panic (or vice versa).
    let (counter, limit) = if on_main {
        (&MAIN_PANIC_LOGS, MAX_MAIN_PANIC_LOGS)
    } else {
        (&WORKER_PANIC_LOGS, MAX_WORKER_PANIC_LOGS)
    };
    if !super::fetch_increment_below(counter, limit) {
        return;
    }
    let (payload_kind, message) = if let Some(s) = info.payload().downcast_ref::<&str>() {
        ("static", Some(*s))
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        ("dynamic", Some(s.as_str()))
    } else {
        ("other", None)
    };
    let mut out = FixedBuf::new();
    // Keep the leading `opencode-rune <ver>: ` prefix intact for downstream parsers, and avoid
    // keys scrubbed by `Export Logs` (`pid=`, `user=`, `host=`, `token=`).
    out.push_str("opencode-rune ");
    out.push_str(crate::updater::build_version());
    out.push_str(": panic");
    let mut iso = [0u8; 20];
    let iso_len = format_utc_iso(super::os::now_unix_ms(), &mut iso);
    if iso_len > 0 {
        out.push_str(" at=");
        out.push_bytes(&iso[..iso_len]);
    }
    out.push_str(" thread=");
    if on_main {
        out.push_str("main");
    } else {
        out.push_str("worker");
        let current = std::thread::current();
        if let Some(name) = current.name().filter(|n| is_safe_thread_name(n)) {
            out.push_bytes(b"(");
            out.push_str(name);
            out.push_bytes(b")");
        }
    }
    #[cfg(windows)]
    {
        out.push_str(" tid=");
        out.push_u64(u64::from(super::os::current_tid()));
    }
    let loc = info.location();
    out.push_str(" loc=");
    match loc {
        Some(loc) => {
            out.push_sanitized(sanitize_location_file(loc.file()), MAX_FILE_BYTES);
            out.push_bytes(b":");
            out.push_u64(u64::from(loc.line()));
            out.push_bytes(b":");
            out.push_u64(u64::from(loc.column()));
        }
        None => out.push_str("<unknown>"),
    }
    let loc_file = loc.map_or("", std::panic::Location::file);
    let class = classify_panic(message, loc_file);
    out.push_str(" payload=");
    out.push_str(payload_kind);
    out.push_str(" reason=");
    out.push_str(class.reason);
    if let Some(stream) = class.stream {
        out.push_str(" stream=");
        out.push_str(stream);
    }
    if let Some(code) = class.os_error {
        out.push_str(" os_error=");
        out.push_i32(code);
    }
    let (buf, len) = out.finish();
    super::os::write_panic_stack(&buf[..len]);
}
