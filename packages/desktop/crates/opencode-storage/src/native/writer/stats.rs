//! Always-cheap relaxed atomic write-budget counters and opt-in `OPENCODE_TRACE_WRITES` stderr
//! reporting. When the env var is unset, disabled (`0`/`false`), tracing allocates nothing,
//! formats nothing, issues zero OS I/O counter syscalls, and never arms an idle timer.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const DEFAULT_INTERVAL_SECS: u64 = 30;
const MAX_INTERVAL_SECS: u64 = 86_400;
const KIB: f64 = 1024.0;

struct Counters {
    tx_count: AtomicU64,
    tx_noop_count: AtomicU64,
    commit_soon_count: AtomicU64,
    durable_tx_count: AtomicU64,
    wal_sync_count: AtomicU64,
    passive_ckpt_count: AtomicU64,
    truncate_ckpt_count: AtomicU64,
    boot_rebuild_count: AtomicU64,
    boot_rebuild_bytes: AtomicU64,
    search_tx_count: AtomicU64,
    wal_bytes_est: AtomicU64,
    journal_writes: AtomicU64,
    journal_bytes: AtomicU64,
    state_rows: AtomicU64,
    state_bytes: AtomicU64,
    doc_rows: AtomicU64,
    doc_bytes: AtomicU64,
    draft_rev_rows: AtomicU64,
    blob_rows: AtomicU64,
    blob_bytes: AtomicU64,
    window_rows: AtomicU64,
    window_bytes: AtomicU64,
    outbox_rows: AtomicU64,
    outbox_bytes: AtomicU64,
    preview_rows: AtomicU64,
    preview_bytes: AtomicU64,
    cache_rows: AtomicU64,
    cache_bytes: AtomicU64,
    cache_copy_bytes: AtomicU64,
}

impl Counters {
    const fn new() -> Self {
        Self {
            tx_count: AtomicU64::new(0),
            tx_noop_count: AtomicU64::new(0),
            commit_soon_count: AtomicU64::new(0),
            durable_tx_count: AtomicU64::new(0),
            wal_sync_count: AtomicU64::new(0),
            passive_ckpt_count: AtomicU64::new(0),
            truncate_ckpt_count: AtomicU64::new(0),
            boot_rebuild_count: AtomicU64::new(0),
            boot_rebuild_bytes: AtomicU64::new(0),
            search_tx_count: AtomicU64::new(0),
            wal_bytes_est: AtomicU64::new(0),
            journal_writes: AtomicU64::new(0),
            journal_bytes: AtomicU64::new(0),
            state_rows: AtomicU64::new(0),
            state_bytes: AtomicU64::new(0),
            doc_rows: AtomicU64::new(0),
            doc_bytes: AtomicU64::new(0),
            draft_rev_rows: AtomicU64::new(0),
            blob_rows: AtomicU64::new(0),
            blob_bytes: AtomicU64::new(0),
            window_rows: AtomicU64::new(0),
            window_bytes: AtomicU64::new(0),
            outbox_rows: AtomicU64::new(0),
            outbox_bytes: AtomicU64::new(0),
            preview_rows: AtomicU64::new(0),
            preview_bytes: AtomicU64::new(0),
            cache_rows: AtomicU64::new(0),
            cache_bytes: AtomicU64::new(0),
            cache_copy_bytes: AtomicU64::new(0),
        }
    }

    fn snapshot(&self) -> Snapshot {
        let g = |a: &AtomicU64| a.load(Ordering::Relaxed);
        Snapshot {
            tx_count: g(&self.tx_count),
            tx_noop_count: g(&self.tx_noop_count),
            commit_soon_count: g(&self.commit_soon_count),
            durable_tx_count: g(&self.durable_tx_count),
            wal_sync_count: g(&self.wal_sync_count),
            passive_ckpt_count: g(&self.passive_ckpt_count),
            truncate_ckpt_count: g(&self.truncate_ckpt_count),
            boot_rebuild_count: g(&self.boot_rebuild_count),
            boot_rebuild_bytes: g(&self.boot_rebuild_bytes),
            search_tx_count: g(&self.search_tx_count),
            wal_bytes_est: g(&self.wal_bytes_est),
            journal_writes: g(&self.journal_writes),
            journal_bytes: g(&self.journal_bytes),
            state_rows: g(&self.state_rows),
            state_bytes: g(&self.state_bytes),
            doc_rows: g(&self.doc_rows),
            doc_bytes: g(&self.doc_bytes),
            draft_rev_rows: g(&self.draft_rev_rows),
            blob_rows: g(&self.blob_rows),
            blob_bytes: g(&self.blob_bytes),
            window_rows: g(&self.window_rows),
            window_bytes: g(&self.window_bytes),
            outbox_rows: g(&self.outbox_rows),
            outbox_bytes: g(&self.outbox_bytes),
            preview_rows: g(&self.preview_rows),
            preview_bytes: g(&self.preview_bytes),
            cache_rows: g(&self.cache_rows),
            cache_bytes: g(&self.cache_bytes),
            cache_copy_bytes: g(&self.cache_copy_bytes),
        }
    }
}

static STATS: Counters = Counters::new();

#[inline]
fn add(a: &AtomicU64, n: u64) {
    a.fetch_add(n, Ordering::Relaxed);
}

#[inline]
pub(in crate::native) fn record_boot_rebuild(bytes: usize) {
    add(&STATS.boot_rebuild_count, 1);
    add(&STATS.boot_rebuild_bytes, bytes as u64);
}

#[inline]
pub(in crate::native) fn record_journal_write(bytes: usize) {
    add(&STATS.journal_writes, 1);
    add(&STATS.journal_bytes, bytes as u64);
}

#[inline]
pub(super) fn record_tx(wrote: bool) {
    add(if wrote { &STATS.tx_count } else { &STATS.tx_noop_count }, 1);
}

#[inline]
pub(super) fn record_commit_soon() {
    add(&STATS.commit_soon_count, 1);
}

#[inline]
pub(super) fn record_durable_tx(wrote: bool) {
    add(if wrote { &STATS.durable_tx_count } else { &STATS.tx_noop_count }, 1);
}

#[inline]
pub(super) fn record_wal_sync() {
    add(&STATS.wal_sync_count, 1);
}

#[inline]
pub(super) fn record_passive_ckpt() {
    add(&STATS.passive_ckpt_count, 1);
}

#[inline]
pub(super) fn record_truncate_ckpt() {
    add(&STATS.truncate_ckpt_count, 1);
}

#[inline]
pub(super) fn record_search_tx() {
    add(&STATS.search_tx_count, 1);
}

#[inline]
pub(super) fn record_state(bytes: usize) {
    add(&STATS.state_rows, 1);
    add(&STATS.state_bytes, bytes as u64);
}

#[inline]
pub(super) fn record_doc(bytes: usize) {
    add(&STATS.doc_rows, 1);
    add(&STATS.doc_bytes, bytes as u64);
}

#[inline]
pub(super) fn record_draft_rev() {
    add(&STATS.draft_rev_rows, 1);
}

#[inline]
pub(super) fn record_draft_revs(rows: usize) {
    if rows > 0 {
        add(&STATS.draft_rev_rows, rows as u64);
    }
}

#[inline]
pub(super) fn record_blob(bytes: usize) {
    add(&STATS.blob_rows, 1);
    add(&STATS.blob_bytes, bytes as u64);
}

#[inline]
pub(super) fn record_blobs(rows: usize, bytes: usize) {
    if rows > 0 {
        add(&STATS.blob_rows, rows as u64);
        add(&STATS.blob_bytes, bytes as u64);
    }
}

#[inline]
pub(super) fn record_window(bytes: usize) {
    add(&STATS.window_rows, 1);
    add(&STATS.window_bytes, bytes as u64);
}

#[inline]
pub(super) fn record_outbox(bytes: usize) {
    add(&STATS.outbox_rows, 1);
    add(&STATS.outbox_bytes, bytes as u64);
}

#[inline]
pub(super) fn record_preview(bytes: usize) {
    add(&STATS.preview_rows, 1);
    add(&STATS.preview_bytes, bytes as u64);
}

#[inline]
pub(super) fn record_cache(key: &str, bytes: usize) {
    add(&STATS.cache_rows, 1);
    let n = bytes as u64;
    add(&STATS.cache_bytes, n);
    if key.starts_with("rune.copy\n") {
        add(&STATS.cache_copy_bytes, n);
    }
}

#[derive(Clone, Copy, Default)]
struct Snapshot {
    tx_count: u64,
    tx_noop_count: u64,
    commit_soon_count: u64,
    durable_tx_count: u64,
    wal_sync_count: u64,
    passive_ckpt_count: u64,
    truncate_ckpt_count: u64,
    boot_rebuild_count: u64,
    boot_rebuild_bytes: u64,
    search_tx_count: u64,
    wal_bytes_est: u64,
    journal_writes: u64,
    journal_bytes: u64,
    state_rows: u64,
    state_bytes: u64,
    doc_rows: u64,
    doc_bytes: u64,
    draft_rev_rows: u64,
    blob_rows: u64,
    blob_bytes: u64,
    window_rows: u64,
    window_bytes: u64,
    outbox_rows: u64,
    outbox_bytes: u64,
    preview_rows: u64,
    preview_bytes: u64,
    cache_rows: u64,
    cache_bytes: u64,
    cache_copy_bytes: u64,
}

impl Snapshot {
    fn delta(self, prev: Self) -> Self {
        Self {
            tx_count: self.tx_count.saturating_sub(prev.tx_count),
            tx_noop_count: self.tx_noop_count.saturating_sub(prev.tx_noop_count),
            commit_soon_count: self.commit_soon_count.saturating_sub(prev.commit_soon_count),
            durable_tx_count: self.durable_tx_count.saturating_sub(prev.durable_tx_count),
            wal_sync_count: self.wal_sync_count.saturating_sub(prev.wal_sync_count),
            passive_ckpt_count: self.passive_ckpt_count.saturating_sub(prev.passive_ckpt_count),
            truncate_ckpt_count: self.truncate_ckpt_count.saturating_sub(prev.truncate_ckpt_count),
            boot_rebuild_count: self.boot_rebuild_count.saturating_sub(prev.boot_rebuild_count),
            boot_rebuild_bytes: self.boot_rebuild_bytes.saturating_sub(prev.boot_rebuild_bytes),
            search_tx_count: self.search_tx_count.saturating_sub(prev.search_tx_count),
            wal_bytes_est: self.wal_bytes_est.saturating_sub(prev.wal_bytes_est),
            journal_writes: self.journal_writes.saturating_sub(prev.journal_writes),
            journal_bytes: self.journal_bytes.saturating_sub(prev.journal_bytes),
            state_rows: self.state_rows.saturating_sub(prev.state_rows),
            state_bytes: self.state_bytes.saturating_sub(prev.state_bytes),
            doc_rows: self.doc_rows.saturating_sub(prev.doc_rows),
            doc_bytes: self.doc_bytes.saturating_sub(prev.doc_bytes),
            draft_rev_rows: self.draft_rev_rows.saturating_sub(prev.draft_rev_rows),
            blob_rows: self.blob_rows.saturating_sub(prev.blob_rows),
            blob_bytes: self.blob_bytes.saturating_sub(prev.blob_bytes),
            window_rows: self.window_rows.saturating_sub(prev.window_rows),
            window_bytes: self.window_bytes.saturating_sub(prev.window_bytes),
            outbox_rows: self.outbox_rows.saturating_sub(prev.outbox_rows),
            outbox_bytes: self.outbox_bytes.saturating_sub(prev.outbox_bytes),
            preview_rows: self.preview_rows.saturating_sub(prev.preview_rows),
            preview_bytes: self.preview_bytes.saturating_sub(prev.preview_bytes),
            cache_rows: self.cache_rows.saturating_sub(prev.cache_rows),
            cache_bytes: self.cache_bytes.saturating_sub(prev.cache_bytes),
            cache_copy_bytes: self.cache_copy_bytes.saturating_sub(prev.cache_copy_bytes),
        }
    }

    fn is_idle(self) -> bool {
        self.tx_count == 0
            && self.tx_noop_count == 0
            && self.durable_tx_count == 0
            && self.wal_sync_count == 0
            && self.passive_ckpt_count == 0
            && self.truncate_ckpt_count == 0
            && self.boot_rebuild_count == 0
            && self.search_tx_count == 0
            && self.journal_writes == 0
    }

    fn logical_bytes(self) -> u64 {
        self.state_bytes
            .saturating_add(self.doc_bytes)
            .saturating_add(self.blob_bytes)
            .saturating_add(self.window_bytes)
            .saturating_add(self.outbox_bytes)
            .saturating_add(self.preview_bytes)
            .saturating_add(self.cache_bytes)
            .saturating_add(self.boot_rebuild_bytes)
    }
}

#[derive(Clone, Copy, Default)]
struct OsIo {
    logical: u64,
    physical: Option<u64>,
}

impl OsIo {
    fn delta(self, prev: Self) -> Self {
        Self {
            logical: self.logical.saturating_sub(prev.logical),
            physical: self.physical.zip(prev.physical).map(|(a, b)| a.saturating_sub(b)),
        }
    }
}

struct TraceState {
    interval: Duration,
    started: Instant,
    last_at: Instant,
    next_report: Instant,
    start_snap: Snapshot,
    prev_snap: Snapshot,
    start_io: OsIo,
    prev_io: OsIo,
}

/// Owned by the single `opencode-storage` writer thread to track WAL deltas and emit periodic
/// stderr lines when `OPENCODE_TRACE_WRITES` is enabled (`1`, `true`, or `<interval_secs>`).
pub(super) struct Tracer {
    last_wal_bytes: u64,
    trace: Option<TraceState>,
}

impl Tracer {
    pub(super) fn new() -> Self {
        let trace = parse_interval().map(|interval| {
            let now = Instant::now();
            let snap = STATS.snapshot();
            let io = read_os_io();
            TraceState {
                interval,
                started: now,
                last_at: now,
                next_report: now.checked_add(interval).unwrap_or(now),
                start_snap: snap,
                prev_snap: snap,
                start_io: io,
                prev_io: io,
            }
        });
        Self { last_wal_bytes: 0, trace }
    }

    pub(super) fn is_enabled(&self) -> bool {
        self.trace.is_some()
    }

    pub(super) fn note_wal(&mut self, wal_bytes: u64) {
        if wal_bytes > self.last_wal_bytes {
            add(&STATS.wal_bytes_est, wal_bytes - self.last_wal_bytes);
        }
        self.last_wal_bytes = wal_bytes;
        self.maybe_report(wal_bytes);
    }

    pub(super) fn reset_wal(&mut self, wal_bytes: u64) {
        self.last_wal_bytes = wal_bytes;
        self.maybe_report(wal_bytes);
    }

    pub(super) fn maybe_report(&mut self, wal_bytes: u64) {
        let Some(t) = self.trace.as_mut() else { return };
        let now = Instant::now();
        if now < t.next_report {
            return;
        }
        let dt = now.saturating_duration_since(t.last_at).as_secs_f64().max(0.001);
        let snap = STATS.snapshot();
        let diff = snap.delta(t.prev_snap);
        let io = read_os_io();
        let io_diff = io.delta(t.prev_io);
        t.last_at = now;
        t.next_report = now.checked_add(t.interval).unwrap_or(now);
        t.prev_snap = snap;
        t.prev_io = io;
        if diff.is_idle() {
            return;
        }
        emit("write-trace", dt, diff, wal_bytes, io_diff);
    }

    pub(super) fn report_final(&self, wal_bytes: u64) {
        let Some(t) = self.trace.as_ref() else { return };
        let dt = t.started.elapsed().as_secs_f64().max(0.001);
        let diff = STATS.snapshot().delta(t.start_snap);
        let io_diff = read_os_io().delta(t.start_io);
        emit("write-trace-total", dt, diff, wal_bytes, io_diff);
    }
}

fn emit(tag: &str, dt: f64, d: Snapshot, wal_bytes: u64, io: OsIo) {
    let logical = d.logical_bytes() as f64 / KIB;
    let rate = logical / dt;
    let kib = |b: u64| b as f64 / KIB;
    match io.physical {
        Some(phys) => eprintln!(
            "opencode-storage: {tag} dt={dt:.1}s tx={}(noop={}) soon={} full={} sync={} ckpt={}p/{}t wal={:.1}KiB(+{:.1}KiB) boot={}({:.1}KiB) search_fts={} mmap={}({:.1}KiB) logical={logical:.1}KiB({rate:.2}KiB/s) [state={}:{:.1} doc={}:{:.1} rev={} blob={}:{:.1} win={}:{:.1} outbox={}:{:.1} prev={}:{:.1} cache={}:{:.1}(copy={:.1})] os_log={:.1}KiB({:.2}KiB/s) os_phys={:.1}KiB({:.2}KiB/s)",
            d.tx_count, d.tx_noop_count, d.commit_soon_count, d.durable_tx_count, d.wal_sync_count,
            d.passive_ckpt_count, d.truncate_ckpt_count, kib(wal_bytes), kib(d.wal_bytes_est),
            d.boot_rebuild_count, kib(d.boot_rebuild_bytes), d.search_tx_count,
            d.journal_writes, kib(d.journal_bytes),
            d.state_rows, kib(d.state_bytes), d.doc_rows, kib(d.doc_bytes), d.draft_rev_rows,
            d.blob_rows, kib(d.blob_bytes), d.window_rows, kib(d.window_bytes),
            d.outbox_rows, kib(d.outbox_bytes), d.preview_rows, kib(d.preview_bytes),
            d.cache_rows, kib(d.cache_bytes), kib(d.cache_copy_bytes),
            kib(io.logical), kib(io.logical) / dt, kib(phys), kib(phys) / dt,
        ),
        None => eprintln!(
            "opencode-storage: {tag} dt={dt:.1}s tx={}(noop={}) soon={} full={} sync={} ckpt={}p/{}t wal={:.1}KiB(+{:.1}KiB) boot={}({:.1}KiB) search_fts={} mmap={}({:.1}KiB) logical={logical:.1}KiB({rate:.2}KiB/s) [state={}:{:.1} doc={}:{:.1} rev={} blob={}:{:.1} win={}:{:.1} outbox={}:{:.1} prev={}:{:.1} cache={}:{:.1}(copy={:.1})] os_write={:.1}KiB({:.2}KiB/s)",
            d.tx_count, d.tx_noop_count, d.commit_soon_count, d.durable_tx_count, d.wal_sync_count,
            d.passive_ckpt_count, d.truncate_ckpt_count, kib(wal_bytes), kib(d.wal_bytes_est),
            d.boot_rebuild_count, kib(d.boot_rebuild_bytes), d.search_tx_count,
            d.journal_writes, kib(d.journal_bytes),
            d.state_rows, kib(d.state_bytes), d.doc_rows, kib(d.doc_bytes), d.draft_rev_rows,
            d.blob_rows, kib(d.blob_bytes), d.window_rows, kib(d.window_bytes),
            d.outbox_rows, kib(d.outbox_bytes), d.preview_rows, kib(d.preview_bytes),
            d.cache_rows, kib(d.cache_bytes), kib(d.cache_copy_bytes),
            kib(io.logical), kib(io.logical) / dt,
        ),
    }
}

fn parse_interval() -> Option<Duration> {
    let raw = std::env::var_os("OPENCODE_TRACE_WRITES")?;
    let s = raw.to_string_lossy();
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed == "0" || trimmed.eq_ignore_ascii_case("false") {
        return None;
    }
    if trimmed == "1" || trimmed.eq_ignore_ascii_case("true") {
        return Some(Duration::from_secs(DEFAULT_INTERVAL_SECS));
    }
    let secs = trimmed
        .parse::<u64>()
        .ok()
        .filter(|&n| n > 0)
        .map_or(DEFAULT_INTERVAL_SECS, |n| n.min(MAX_INTERVAL_SECS));
    Some(Duration::from_secs(secs))
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn read_os_io() -> OsIo {
    // SAFETY: `rusage_info_v4` is a plain C struct owned by this frame; `proc_pid_rusage` populates
    // it for `getpid()` through the `rusage_info_t` pointer parameter.
    unsafe {
        let mut info: libc::rusage_info_v4 = std::mem::zeroed();
        if libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V4, (&raw mut info).cast::<libc::rusage_info_t>()) == 0 {
            return OsIo { logical: info.ri_logical_writes, physical: Some(info.ri_diskio_byteswritten) };
        }
    }
    OsIo::default()
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn read_os_io() -> OsIo {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessIoCounters, IO_COUNTERS};
    // SAFETY: `IO_COUNTERS` is a plain C struct owned by this frame, filled for this process's
    // pseudo-handle.
    unsafe {
        let mut c: IO_COUNTERS = std::mem::zeroed();
        if GetProcessIoCounters(GetCurrentProcess(), &mut c) != 0 {
            return OsIo { logical: c.WriteTransferCount, physical: None };
        }
    }
    OsIo::default()
}

#[cfg(target_os = "linux")]
fn read_os_io() -> OsIo {
    let Ok(text) = std::fs::read_to_string("/proc/self/io") else { return OsIo::default() };
    let mut logical = 0u64;
    let mut physical = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("wchar:") {
            logical = v.trim().parse().unwrap_or(logical);
        } else if let Some(v) = line.strip_prefix("write_bytes:") {
            physical = v.trim().parse().ok();
        }
    }
    OsIo { logical, physical }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn read_os_io() -> OsIo {
    OsIo::default()
}
