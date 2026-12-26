//! Browser `wasm32` [`WasmVtCore`] adapter backing `crate::VtCore` with a standalone, lazily
//! fetched zero-import `terminal.wasm` `WebAssembly.Instance` (one instance per terminal session).

#![forbid(unsafe_code)]

mod host;
#[allow(dead_code)]
mod snapshot;
pub(crate) mod state;
#[allow(dead_code)]
mod wire;

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use opencode_kit::async_task::spawn_async;
use rune_core::Waker;
use rune_core::time::Instant;

use self::host::GuestInstance;
use self::snapshot::{DecodeSnapshotError, decode_snapshot};
use self::wire::WireRowCache;
use crate::compress::StepOutcome;
use crate::ffi::GhosttyMode;
use crate::inbox::SocketWait;
use crate::pty::{
    COALESCE_BUDGET, COALESCE_MAX_BYTES, DirtyKind, RestoreState, Screen, SessionStatus,
    SharedState, TerminalConfig, WorkerCmd, apply_worker_cmd, build_core,
};
use crate::theme::TerminalTheme;
use crate::types::{
    KeyInput, MouseInput, ScrollOp, SelectionOp, TerminalRow, TerminalSnapshot, VtEvent,
};

pub(crate) use self::host::{ensure_loaded, status, subscribe, total_guest_scratch_bytes};
pub(crate) use self::state::{FrameCap, LoadStatus};

const KEEP_SCRATCH_CAP: usize = 64 * 1024;
/// Hard byte cap for commands buffered while a cold-loading stream terminal awaits `terminal.wasm`.
const MAX_PENDING_STREAM_BYTES: usize = 8 * 1024 * 1024;
const ENGINE_FAILED: &str = "Terminal engine failed";
const STREAM_BUFFER_OVERFLOW: &str = "Terminal output exceeded buffer while loading engine";

fn monotonic_ms() -> f64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_secs_f64() * 1_000.0
}

/// Drop-in `wasm32` replacement for `crate::core::VtCore`, owning a dedicated `terminal.wasm`
/// instance so dropping the session drops its `WebAssembly.Instance` references and lets the
/// browser reclaim its linear memory.
pub struct WasmVtCore {
    inst: GuestInstance,
    row_cache: WireRowCache,
    last_viewport_rows: Vec<Arc<TerminalRow>>,
    theme: TerminalTheme,
    cols: u16,
    rows: u16,
    cache_bytes_dirty: bool,
    guest_cache_warm: bool,
    in_buf: Vec<u8>,
    out_buf: Vec<u8>,
}

impl Drop for WasmVtCore {
    fn drop(&mut self) {
        self.inst.call_void0(&self.inst.term_free);
    }
}

impl WasmVtCore {
    pub fn new(
        cols: u16,
        rows: u16,
        scrollback_lines: usize,
        theme: TerminalTheme,
    ) -> Result<Self, String> {
        let (cols, rows) = (cols.max(1), rows.max(1));
        let inst = host::instantiate()?;
        let mut in_buf = Vec::new();
        wire::encode_new(cols, rows, scrollback_lines.min(u32::MAX as usize) as u32, &theme, &mut in_buf);
        let ok = {
            let Some(buf) = inst.stage(&in_buf) else {
                return Err("failed to stage terminal init payload".to_owned());
            };
            inst.call2_i32(&inst.term_new, buf.ptr, buf.len) == Some(1)
        };
        if !ok {
            return Err("failed to initialize terminal engine".to_owned());
        }
        in_buf.clear();
        Ok(Self {
            inst,
            row_cache: WireRowCache::new(),
            last_viewport_rows: Vec::new(),
            theme,
            cols,
            rows,
            cache_bytes_dirty: false,
            guest_cache_warm: false,
            in_buf,
            out_buf: Vec::new(),
        })
    }

    /// Returns an error message once the underlying `terminal.wasm` instance has trapped,
    /// run out of memory, or emitted malformed wire bytes.
    pub(crate) fn failed_error(&self) -> Option<&'static str> {
        self.inst.is_poisoned().then_some(ENGINE_FAILED)
    }

    /// Bytes currently held by this instance's reusable 64 KiB guest staging slab (off host heap).
    pub fn guest_scratch_bytes(&self) -> usize {
        self.inst.scratch_bytes()
    }

    fn read_required_out(&self, len: Option<i32>) -> Vec<u8> {
        let Some(n) = len else {
            return Vec::new();
        };
        if n < 0 {
            self.inst.poison();
            return Vec::new();
        }
        self.inst.read_out_vec(n).unwrap_or_default()
    }

    pub fn set_theme(&mut self, theme: TerminalTheme) {
        wire::encode_theme(&theme, &mut self.in_buf);
        let ok = self
            .inst
            .stage(&self.in_buf)
            .is_some_and(|buf| self.inst.call2_i32(&self.inst.term_set_theme, buf.ptr, buf.len) == Some(1));
        if !ok {
            self.inst.poison();
        }
        self.theme = theme;
        self.row_cache.clear();
        self.last_viewport_rows.clear();
        self.cache_bytes_dirty = true;
    }

    pub fn color_scheme_report(&self) -> Option<Vec<u8>> {
        let len = self.inst.call0_i32(&self.inst.term_color_scheme_report)?;
        (len >= 0).then(|| self.inst.read_out_vec(len)).flatten()
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let ok = self
            .inst
            .stage(bytes)
            .is_some_and(|buf| self.inst.call3_f64_i32(&self.inst.term_vt_write, buf.ptr, buf.len, monotonic_ms()) == Some(1));
        if !ok {
            self.inst.poison();
            return;
        }
        self.guest_cache_warm = true;
    }

    pub fn take_pty_writes(&mut self) -> Vec<u8> {
        let len = self.inst.call0_i32(&self.inst.term_take_pty_writes);
        self.read_required_out(len)
    }

    pub fn take_events(&mut self) -> Vec<VtEvent> {
        let mut out = Vec::new();
        for iter in 0..wire::MAX_EVENT_DRAIN_ITERS {
            let Some(len) = self.inst.call1_i32(&self.inst.term_take_events, wire::MAX_EVENT_BATCH as u32) else {
                return Vec::new();
            };
            let allow_empty = iter == 0;
            if len == 0 {
                if allow_empty {
                    break;
                }
                self.inst.poison();
                return Vec::new();
            }
            if len < 0 || !self.inst.read_out_into(len, &mut self.out_buf) {
                self.inst.poison();
                return Vec::new();
            }
            let Some(has_more) = wire::decode_events_into(&self.out_buf, allow_empty, &mut out) else {
                self.inst.poison();
                return Vec::new();
            };
            if !has_more {
                break;
            }
            if iter + 1 == wire::MAX_EVENT_DRAIN_ITERS {
                self.inst.poison();
                return Vec::new();
            }
        }
        if self.out_buf.capacity() > KEEP_SCRATCH_CAP {
            self.out_buf.clear();
            self.out_buf.shrink_to(KEEP_SCRATCH_CAP);
        }
        out
    }

    pub fn render_held(&self) -> bool {
        self.inst.call0_i32(&self.inst.term_render_held) == Some(1)
    }

    pub fn clear_render_hold(&mut self) {
        self.inst.call_void0(&self.inst.term_clear_render_hold);
    }

    pub fn resize(&mut self, cols: u16, rows: u16, cell_w_px: u32, cell_h_px: u32) {
        let (cols, rows, cw, ch) = (cols.max(1), rows.max(1), cell_w_px.max(1), cell_h_px.max(1));
        self.cols = cols;
        self.rows = rows;
        self.inst.call_void4(&self.inst.term_resize, u32::from(cols), u32::from(rows), cw, ch);
        self.row_cache.clear();
        self.last_viewport_rows.clear();
        self.cache_bytes_dirty = true;
    }

    pub(crate) fn reset_mouse(&mut self) {
        self.inst.call_void0(&self.inst.term_reset_mouse);
    }

    pub(crate) fn compression_activity(&self) -> u64 {
        0
    }

    pub(crate) fn compress_incremental(&mut self) -> StepOutcome {
        StepOutcome::Unsupported
    }

    pub(crate) fn clear_screen(&mut self) {
        // Reuse the existing `term_clear_scrollback` export so the 30-export `terminal.wasm` ABI
        // stays unchanged; the guest runs `VtCore::clear_screen`.
        self.inst.call_void0(&self.inst.term_clear_scrollback);
        self.last_viewport_rows.clear();
        self.trim_row_cache();
    }

    pub(crate) fn has_cached_rows(&self) -> bool {
        self.guest_cache_warm
            || self.inst.has_scratch()
            || !self.row_cache.is_empty()
            || self.in_buf.capacity() > KEEP_SCRATCH_CAP
            || self.out_buf.capacity() > KEEP_SCRATCH_CAP
    }

    pub(crate) fn trim_row_cache(&mut self) {
        self.inst.call_void0(&self.inst.term_trim_cache);
        self.inst.release_scratch();
        self.row_cache.clear();
        if self.in_buf.capacity() > 0 {
            self.in_buf = Vec::new();
        }
        if self.out_buf.capacity() > 0 {
            self.out_buf = Vec::new();
        }
        self.guest_cache_warm = false;
        self.cache_bytes_dirty = true;
    }

    pub(crate) fn sync_cache_bytes(&mut self, shared: &SharedState) {
        if std::mem::take(&mut self.cache_bytes_dirty) {
            let bytes = self
                .row_cache
                .estimated_bytes(&self.last_viewport_rows)
                .saturating_add(self.in_buf.capacity())
                .saturating_add(self.out_buf.capacity())
                .saturating_add(
                    self.last_viewport_rows
                        .capacity()
                        .saturating_mul(std::mem::size_of::<Arc<TerminalRow>>()),
                );
            shared.worker_cache_bytes.store(bytes, Ordering::Relaxed);
        }
    }

    pub fn scroll(&mut self, op: ScrollOp) {
        let (tag, lo, hi) = wire::encode_scroll(op);
        self.inst.call_void3(&self.inst.term_scroll, tag, lo, hi);
    }

    pub fn select(&mut self, op: SelectionOp) {
        wire::encode_selection(op, &mut self.in_buf);
        if let Some(buf) = self.inst.stage(&self.in_buf) {
            self.inst.call_void2(&self.inst.term_select, buf.ptr, buf.len);
        }
        self.guest_cache_warm = true;
    }

    pub fn selected_text(&self) -> Option<String> {
        let len = self.inst.call0_i32(&self.inst.term_selected_text)?;
        (len >= 0)
            .then(|| self.inst.read_out_vec(len).and_then(|b| String::from_utf8(b).ok()))
            .flatten()
    }

    pub fn selected_html(&self) -> Option<String> {
        let len = self.inst.call0_i32(&self.inst.term_selected_html)?;
        (len >= 0)
            .then(|| self.inst.read_out_vec(len).and_then(|b| String::from_utf8(b).ok()))
            .flatten()
    }

    pub fn hyperlink_at(&self, col: u16, row: u16) -> Option<String> {
        let len = self.inst.call2_i32(&self.inst.term_hyperlink_at, u32::from(col), u32::from(row))?;
        (len >= 0)
            .then(|| self.inst.read_out_vec(len).and_then(|b| String::from_utf8(b).ok()))
            .flatten()
    }

    pub fn mode_enabled(&self, mode: GhosttyMode) -> bool {
        self.inst.call1_i32(&self.inst.term_mode_enabled, u32::from(mode)) == Some(1)
    }

    pub fn find(&mut self, needle: Option<&str>) {
        match needle {
            None => self.inst.call_void3(&self.inst.term_find, 0, 0, 0),
            Some(s) => {
                if let Some(buf) = self.inst.stage(s.as_bytes()) {
                    self.inst.call_void3(&self.inst.term_find, buf.ptr, buf.len, 1);
                }
            }
        }
        self.guest_cache_warm = true;
    }

    pub fn find_step(&mut self, older: bool) {
        self.inst.call_void1(&self.inst.term_find_step, u32::from(older));
    }

    pub fn encode_key(&mut self, input: &KeyInput) -> Vec<u8> {
        if wire::encode_key(input, &mut self.in_buf).is_none() {
            return Vec::new();
        }
        let Some(buf) = self.inst.stage(&self.in_buf) else {
            return Vec::new();
        };
        let len = self.inst.call2_i32(&self.inst.term_encode_key, buf.ptr, buf.len);
        drop(buf);
        self.read_required_out(len)
    }

    pub fn encode_mouse(&mut self, input: MouseInput) -> Vec<u8> {
        wire::encode_mouse(input, &mut self.in_buf);
        let Some(buf) = self.inst.stage(&self.in_buf) else {
            return Vec::new();
        };
        let len = self.inst.call2_i32(&self.inst.term_encode_mouse, buf.ptr, buf.len);
        drop(buf);
        self.read_required_out(len)
    }

    pub fn encode_paste(&self, text: &str) -> Vec<u8> {
        if text.is_empty() {
            return Vec::new();
        }
        let Some(buf) = self.inst.stage(text.as_bytes()) else {
            return Vec::new();
        };
        let len = self.inst.call2_i32(&self.inst.term_encode_paste, buf.ptr, buf.len);
        drop(buf);
        self.read_required_out(len)
    }

    pub fn is_paste_safe(text: &str) -> bool {
        !text.contains('\n') && !text.contains('\r') && !text.contains("\x1b[201~")
    }

    pub fn serialize_vt(&self) -> Vec<u8> {
        self.read_required_out(self.inst.call2_i32(&self.inst.term_serialize_vt, 0, 0))
    }

    pub fn serialize_vt_capped(&self, max_scrollback: usize) -> Vec<u8> {
        let cap = max_scrollback.min(u32::MAX as usize) as u32;
        self.read_required_out(self.inst.call2_i32(&self.inst.term_serialize_vt, 1, cap))
    }

    pub fn snapshot(&mut self) -> Arc<TerminalSnapshot> {
        if let Some(snap) = self.fetch_snapshot(false) {
            return snap;
        }
        self.row_cache.clear();
        if !self.inst.is_poisoned()
            && let Some(snap) = self.fetch_snapshot(true)
        {
            return snap;
        }
        self.inst.poison();
        Arc::new(TerminalSnapshot::blank(self.cols, self.rows, &self.theme))
    }

    fn fetch_snapshot(&mut self, full: bool) -> Option<Arc<TerminalSnapshot>> {
        let len = self.inst.call1_i32(&self.inst.term_snapshot, u32::from(full))?;
        if len <= 0 || !self.inst.read_out_into(len, &mut self.out_buf) {
            self.inst.poison();
            return None;
        }
        let decoded = match decode_snapshot(&self.out_buf, &mut self.row_cache) {
            Ok(snap) => snap,
            Err(DecodeSnapshotError::CacheMiss) => return None,
            Err(DecodeSnapshotError::Malformed) => {
                self.inst.poison();
                return None;
            }
        };
        self.last_viewport_rows.clone_from(&decoded.screen_rows);
        self.cols = decoded.cols;
        self.rows = decoded.rows;
        self.cache_bytes_dirty = true;
        self.guest_cache_warm = true;
        if self.out_buf.capacity() > KEEP_SCRATCH_CAP {
            self.out_buf.clear();
            self.out_buf.shrink_to(KEEP_SCRATCH_CAP);
        }
        Some(Arc::new(decoded))
    }
}

fn stream_cmd_bytes(cmd: &WorkerCmd) -> usize {
    let heap = match cmd {
        WorkerCmd::WriteRaw(b) | WorkerCmd::Output(b) => b.len(),
        WorkerCmd::Paste(s) => s.len(),
        WorkerCmd::Find(Some(s)) => s.len(),
        WorkerCmd::Key(k) => k.text.as_ref().map_or(0, String::len),
        _ => 0,
    };
    std::mem::size_of::<WorkerCmd>().saturating_add(heap)
}

fn push_pending_stream(
    pending: &mut VecDeque<WorkerCmd>,
    pending_bytes: &mut usize,
    cmd: WorkerCmd,
) -> bool {
    if matches!(cmd, WorkerCmd::Nudge) {
        return true;
    }
    if let WorkerCmd::Output(chunk) = cmd {
        if let Some(WorkerCmd::Output(prev)) = pending.back_mut() {
            let Some(next) = pending_bytes.checked_add(chunk.len()) else { return false };
            if next > MAX_PENDING_STREAM_BYTES { return false; }
            prev.extend_from_slice(&chunk);
            *pending_bytes = next;
            return true;
        }
        let add = std::mem::size_of::<WorkerCmd>().saturating_add(chunk.len());
        let Some(next) = pending_bytes.checked_add(add) else { return false };
        if next > MAX_PENDING_STREAM_BYTES { return false; }
        pending.push_back(WorkerCmd::Output(chunk));
        *pending_bytes = next;
        return true;
    }
    let Some(next) = pending_bytes.checked_add(stream_cmd_bytes(&cmd)) else { return false };
    if next > MAX_PENDING_STREAM_BYTES { return false; }
    pending.push_back(cmd);
    *pending_bytes = next;
    true
}

/// Runs a headless/story `StreamHandle` terminal on the browser event loop after lazily loading
/// `terminal.wasm`, coalescing adjacent VT output under a strict byte budget and failing closed
/// on overflow or guest engine failure.
pub(crate) fn start_stream(
    config: TerminalConfig,
    restore: Option<RestoreState>,
    rx: Receiver<WorkerCmd>,
    wait: Arc<SocketWait>,
    shared: Arc<SharedState>,
    waker: Waker,
) {
    drop(spawn_async("terminal-stream", async move {
        let fail = |msg: String| {
            shared.set_status(SessionStatus::Failed(msg));
            waker();
        };
        let mut pending = VecDeque::new();
        let mut pending_bytes = 0usize;
        let _ = ensure_loaded(&wait);
        loop {
            loop {
                match rx.try_recv() {
                    Ok(WorkerCmd::Shutdown) | Err(TryRecvError::Disconnected) => return,
                    Ok(cmd) => {
                        if !push_pending_stream(&mut pending, &mut pending_bytes, cmd) {
                            drop(pending);
                            drop(rx);
                            fail(STREAM_BUFFER_OVERFLOW.into());
                            return;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                }
            }
            match status() {
                LoadStatus::Ready => break,
                LoadStatus::Failed => {
                    drop(pending);
                    fail("Failed to load terminal engine".into());
                    return;
                }
                LoadStatus::Loading => {
                    subscribe(&wait);
                    wait.wait(None).await;
                }
            }
        }
        let core = match build_core(&config, restore.as_ref()) {
            Ok(core) => core,
            Err(msg) => {
                drop(pending);
                fail(msg);
                return;
            }
        };
        let mut screen = Screen::new(core, true);
        screen.changed(&shared, &waker);
        if let Some(err) = screen.core.failed_error() {
            drop(pending);
            fail(err.into());
            return;
        }
        let mut sink = Vec::new();
        loop {
            let (mut dirty, mut show, burst, mut fed, mut more) = (DirtyKind::None, None, Instant::now(), 0usize, false);
            sink.clear();
            loop {
                let next = match pending.pop_front() {
                    Some(cmd) => Some(cmd),
                    None => match rx.try_recv() {
                        Ok(cmd) => Some(cmd),
                        Err(TryRecvError::Empty) => None,
                        Err(TryRecvError::Disconnected) => return,
                    },
                };
                let Some(cmd) = next else { break };
                match cmd {
                    WorkerCmd::Show(reply) => show = Some(reply),
                    WorkerCmd::Output(chunk) => {
                        fed += chunk.len();
                        shared.cursor.fetch_add(chunk.len() as i64, Ordering::AcqRel);
                        screen.feed(&chunk, &shared, &waker);
                        drop(screen.core.take_pty_writes());
                        dirty.mark_output();
                    }
                    other => {
                        if !apply_worker_cmd(other, &mut screen, &shared, &mut sink, &mut dirty) {
                            return;
                        }
                    }
                }
                if let Some(err) = screen.core.failed_error() {
                    fail(err.into());
                    return;
                }
                if fed >= COALESCE_MAX_BYTES || burst.elapsed() >= COALESCE_BUDGET {
                    more = true;
                    break;
                }
            }
            match dirty {
                DirtyKind::Immediate => screen.changed(&shared, &waker),
                DirtyKind::Output => screen.changed_output(&shared, &waker),
                DirtyKind::None => screen.woke(&shared, &waker),
            }
            if let Some(reply) = show {
                screen.show(&shared, &waker, reply);
            }
            if !more {
                screen.tick_idle(&shared);
            }
            if let Some(err) = screen.core.failed_error() {
                fail(err.into());
                return;
            }
            let delay = more
                .then_some(Duration::ZERO)
                .or_else(|| screen.deadline().map(|at| at.saturating_duration_since(Instant::now())));
            wait.wait(delay).await;
        }
    }));
}