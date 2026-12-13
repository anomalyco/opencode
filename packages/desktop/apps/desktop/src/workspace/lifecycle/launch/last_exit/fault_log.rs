//! Bounded, allocation-free, lock-free panic diagnostic formatter for `<logs>/last-fault.txt`.
//!
//! Writes only non-sensitive structural metadata (build version, sanitized source location
//! `file:line:col`, and payload kind `static`/`dynamic`/`other`) so `Export Logs`
//! (`lastFaultLogPresent`) captures main-thread Rust panics across macOS, Linux, and Windows
//! without ever writing runtime panic payload strings, session text, or local user paths.
#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicU32, Ordering};

const MAX_LINE_BYTES: usize = 256;
const MAX_FILE_BYTES: usize = 160;
const MAX_PANIC_LOGS: u32 = 8;

static PANIC_LOGS: AtomicU32 = AtomicU32::new(0);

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
/// retains only a workspace/crate-relative path (or basename) and never exposes local directories.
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
        || (raw.as_bytes().get(1) == Some(&b':') && raw.as_bytes().first().is_some_and(u8::is_ascii_alphabetic));
    if !is_abs {
        return raw;
    }
    for anchor in ["/apps/", "\\apps\\", "/crates/", "\\crates\\", "/features/", "\\features\\", "/src/", "\\src\\"] {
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

pub(super) fn write_panic(info: &std::panic::PanicHookInfo<'_>) {
    let ok = PANIC_LOGS.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
        (n < MAX_PANIC_LOGS).then_some(n + 1)
    });
    if ok.is_err() {
        return;
    }
    let payload_kind = if info.payload().is::<&str>() {
        "static"
    } else if info.payload().is::<String>() {
        "dynamic"
    } else {
        "other"
    };
    let mut out = FixedBuf::new();
    out.push_str("opencode-rune ");
    out.push_str(crate::updater::build_version());
    out.push_str(": main panic at ");
    match info.location() {
        Some(loc) => {
            out.push_sanitized(sanitize_location_file(loc.file()), MAX_FILE_BYTES);
            out.push_bytes(b":");
            out.push_u64(u64::from(loc.line()));
            out.push_bytes(b":");
            out.push_u64(u64::from(loc.column()));
        }
        None => out.push_str("<unknown>"),
    }
    out.push_str(" (payload=");
    out.push_str(payload_kind);
    out.push_str(")");
    let (buf, len) = out.finish();
    super::os::write_fault_log_file(&buf[..len]);
}
