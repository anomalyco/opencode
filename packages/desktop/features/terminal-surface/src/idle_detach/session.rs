//! Detached-session demand state machine ([`DetachedDemand`]) and local attachment wrapper
//! ([`TabSession`]) for server-backed [`crate::TabBackend::PersistentPty`] tabs.

use std::cell::{OnceCell, RefCell};
use std::sync::Arc;

use terminal::{
    KeyInput, MouseInput, ScrollOp, SelectionOp, SessionPersistHandle, SessionStatus,
    TerminalSession, TerminalSnapshot, TerminalTheme, VtEvent,
};

/// Cap on bytes buffered for a detached tab waiting for immediate re-attach (64 KiB).
const MAX_DETACHED_INPUT_BYTES: usize = 64 * 1024;
/// Cap on queued key inputs buffered for a detached tab waiting for immediate re-attach.
const MAX_DETACHED_KEYS: usize = 256;

/// One ordered input entry buffered while a detached server-backed PTY re-attaches.
#[derive(Clone, Debug)]
pub enum DetachedInput {
    Bytes(Vec<u8>),
    Key(KeyInput),
    Paste(String),
}

/// Explicit re-attach demand state for a [`DetachedSession`].
#[derive(Clone, Debug, Default)]
pub enum DetachedDemand {
    #[default]
    Idle,
    /// Immediate re-attach requested (e.g., narrow tab pick or key/write/paste to a detached tab);
    /// `input` holds bounded raw bytes, [`KeyInput`]s, and pastes to replay in order once the
    /// replacement `TerminalSession` spawns so non-text keys and pastes encode through its live
    /// `VtCore`.
    Pending {
        input: Vec<DetachedInput>,
        bytes: usize,
        keys: usize,
    },
}

#[derive(Debug)]
pub enum DemandEvent<'a> {
    Request,
    QueueBytes(&'a [u8]),
    QueueKey(KeyInput),
    QueuePaste(String),
    Take,
}

impl DetachedDemand {
    pub fn is_pending(&self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    pub fn queued_bytes(&self) -> usize {
        match self {
            Self::Idle => 0,
            Self::Pending { input, .. } => input
                .capacity()
                .saturating_mul(std::mem::size_of::<DetachedInput>())
                .saturating_add(
                    input
                        .iter()
                        .map(|item| match item {
                            DetachedInput::Bytes(b) => b.capacity(),
                            DetachedInput::Key(k) => k.text.as_ref().map_or(0, String::capacity),
                            DetachedInput::Paste(s) => s.capacity(),
                        })
                        .fold(0usize, usize::saturating_add),
                ),
        }
    }

    pub fn step(&mut self, event: DemandEvent<'_>) -> Vec<DetachedInput> {
        match (std::mem::take(self), event) {
            (Self::Idle, DemandEvent::Request) => {
                *self = Self::Pending { input: Vec::new(), bytes: 0, keys: 0 };
                Vec::new()
            }
            (pending @ Self::Pending { .. }, DemandEvent::Request) => {
                *self = pending;
                Vec::new()
            }
            (Self::Idle, DemandEvent::QueueBytes(slice)) => {
                let take = slice.len().min(MAX_DETACHED_INPUT_BYTES);
                let input = if take > 0 { vec![DetachedInput::Bytes(slice[..take].to_vec())] } else { Vec::new() };
                *self = Self::Pending { input, bytes: take, keys: 0 };
                Vec::new()
            }
            (Self::Pending { mut input, mut bytes, keys }, DemandEvent::QueueBytes(slice)) => {
                let room = MAX_DETACHED_INPUT_BYTES.saturating_sub(bytes);
                let take = slice.len().min(room);
                if take > 0 {
                    match input.last_mut() {
                        Some(DetachedInput::Bytes(buf)) => buf.extend_from_slice(&slice[..take]),
                        _ => input.push(DetachedInput::Bytes(slice[..take].to_vec())),
                    }
                    bytes = bytes.saturating_add(take);
                }
                *self = Self::Pending { input, bytes, keys };
                Vec::new()
            }
            (Self::Idle, DemandEvent::QueueKey(key)) => {
                let key_bytes = key.text.as_ref().map_or(0, String::len);
                let (input, bytes, keys) = if key_bytes <= MAX_DETACHED_INPUT_BYTES {
                    (vec![DetachedInput::Key(key)], key_bytes, 1)
                } else {
                    (Vec::new(), 0, 0)
                };
                *self = Self::Pending { input, bytes, keys };
                Vec::new()
            }
            (Self::Pending { mut input, mut bytes, mut keys }, DemandEvent::QueueKey(key)) => {
                let key_bytes = key.text.as_ref().map_or(0, String::len);
                if keys < MAX_DETACHED_KEYS && bytes.saturating_add(key_bytes) <= MAX_DETACHED_INPUT_BYTES {
                    input.push(DetachedInput::Key(key));
                    bytes = bytes.saturating_add(key_bytes);
                    keys += 1;
                }
                *self = Self::Pending { input, bytes, keys };
                Vec::new()
            }
            (Self::Idle, DemandEvent::QueuePaste(text)) => {
                let len = text.len();
                let (input, bytes, keys) = if len > 0 && len <= MAX_DETACHED_INPUT_BYTES {
                    (vec![DetachedInput::Paste(text)], len, 1)
                } else {
                    (Vec::new(), 0, 0)
                };
                *self = Self::Pending { input, bytes, keys };
                Vec::new()
            }
            (Self::Pending { mut input, mut bytes, mut keys }, DemandEvent::QueuePaste(text)) => {
                let len = text.len();
                if len > 0 && keys < MAX_DETACHED_KEYS && bytes.saturating_add(len) <= MAX_DETACHED_INPUT_BYTES {
                    input.push(DetachedInput::Paste(text));
                    bytes = bytes.saturating_add(len);
                    keys += 1;
                }
                *self = Self::Pending { input, bytes, keys };
                Vec::new()
            }
            (Self::Pending { input, .. }, DemandEvent::Take) => {
                *self = Self::Idle;
                input
            }
            (Self::Idle, DemandEvent::Take) => {
                *self = Self::Idle;
                Vec::new()
            }
        }
    }
}

/// Saved geometry and lightweight counters for a detached server-backed
/// [`crate::TabBackend::PersistentPty`] tab: holds zero worker threads, zero Ghostty VT pages,
/// and zero `TerminalSnapshot` row allocations while hidden.
#[derive(Clone, Debug)]
pub struct DetachedSession {
    pub cols: u16,
    pub rows: u16,
    pub generation: u64,
    pub cursor_offset: i64,
    pub theme: TerminalTheme,
    /// Failure reason when re-attach (`spawn_persistent_pty`) failed; displayed while `Mount::Failed`.
    pub failure: Option<String>,
    demand: RefCell<DetachedDemand>,
    blank: OnceCell<Arc<TerminalSnapshot>>,
}

impl DetachedSession {
    fn blank_snapshot(&self) -> Arc<TerminalSnapshot> {
        Arc::clone(
            self.blank
                .get_or_init(|| Arc::new(TerminalSnapshot::blank(self.cols.max(1), self.rows.max(1), &self.theme))),
        )
    }
}

/// Explicit local attachment storage for a [`crate::TerminalTab`].
pub enum TabSession {
    /// Live local `TerminalSession` + worker thread + Ghostty `VtCore` + `TerminalSnapshot`.
    Attached(TerminalSession),
    /// Detached server-backed persistent PTY: local worker thread and VT emulator dropped;
    /// re-attaching restores the screen and scrollback from the server.
    Detached(DetachedSession),
}

impl TabSession {
    pub fn attached(session: TerminalSession) -> Self {
        Self::Attached(session)
    }

    pub fn is_attached(&self) -> bool {
        matches!(self, Self::Attached(_))
    }

    /// Releases the local `TerminalSession` (shutting down its worker thread and dropping its
    /// Ghostty `VtCore` + `TerminalSnapshot`), preserving its last grid size and theme.
    pub fn detach(&mut self, theme: TerminalTheme) -> bool {
        let Self::Attached(session) = self else {
            return false;
        };
        let snap = session.peek();
        let meta = DetachedSession {
            cols: snap.cols.max(1),
            rows: snap.rows.max(1),
            generation: session.generation().wrapping_add(1),
            cursor_offset: session.cursor_offset(),
            theme,
            failure: None,
            demand: RefCell::new(DetachedDemand::Idle),
            blank: OnceCell::new(),
        };
        *self = Self::Detached(meta);
        true
    }

    /// Replaces the slot with a freshly spawned `TerminalSession` and replays any queued input.
    pub fn reattach(&mut self, session: TerminalSession) {
        let queued = match self {
            Self::Detached(d) => d.demand.borrow_mut().step(DemandEvent::Take),
            Self::Attached(_) => Vec::new(),
        };
        for item in queued {
            match item {
                DetachedInput::Bytes(bytes) => session.write_bytes(bytes),
                DetachedInput::Key(key) => session.send_key(key),
                DetachedInput::Paste(text) => session.paste(text),
            }
        }
        *self = Self::Attached(session);
    }

    /// Requests immediate re-attach on the next mount sync (e.g., narrow tab switch).
    pub fn request_reattach(&self) {
        if let Self::Detached(d) = self {
            drop(d.demand.borrow_mut().step(DemandEvent::Request));
        }
    }

    /// Whether a detached tab has pending input or explicit re-attach demand.
    pub fn wants_reattach(&self) -> bool {
        matches!(self, Self::Detached(d) if d.demand.borrow().is_pending())
    }

    /// Records a re-attach spawn error and clears pending demand so failed mounts never spin.
    pub fn set_failure(&mut self, err: String) {
        if let Self::Detached(d) = self {
            d.failure = Some(err);
            d.generation = d.generation.wrapping_add(1);
            drop(d.demand.borrow_mut().step(DemandEvent::Take));
        }
    }

    /// Clears a previously recorded re-attach error when a failed detached tab leaves view.
    pub fn clear_failure(&mut self) {
        if let Self::Detached(d) = self {
            d.failure = None;
        }
    }

    /// Last known `(cols, rows)` for re-attaching a tab at its previous grid size.
    pub fn grid_size(&self) -> (u16, u16) {
        match self {
            Self::Attached(s) => {
                let snap = s.peek();
                (snap.cols.max(1), snap.rows.max(1))
            }
            Self::Detached(d) => (d.cols.max(1), d.rows.max(1)),
        }
    }

    /// Saved `(cols, rows)` only when detached (`None` while attached), avoiding a snapshot lock
    /// on live tabs during save-queue collection.
    pub(crate) fn detached_grid_size(&self) -> Option<(u16, u16)> {
        match self {
            Self::Attached(_) => None,
            Self::Detached(d) => Some((d.cols.max(1), d.rows.max(1))),
        }
    }

    /// Zero-allocation check for an active viewport selection.
    pub fn has_selection(&self) -> bool {
        match self {
            Self::Attached(s) => s.peek().screen_rows.iter().any(|r| r.bg_spans.iter().any(|sp| sp.selected)),
            Self::Detached(_) => false,
        }
    }

    pub fn snapshot(&self) -> Arc<TerminalSnapshot> {
        match self {
            Self::Attached(s) => s.snapshot(),
            Self::Detached(d) => d.blank_snapshot(),
        }
    }

    pub fn peek(&self) -> Arc<TerminalSnapshot> {
        match self {
            Self::Attached(s) => s.peek(),
            Self::Detached(d) => d.blank_snapshot(),
        }
    }

    pub fn generation(&self) -> u64 {
        match self {
            Self::Attached(s) => s.generation(),
            Self::Detached(d) => d.generation,
        }
    }

    pub fn status(&self) -> SessionStatus {
        match self {
            Self::Attached(s) => s.status(),
            Self::Detached(d) => match &d.failure {
                Some(err) => SessionStatus::Failed(err.clone()),
                None => SessionStatus::Connecting,
            },
        }
    }

    /// Whether an attached session ended with a retryable transport failure.
    pub fn is_retryable_failure(&self) -> bool {
        match self {
            Self::Attached(s) => s.is_retryable_failure(),
            Self::Detached(_) => false,
        }
    }

    pub fn revealed(&self) -> bool {
        match self {
            Self::Attached(s) => s.revealed(),
            Self::Detached(_) => false,
        }
    }

    pub fn cursor_offset(&self) -> i64 {
        match self {
            Self::Attached(s) => s.cursor_offset(),
            Self::Detached(d) => d.cursor_offset,
        }
    }

    pub fn selected_text(&self) -> Option<String> {
        match self {
            Self::Attached(s) => s.selected_text(),
            Self::Detached(_) => None,
        }
    }

    pub fn drain_events(&self) -> Vec<VtEvent> {
        match self {
            Self::Attached(s) => s.drain_events(),
            Self::Detached(_) => Vec::new(),
        }
    }

    pub fn write_bytes(&self, bytes: impl Into<Vec<u8>>) {
        match self {
            Self::Attached(s) => s.write_bytes(bytes),
            Self::Detached(d) => {
                let bytes = bytes.into();
                if !bytes.is_empty() {
                    drop(d.demand.borrow_mut().step(DemandEvent::QueueBytes(&bytes)));
                }
            }
        }
    }

    pub fn send_key(&self, key: KeyInput) {
        match self {
            Self::Attached(s) => s.send_key(key),
            Self::Detached(d) => {
                drop(d.demand.borrow_mut().step(DemandEvent::QueueKey(key)));
            }
        }
    }

    pub fn send_mouse(&self, mouse: MouseInput) {
        if let Self::Attached(s) = self {
            s.send_mouse(mouse);
        }
    }

    pub fn paste(&self, text: impl Into<String>) {
        match self {
            Self::Attached(s) => s.paste(text),
            Self::Detached(d) => {
                let text = text.into();
                if !text.is_empty() {
                    drop(d.demand.borrow_mut().step(DemandEvent::QueuePaste(text)));
                }
            }
        }
    }

    pub fn scroll(&self, op: ScrollOp) {
        if let Self::Attached(s) = self {
            s.scroll(op);
        }
    }

    pub fn resize(&self, cols: u16, rows: u16, cell_w_px: u32, cell_h_px: u32) {
        if let Self::Attached(s) = self {
            s.resize(cols, rows, cell_w_px, cell_h_px);
        }
    }

    pub fn select(&self, op: SelectionOp) {
        if let Self::Attached(s) = self {
            s.select(op);
        }
    }

    pub fn interact(&self) {
        if let Self::Attached(s) = self {
            s.interact();
        }
    }

    pub fn send_break(&self) {
        if let Self::Attached(s) = self {
            s.send_break();
        }
    }

    pub fn find(&self, needle: Option<String>) {
        if let Self::Attached(s) = self {
            s.find(needle);
        }
    }

    pub fn find_step(&self, older: bool) {
        if let Self::Attached(s) = self {
            s.find_step(older);
        }
    }

    pub fn hyperlink_at(&self, col: u16, row: u16) -> Option<String> {
        match self {
            Self::Attached(s) => s.hyperlink_at(col, row),
            Self::Detached(_) => None,
        }
    }

    pub fn clear_scrollback(&self) {
        if let Self::Attached(s) = self {
            s.clear_scrollback();
        }
    }

    pub fn selected_html(&self) -> Option<String> {
        match self {
            Self::Attached(s) => s.selected_html(),
            Self::Detached(_) => None,
        }
    }

    pub fn set_theme(&mut self, theme: TerminalTheme) {
        match self {
            Self::Attached(s) => s.set_theme(theme),
            Self::Detached(d) => {
                d.theme = theme;
                d.blank.take();
            }
        }
    }

    pub fn persist_handle(&self) -> Option<SessionPersistHandle> {
        match self {
            Self::Attached(s) => Some(s.persist_handle()),
            Self::Detached(_) => None,
        }
    }

    pub fn estimated_bytes(&self) -> usize {
        match self {
            Self::Attached(s) => s.estimated_bytes(),
            Self::Detached(d) => d
                .failure
                .as_ref()
                .map_or(0, String::capacity)
                .saturating_add(d.demand.borrow().queued_bytes())
                .saturating_add(d.blank.get().map_or(0, |s| s.estimated_bytes())),
        }
    }
}
