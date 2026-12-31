//! Off-main-thread terminal session worker (`TerminalSession`) and deterministic [`StreamHandle`].
//! An OpenCode session terminal's worker lives in `persistent_pty.rs`.
//!
//! Every worker sleeps until it has something to do: a stream's worker on its channel, a
//! persistent PTY's on its socket and channel together (`inbox.rs`). Neither wakes on a timer
//! unless a program holds its frame (`?2026`), a resize waits out its debounce, or idle
//! scrollback compression (`compress.rs`) is finishing a pass.

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, PoisonError, TryLockError};
use std::time::Duration;
use rune_core::time::Instant;

use opencode_kit::client::Server;
use rune_core::Waker;

use crate::compress::{self, Compress};
use crate::VtCore;
use crate::inbox::{Inbox, SocketWait};
#[cfg(not(target_arch = "wasm32"))]
use crate::persistent_pty::run_persistent_worker;
use crate::publish::{self, FOREGROUND_ECHO_WINDOW, Handoff, PressureMode, Publish, Urgency};
pub(crate) use crate::pty_worker::{DirtyKind, apply_worker_cmd};
#[cfg(not(target_arch = "wasm32"))]
use crate::pty_worker::run_stream_worker;
use crate::theme::TerminalTheme;
use crate::types::{KeyInput, MouseInput, MouseKind, ScrollOp, SelectionOp, TerminalSnapshot, VtEvent};

/// Matches official OpenCode's `persistedScrollbackRows` (`packages/gui-plugins/src/terminal/terminal.tsx`).
pub const MAX_PERSIST_SCROLLBACK: usize = 2_000;
/// Default scrollback lines retained per terminal (`TerminalConfig::scrollback_lines`).
/// Desktop matches official OpenCode's `scrollback: 10_000`
/// (`packages/gui-plugins/src/terminal/terminal.tsx`); `wasm32` caps at `2_000` lines because
/// browser linear memory cannot reclaim idle scrollback pages (`compress.rs`), saving ~5–8 MiB
/// per terminal tab on mobile/web.
#[cfg(not(target_arch = "wasm32"))]
pub const DEFAULT_SCROLLBACK_LINES: usize = 10_000;
#[cfg(target_arch = "wasm32")]
pub const DEFAULT_SCROLLBACK_LINES: usize = 2_000;
/// The most output fed before the worker looks at its commands again.
pub(crate) const COALESCE_BUDGET: Duration = Duration::from_millis(2);
pub(crate) const COALESCE_MAX_BYTES: usize = 256 * 1024;
/// A UI that hasn't read a snapshot for this long is showing the terminal again: it waits for
/// the screen as it is instead of drawing the old one first.
const SHOWN_AGAIN: Duration = Duration::from_millis(50);
/// The longest a returning reader waits for that screen.
const SHOW_WAIT: Duration = Duration::from_millis(16);

#[derive(Clone, Debug)]
pub struct TerminalConfig {
    pub cols: u16,
    pub rows: u16,
    pub cell_w_px: u32,
    pub cell_h_px: u32,
    pub scrollback_lines: usize,
    pub theme: TerminalTheme,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            cols: 80,
            rows: 24,
            cell_w_px: 8,
            cell_h_px: 18,
            scrollback_lines: DEFAULT_SCROLLBACK_LINES,
            theme: TerminalTheme::default(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct RestoreState {
    pub buffer: Vec<u8>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    pub scroll_y: Option<usize>,
    pub cursor: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersistedTerminal {
    pub buffer: Vec<u8>,
    pub cols: u16,
    pub rows: u16,
    pub scroll_y: u64,
    pub cursor: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionStatus {
    Connecting,
    Connected,
    Exited { code: Option<u32> },
    Failed(String),
}

pub(crate) enum WorkerCmd {
    WriteRaw(Vec<u8>),
    Key(KeyInput),
    Mouse(MouseInput),
    /// Coalesced latest pointer motion stored in [`SharedState::pending_mouse_move`], fenced by
    /// its monotonic generation so a stale wake never consumes a newer post-barrier move.
    MouseMove(u64),
    Paste(String),
    Scroll(ScrollOp),
    Resize {
        cols: u16,
        rows: u16,
        cell_w_px: u32,
        cell_h_px: u32,
    },
    Select(SelectionOp),
    SetTheme(TerminalTheme),
    Persist(Sender<PersistedTerminal>),
    /// The user pressed on the pane, which takes control of a shared terminal at its size.
    Interact,
    /// Ctrl+Break, for a Windows console.
    Break,
    /// Find this in the screen and scrollback (`None`: stop).
    Find(Option<String>),
    /// Select the next match, toward older output when true.
    FindStep(bool),
    /// The OSC 8 link at a viewport cell.
    LinkAt { col: u16, row: u16, reply: Sender<Option<String>> },
    /// The selection as HTML.
    SelectionHtml(Sender<Option<String>>),
    /// Clear the visible primary screen (keeping the active prompt row) and scrollback.
    ClearScreen,
    /// A stream's program wrote this.
    Output(Vec<u8>),
    /// A stream's program exited.
    Exit(Option<u32>),
    /// The UI read the snapshot; publish the screen if it changed since.
    Nudge,
    /// The UI is about to draw a terminal it hadn't drawn for a while: publish the screen now
    /// and say when it's there.
    Show(Sender<()>),
    Shutdown,
}

/// OS-backed mutex recovering from poison (`PoisonError::into_inner`) with `Option`-returning
/// `try_lock`, preserving call-site ergonomics across `crates/terminal` without `parking_lot`.
#[repr(transparent)]
pub(crate) struct Lock<T>(StdMutex<T>);

impl<T> Lock<T> {
    #[inline]
    pub(crate) fn new(value: T) -> Self {
        Self(StdMutex::new(value))
    }

    #[inline]
    pub(crate) fn lock(&self) -> MutexGuard<'_, T> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[inline]
    pub(crate) fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        match self.0.try_lock() {
            Ok(guard) => Some(guard),
            Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }
}

/// `Lock<Vec<VtEvent>>` with a `has_events` gate synced on guard drop while locked (covers `persistent_pty.rs`).
pub(crate) struct EventQueue { inner: Lock<Vec<VtEvent>>, has_events: AtomicBool }
pub(crate) struct EventGuard<'a>(MutexGuard<'a, Vec<VtEvent>>, &'a AtomicBool);
impl std::ops::Deref for EventGuard<'_> { type Target = Vec<VtEvent>; fn deref(&self) -> &Vec<VtEvent> { &self.0 } }
impl std::ops::DerefMut for EventGuard<'_> { fn deref_mut(&mut self) -> &mut Vec<VtEvent> { &mut self.0 } }
impl Drop for EventGuard<'_> { fn drop(&mut self) { let has = !self.0.is_empty(); self.1.store(has, if has { Ordering::Release } else { Ordering::Relaxed }); } }
impl EventQueue {
    pub(crate) fn lock(&self) -> EventGuard<'_> { EventGuard(self.inner.lock(), &self.has_events) }
    pub(crate) fn try_lock(&self) -> Option<EventGuard<'_>> { self.inner.try_lock().map(|g| EventGuard(g, &self.has_events)) }
}

pub(crate) struct SharedState {
    pub(crate) snapshot: Lock<Arc<TerminalSnapshot>>,
    pub(crate) handoff: Handoff,
    /// Bumped by every publish and status change, so a view can tell it changed without reading.
    pub(crate) generation: AtomicU64,
    /// When the UI last read the snapshot (ns on the monotonic clock).
    pub(crate) read_at: AtomicU64,
    pub(crate) status: Lock<SessionStatus>,
    pub(crate) retryable_failure: AtomicBool,
    pub(crate) selected_text: Lock<Option<String>>,
    pub(crate) events: EventQueue,
    pub(crate) pending_mouse_move: Lock<Option<(u64, MouseInput)>>,
    pub(crate) has_pending_mouse_move: AtomicBool,
    pub(crate) mouse_move_gen: AtomicU64,
    pub(crate) cursor: AtomicI64,
    pub(crate) revealed: AtomicBool,
    pub(crate) worker_cache_bytes: AtomicUsize,
}

impl SharedState {
    fn new(snapshot: Arc<TerminalSnapshot>, status: SessionStatus, cursor: i64, revealed: bool) -> SharedState {
        SharedState {
            snapshot: Lock::new(snapshot), handoff: Handoff::default(), generation: AtomicU64::new(0),
            read_at: AtomicU64::new(0), status: Lock::new(status), retryable_failure: AtomicBool::new(false), selected_text: Lock::new(None),
            events: EventQueue { inner: Lock::new(Vec::new()), has_events: AtomicBool::new(false) },
            pending_mouse_move: Lock::new(None), has_pending_mouse_move: AtomicBool::new(false), mouse_move_gen: AtomicU64::new(0), cursor: AtomicI64::new(cursor),
            revealed: AtomicBool::new(revealed), worker_cache_bytes: AtomicUsize::new(0),
        }
    }

    pub(crate) fn set_status(&self, status: SessionStatus) {
        self.set_status_with_retryable(status, false);
    }

    pub(crate) fn set_status_with_retryable(&self, status: SessionStatus, retryable: bool) {
        let mut slot = self.status.lock();
        self.retryable_failure
            .store(retryable && matches!(status, SessionStatus::Failed(_)), Ordering::Release);
        *slot = status;
        drop(slot);
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Takes the coalesced mouse move only if its generation matches `expected_seq` so a stale
    /// `WorkerCmd::MouseMove` queued before a flush barrier cannot consume a newer post-barrier move.
    pub(crate) fn take_pending_mouse_move(&self, expected_seq: u64) -> Option<MouseInput> {
        let mut slot = self.pending_mouse_move.lock();
        if slot.is_some_and(|(seq, _)| seq == expected_seq) {
            let taken = slot.take().map(|(_, mouse)| mouse);
            self.has_pending_mouse_move.store(false, Ordering::Relaxed);
            taken
        } else {
            None
        }
    }
}

/// Handle returned by [`TerminalSession::spawn_stream`] to drive a headless/story terminal.
#[derive(Clone)]
pub struct StreamHandle {
    inbox: Inbox,
}

impl StreamHandle {
    pub fn feed(&self, bytes: impl AsRef<[u8]>) {
        self.inbox.send(WorkerCmd::Output(bytes.as_ref().to_vec()));
    }

    pub fn exit(&self, code: Option<u32>) {
        self.inbox.send(WorkerCmd::Exit(code));
    }
}

/// Lightweight `Send` handle so background save threads (`opencode-saves`) can snapshot a
/// terminal's 2,000-row VT buffer without blocking the UI thread or holding `TerminalSession` alive.
#[derive(Clone)]
pub struct SessionPersistHandle {
    inbox: Inbox,
}

impl SessionPersistHandle {
    pub fn capture(&self, timeout: Duration) -> Option<PersistedTerminal> {
        // A page's worker runs on the thread that would wait for it.
        if cfg!(target_arch = "wasm32") {
            return None;
        }
        let (tx, rx) = mpsc::channel();
        self.inbox.send(WorkerCmd::Persist(tx)).then_some(())?;
        rx.recv_timeout(timeout).ok()
    }
}

pub struct TerminalSession {
    pub(crate) shared: Arc<SharedState>,
    inbox: Inbox,
}

impl TerminalSession {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn spawn_stream_inner(
        config: TerminalConfig,
        restore: Option<RestoreState>,
        waker: Waker,
        events: Option<mpsc::Sender<crate::stream::StreamEvent>>,
    ) -> Result<(Self, StreamHandle), String> {
        let (tx, rx) = mpsc::channel();
        let inbox = Inbox::channel(tx);

        let (init_snap, init_revealed, init_cursor) = bootstrap_initial(&config, restore.as_ref())?;
        let shared = Arc::new(SharedState::new(init_snap, SessionStatus::Connected, init_cursor, init_revealed));

        let worker_shared = shared.clone();
        std::thread::Builder::new()
            .name("terminal-stream".into())
            .spawn(move || run_stream_worker(config, restore, rx, events, worker_shared, waker))
            .map_err(|e| format!("failed to spawn terminal worker: {e}"))?;

        Ok((Self { shared, inbox: inbox.clone() }, StreamHandle { inbox }))
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn spawn_stream(
        config: TerminalConfig,
        restore: Option<RestoreState>,
        waker: Waker,
    ) -> Result<(Self, StreamHandle), String> {
        Self::spawn_stream_inner(config, restore, waker, None)
    }

    #[cfg(target_arch = "wasm32")]
    pub fn spawn_stream(
        config: TerminalConfig,
        restore: Option<RestoreState>,
        waker: Waker,
    ) -> Result<(Self, StreamHandle), String> {
        let (tx, rx) = mpsc::channel();
        let wait = Arc::new(SocketWait::new().map_err(|e| format!("failed to start terminal worker: {e}"))?);
        let inbox = Inbox::socket(tx, wait.clone());
        let blank = Arc::new(TerminalSnapshot::blank(config.cols.max(1), config.rows.max(1), &config.theme));
        let cursor = restore.as_ref().and_then(|r| r.cursor).unwrap_or(0);
        let shared = Arc::new(SharedState::new(blank, SessionStatus::Connected, cursor, false));
        crate::wasm::start_stream(config, restore, rx, wait, shared.clone(), waker);
        Ok((Self { shared, inbox: inbox.clone() }, StreamHandle { inbox }))
    }

    /// Attaches to an OpenCode session terminal (`persistent_pty.rs`): restores its screen from
    /// the server's snapshot, then streams it. An observer watches without taking control.
    pub fn spawn_persistent_pty(
        server: Server,
        pty_id: String,
        config: TerminalConfig,
        observer: bool,
        waker: Waker,
    ) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel();
        let wait = Arc::new(SocketWait::new().map_err(|e| format!("failed to start terminal PTY worker: {e}"))?);
        let inbox = Inbox::socket(tx, wait.clone());
        // The server's checkpoint paints the screen; until it comes, an empty one at its size.
        let blank = Arc::new(TerminalSnapshot::blank(config.cols.max(1), config.rows.max(1), &config.theme));
        let shared = Arc::new(SharedState::new(blank, SessionStatus::Connecting, 0, false));
        let worker_shared = shared.clone();
        #[cfg(not(target_arch = "wasm32"))]
        std::thread::Builder::new()
            .name("terminal-persistent-pty".into())
            .spawn(move || run_persistent_worker(server, pty_id, config, observer, rx, wait, worker_shared, waker))
            .map_err(|e| format!("failed to spawn terminal PTY worker: {e}"))?;
        // A page has no threads: a task of its event loop (`persistent_pty_web.rs`).
        #[cfg(target_arch = "wasm32")]
        crate::persistent_pty::web::start(server, pty_id, config, observer, rx, wait, worker_shared, waker);
        Ok(Self { shared, inbox })
    }

    /// The screen to draw. Reading it lets the worker publish the next one; a terminal drawn
    /// again after a while gets the screen as it is now.
    pub fn snapshot(&self) -> Arc<TerminalSnapshot> {
        let now = monotonic_ns();
        let last = self.shared.read_at.swap(now, Ordering::AcqRel);
        if self.shared.handoff.read(now) {
            // A page can't wait for its own task: it takes the next screen on a later read.
            if !cfg!(target_arch = "wasm32") && now.saturating_sub(last) >= SHOWN_AGAIN.as_nanos() as u64 {
                let (tx, rx) = mpsc::channel();
                if self.inbox.send(WorkerCmd::Show(tx)) {
                    rx.recv_timeout(SHOW_WAIT).ok();
                    // The fresh snapshot is this read's; if a newer change already marked `WANTED`
                    // while `Show` was publishing, wake the worker so the final screen never stalls.
                    if self.shared.handoff.consume_shown(monotonic_ns()) {
                        self.inbox.nudge();
                    }
                }
            } else {
                self.inbox.nudge();
            }
        }
        self.shared.snapshot.lock().clone()
    }

    /// The last screen published, for a view drawn out of sight: unlike [`Self::snapshot`] it
    /// doesn't count as read, so the worker publishes no new one for it.
    pub fn peek(&self) -> Arc<TerminalSnapshot> {
        self.shared.snapshot.lock().clone()
    }

    /// Changes with every new screen and status, without reading either.
    pub fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::Acquire)
    }

    pub fn status(&self) -> SessionStatus {
        self.shared.status.lock().clone()
    }

    /// Whether the session ended with a retryable transport failure (`Disconnected` or `Failed`).
    pub fn is_retryable_failure(&self) -> bool {
        self.shared.retryable_failure.load(Ordering::Acquire)
    }

    pub fn revealed(&self) -> bool {
        self.shared.revealed.load(Ordering::Acquire)
    }

    pub fn cursor_offset(&self) -> i64 {
        self.shared.cursor.load(Ordering::Acquire)
    }

    pub fn selected_text(&self) -> Option<String> {
        self.shared.selected_text.lock().clone()
    }

    pub fn drain_events(&self) -> Vec<VtEvent> {
        if !self.shared.events.has_events.load(Ordering::Acquire) { return Vec::new(); }
        std::mem::take(&mut *self.shared.events.lock())
    }

    fn next_mouse_move_seq(&self) -> u64 {
        self.shared.mouse_move_gen.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn flush_pending_mouse_move(&self) {
        if !self.shared.has_pending_mouse_move.load(Ordering::Acquire) { return; }
        let pending = {
            let mut slot = self.shared.pending_mouse_move.lock();
            let taken = slot.take().map(|(_, mouse)| mouse);
            if taken.is_some() {
                self.shared.has_pending_mouse_move.store(false, Ordering::Relaxed);
                let _ = self.next_mouse_move_seq();
            }
            taken
        };
        if let Some(pending) = pending {
            self.inbox.send(WorkerCmd::Mouse(pending));
        }
    }

    pub fn write_bytes(&self, bytes: impl Into<Vec<u8>>) {
        self.flush_pending_mouse_move();
        self.inbox.send(WorkerCmd::WriteRaw(bytes.into()));
    }

    pub fn send_key(&self, key: KeyInput) {
        self.flush_pending_mouse_move();
        self.inbox.send(WorkerCmd::Key(key));
    }

    pub fn send_mouse(&self, mouse: MouseInput) {
        if mouse.kind == MouseKind::Move {
            let (flushed, notify_seq) = {
                let mut slot = self.shared.pending_mouse_move.lock();
                let out = match *slot {
                    None => { let seq = self.next_mouse_move_seq(); *slot = Some((seq, mouse)); (None, Some(seq)) }
                    Some((seq, prev)) if prev.button == mouse.button => { *slot = Some((seq, mouse)); (None, None) }
                    Some((_, prev)) => { let seq = self.next_mouse_move_seq(); *slot = Some((seq, mouse)); (Some(prev), Some(seq)) }
                };
                self.shared.has_pending_mouse_move.store(true, Ordering::Release);
                out
            };
            if let Some(prev) = flushed {
                self.inbox.send(WorkerCmd::Mouse(prev));
            }
            if let Some(seq) = notify_seq {
                self.inbox.send(WorkerCmd::MouseMove(seq));
            }
        } else {
            self.flush_pending_mouse_move();
            self.inbox.send(WorkerCmd::Mouse(mouse));
        }
    }

    pub fn paste(&self, text: impl Into<String>) {
        self.flush_pending_mouse_move();
        self.inbox.send(WorkerCmd::Paste(text.into()));
    }

    pub fn scroll(&self, op: ScrollOp) {
        self.inbox.send(WorkerCmd::Scroll(op));
    }

    pub fn resize(&self, cols: u16, rows: u16, cell_w_px: u32, cell_h_px: u32) {
        self.flush_pending_mouse_move();
        self.inbox.send(WorkerCmd::Resize { cols, rows, cell_w_px, cell_h_px });
    }

    pub fn select(&self, op: SelectionOp) {
        self.inbox.send(WorkerCmd::Select(op));
    }

    /// The user pressed on the pane: a shared session terminal comes under this window's
    /// control at its size (Desktop's `interacted`).
    pub fn interact(&self) {
        self.flush_pending_mouse_move();
        self.inbox.send(WorkerCmd::Interact);
    }

    /// Ctrl+Break (`CTRL_BREAK_EVENT`) for the program in a Windows console: unlike Ctrl+C a
    /// program can't ignore it. Nothing for a terminal that isn't a Windows console.
    pub fn send_break(&self) {
        self.flush_pending_mouse_move();
        self.inbox.send(WorkerCmd::Break);
    }

    /// Finds `needle` in the screen and scrollback, `None` or "" to stop; the snapshot's `find`
    /// shows the matches.
    pub fn find(&self, needle: Option<String>) {
        self.inbox.send(WorkerCmd::Find(needle));
    }

    /// The next match toward older output (`older`) or newer, scrolled into view.
    pub fn find_step(&self, older: bool) {
        self.inbox.send(WorkerCmd::FindStep(older));
    }

    fn ask_worker<T>(&self, cmd: impl FnOnce(Sender<T>) -> WorkerCmd) -> Option<T> {
        // A page's worker runs on the thread that would wait for it (`persistent_pty_web.rs` /
        // `wasm/mod.rs`), so it cannot reply inline and `recv_timeout` panics on `wasm32`.
        if cfg!(target_arch = "wasm32") {
            return None;
        }
        let (tx, rx) = mpsc::channel();
        self.inbox.send(cmd(tx)).then_some(())?;
        rx.recv_timeout(SHOW_WAIT).ok()
    }

    /// The OSC 8 link of a viewport cell from the latest published snapshot (synchronous on both
    /// native and `wasm32`), falling back to the worker on native only when the table truncated.
    pub fn hyperlink_at(&self, col: u16, row: u16) -> Option<String> {
        let snap = self.peek();
        if let Some(uri) = snap.hyperlink_at(col, row) {
            return Some(uri.to_owned());
        }
        if snap.hyperlinks.as_ref().is_some_and(|h| h.truncated) {
            return self.ask_worker(|reply| WorkerCmd::LinkAt { col, row, reply }).flatten();
        }
        None
    }

    /// Clears the visible primary screen (keeping the active prompt row) and scrollback.
    pub fn clear_screen(&self) {
        self.inbox.send(WorkerCmd::ClearScreen);
    }

    /// The selection as HTML, its colours inline.
    pub fn selected_html(&self) -> Option<String> {
        self.ask_worker(WorkerCmd::SelectionHtml).flatten()
    }

    pub fn set_theme(&self, theme: TerminalTheme) {
        self.inbox.send(WorkerCmd::SetTheme(theme));
    }

    pub fn persist_handle(&self) -> SessionPersistHandle {
        SessionPersistHandle { inbox: self.inbox.clone() }
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.inbox.send(WorkerCmd::Shutdown);
    }
}

fn epoch() -> Instant {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// Nanoseconds since the first call in this process, never 0.
fn monotonic_ns() -> u64 {
    (epoch().elapsed().as_nanos() as u64).max(1)
}

fn instant_ns(at: Instant) -> u64 {
    (at.saturating_duration_since(epoch()).as_nanos() as u64).max(1)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn bootstrap_initial(
    config: &TerminalConfig,
    restore: Option<&RestoreState>,
) -> Result<(Arc<TerminalSnapshot>, bool, i64), String> {
    let mut core = build_core(config, restore)?;
    let snap = core.snapshot();
    let revealed = snap.screen_rows.iter().any(|r| !r.trimmed_text().is_empty());
    let cursor = restore.and_then(|r| r.cursor).unwrap_or(0);
    Ok((snap, revealed, cursor))
}

pub(crate) fn build_core(
    config: &TerminalConfig,
    restore: Option<&RestoreState>,
) -> Result<VtCore, String> {
    let non_empty = restore.filter(|r| !r.buffer.is_empty());
    let init_cols = non_empty.and_then(|r| r.cols).unwrap_or(config.cols).max(1);
    let init_rows = non_empty.and_then(|r| r.rows).unwrap_or(config.rows).max(1);
    let mut core = VtCore::new(init_cols, init_rows, config.scrollback_lines, config.theme.clone())?;
    core.resize(init_cols, init_rows, config.cell_w_px, config.cell_h_px);
    if let Some(res) = restore {
        if !res.buffer.is_empty() {
            core.feed(&res.buffer);
            let _ = core.take_pty_writes();
            let _ = core.take_events();
        }
        if (init_cols, init_rows) != (config.cols.max(1), config.rows.max(1)) {
            core.resize(config.cols, config.rows, config.cell_w_px, config.cell_h_px);
        }
        if let Some(y) = res.scroll_y {
            core.scroll(ScrollOp::Row(y));
        }
    }
    Ok(core)
}

/// A worker's screen and what it owes the UI.
pub(crate) struct Screen {
    pub(crate) core: VtCore,
    pub(crate) publish: Publish,
    pressure: PressureMode,
    last_publish: Option<Instant>,
    echo_until: Option<Instant>,
    compress: Compress,
    /// Whether the emulator's own title changes name the tab; a session terminal's come from
    /// the server (`title_changed`).
    titles: bool,
}

impl Screen {
    pub(crate) fn new(core: VtCore, titles: bool) -> Screen {
        let compress = Compress::new(core.compression_activity(), Instant::now());
        Screen {
            core,
            publish: Publish::Current,
            pressure: PressureMode::Normal,
            last_publish: None,
            echo_until: None,
            compress,
            titles,
        }
    }

    /// Arms the foreground echo window so output immediately following keyboard, mouse, paste, or
    /// interact input flushes with zero visual coalescing delay.
    pub(crate) fn note_user_input(&mut self, now: Instant) {
        self.echo_until = Some(now + FOREGROUND_ECHO_WINDOW);
    }

    /// Earliest deadline owned by the screen (frame hold or idle scrollback compression).
    pub(crate) fn deadline(&self) -> Option<Instant> {
        [self.publish.deadline(), self.compress.deadline()].into_iter().flatten().min()
    }

    /// Advances the idle scrollback compression and off-screen `row_cache` trimming machine.
    pub(crate) fn tick_idle(&mut self, shared: &SharedState) {
        compress::run(&mut self.compress, &mut self.core);
        self.core.sync_cache_bytes(shared);
    }

    /// Re-arms idle compression after a formatter/selection read that may decompress pages without
    /// advancing `libghostty-vt`'s activity token (`src/terminal/formatter.zig`).
    pub(crate) fn note_history_read(&mut self) {
        let (next, _) = self.compress.step(compress::Event::Decompressed { now: Instant::now() });
        self.compress = next;
    }

    /// Forwards emulator events the UI hears (`titles` decides the title's); true if any landed.
    fn flush_events(&mut self, shared: &SharedState) -> bool {
        let mut events = self.core.take_events();
        if !self.titles {
            events.retain(|e| !matches!(e, VtEvent::TitleChanged(_)));
        }
        let has_events = !events.is_empty();
        if has_events {
            shared.events.lock().extend(events);
        }
        has_events
    }

    /// Steps the publish machine and carries out its action. Events the UI needs whatever it
    /// draws (bell, title, folder) reach it even when no snapshot goes.
    pub(crate) fn step(&mut self, event: publish::Event, shared: &SharedState, waker: &Waker) {
        let now = Instant::now();
        let now_ns = instant_ns(now);
        let echo_active = self.echo_until.is_some_and(|until| now < until);
        let pace_window = if echo_active {
            Duration::ZERO
        } else {
            self.pressure.pace_window(shared.handoff.lag_ema_us())
        };
        let read_ns = shared.handoff.last_read_ns();
        let since_read = if read_ns == 0 {
            Duration::MAX
        } else {
            Duration::from_nanos(now_ns.saturating_sub(read_ns))
        };
        let since_publish = self
            .last_publish
            .map_or(Duration::MAX, |at| now.saturating_duration_since(at));
        let since_anchor = since_read.min(since_publish);
        let event = match event {
            publish::Event::Changed { held, urgency: Urgency::Replaceable } if echo_active => {
                publish::Event::Changed { held, urgency: Urgency::Immediate }
            }
            publish::Event::Woke { held, immediate } => {
                publish::Event::Woke { held, immediate: immediate || echo_active }
            }
            other => other,
        };
        let (next, action) = self
            .publish
            .step(event, now, pace_window, since_anchor, &shared.handoff);
        self.publish = next;
        let has_events = self.flush_events(shared);
        match action {
            publish::Action::Publish => self.extract(shared, waker, now, now_ns),
            publish::Action::Nothing if has_events => waker(),
            publish::Action::Nothing => {}
        }
    }

    fn extract(&mut self, shared: &SharedState, waker: &Waker, now: Instant, now_ns: u64) {
        self.core.clear_render_hold();
        let snap = self.core.snapshot();
        if !shared.revealed.load(Ordering::Acquire) && snap.screen_rows.iter().any(|r| !r.trimmed_text().is_empty()) {
            shared.revealed.store(true, Ordering::Release);
        }
        self.core.sync_cache_bytes(shared);
        *shared.snapshot.lock() = snap;
        self.last_publish = Some(now);
        shared.handoff.note_published(now_ns);
        shared.generation.fetch_add(1, Ordering::Release);
        waker();
    }

    /// Publishes the final screen of a worker that is ending, read or not.
    pub(crate) fn last(&mut self, shared: &SharedState, waker: &Waker) {
        let now = Instant::now();
        self.flush_events(shared);
        shared.handoff.published();
        self.publish = Publish::Current;
        self.extract(shared, waker, now, instant_ns(now));
    }

    /// Feeds a program's output, stepping the publish machine at the end of each synchronized
    /// frame (`?2026l`) inside it: a batch that ends mid-way through the next frame would
    /// otherwise leave the screen held, and a program drawing back to back showed nothing until
    /// the hold timed out (1 s stalls redrawing a full screen at 60 Hz).
    pub(crate) fn feed(&mut self, mut bytes: &[u8], shared: &SharedState, waker: &Waker) {
        const END: &[u8] = b"\x1b[?2026l";
        while let Some(at) = memchr::memmem::find(bytes, END) {
            let (frame, rest) = bytes.split_at(at + END.len());
            self.core.feed(frame);
            if !self.core.render_held() {
                self.changed_output(shared, waker);
            }
            bytes = rest;
        }
        self.core.feed(bytes);
    }

    /// The screen changed interactively (scroll, selection, resize, find, theme, checkpoint):
    /// publish immediately without visual coalescing.
    pub(crate) fn changed(&mut self, shared: &SharedState, waker: &Waker) {
        let held = self.core.render_held();
        self.step(
            publish::Event::Changed { held, urgency: Urgency::Immediate },
            shared,
            waker,
        );
    }

    /// Replaceable streaming output changed the screen: publishes immediately when unpressured or
    /// within the foreground echo window, or coalesces visually under measured CPU pressure.
    pub(crate) fn changed_output(&mut self, shared: &SharedState, waker: &Waker) {
        let held = self.core.render_held();
        self.step(
            publish::Event::Changed { held, urgency: Urgency::Replaceable },
            shared,
            waker,
        );
    }

    /// The worker woke without new output.
    pub(crate) fn woke(&mut self, shared: &SharedState, waker: &Waker) {
        let held = self.core.render_held();
        self.step(publish::Event::Woke { held, immediate: false }, shared, waker);
    }

    /// Publishes now for a reader that waits (`WorkerCmd::Show`), unless the program holds its frame.
    pub(crate) fn show(&mut self, shared: &SharedState, waker: &Waker, reply: Sender<()>) {
        if matches!(self.publish, Publish::Behind { .. } | Publish::Coalescing { .. }) {
            let held = self.core.render_held();
            self.step(publish::Event::Show { held }, shared, waker);
        }
        reply.send(()).ok();
    }
}
