//! Terminal session worker command dispatch and headless stream worker loop.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
use std::sync::atomic::Ordering;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use rune_core::Waker;
use rune_core::time::Instant;

use crate::pty::{MAX_PERSIST_SCROLLBACK, PersistedTerminal, Screen, SessionStatus, SharedState, WorkerCmd};
#[cfg(not(target_arch = "wasm32"))]
use crate::stream::StreamEvent;
#[cfg(not(target_arch = "wasm32"))]
use crate::pty::{COALESCE_BUDGET, COALESCE_MAX_BYTES, RestoreState, TerminalConfig, build_core};

/// Kind of screen change accumulated during one worker turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DirtyKind {
    #[default]
    None,
    /// Streaming PTY output eligible for bounded visual coalescing under measured CPU pressure.
    Output,
    /// Interactive UI or structural change that must publish immediately.
    Immediate,
}

impl DirtyKind {
    #[inline]
    pub(crate) fn mark_output(&mut self) {
        if *self == Self::None {
            *self = Self::Output;
        }
    }

    #[inline]
    pub(crate) fn mark_immediate(&mut self) {
        *self = Self::Immediate;
    }
}

/// Applies a command that changes the emulator; `false` ends the worker. Encoded input goes to
/// `out_bytes`; `dirty` records whether the screen changed interactively or via output.
pub(crate) fn apply_worker_cmd(
    cmd: WorkerCmd,
    screen: &mut Screen,
    shared: &SharedState,
    out_bytes: &mut Vec<u8>,
    dirty: &mut DirtyKind,
) -> bool {
    match cmd {
        WorkerCmd::WriteRaw(data) => {
            screen.note_user_input(Instant::now());
            out_bytes.extend_from_slice(&data);
            return true;
        }
        WorkerCmd::Key(key) => {
            let encoded = screen.core.encode_key(&key);
            if !encoded.is_empty() {
                screen.note_user_input(Instant::now());
                out_bytes.extend_from_slice(&encoded);
            }
            return true;
        }
        WorkerCmd::Mouse(mouse) => {
            let encoded = screen.core.encode_mouse(mouse);
            if !encoded.is_empty() {
                screen.note_user_input(Instant::now());
                out_bytes.extend_from_slice(&encoded);
            }
            return true;
        }
        WorkerCmd::MouseMove(seq) => {
            if let Some(mouse) = shared.take_pending_mouse_move(seq) {
                let encoded = screen.core.encode_mouse(mouse);
                if !encoded.is_empty() {
                    screen.note_user_input(Instant::now());
                    out_bytes.extend_from_slice(&encoded);
                }
            }
            return true;
        }
        WorkerCmd::Paste(text) => {
            screen.note_user_input(Instant::now());
            out_bytes.extend_from_slice(&screen.core.encode_paste(&text));
            return true;
        }
        WorkerCmd::Persist(reply) => {
            let snap = shared.snapshot.lock().clone();
            let buffer = screen.core.serialize_vt_capped(MAX_PERSIST_SCROLLBACK);
            screen.note_history_read();
            reply
                .send(PersistedTerminal {
                    buffer,
                    cols: snap.cols,
                    rows: snap.rows,
                    scroll_y: snap.scrollbar.offset,
                    cursor: shared.cursor.load(Ordering::Acquire),
                })
                .ok();
            return true;
        }
        WorkerCmd::LinkAt { col, row, reply } => {
            reply.send(screen.core.hyperlink_at(col, row)).ok();
            return true;
        }
        WorkerCmd::SelectionHtml(reply) => {
            let html = screen.core.selected_html();
            screen.note_history_read();
            reply.send(html).ok();
            return true;
        }
        WorkerCmd::Interact | WorkerCmd::Break => {
            screen.note_user_input(Instant::now());
            return true;
        }
        WorkerCmd::Nudge | WorkerCmd::Show(_) => return true,
        WorkerCmd::Shutdown => return false,
        WorkerCmd::Scroll(op) => screen.core.scroll(op),
        WorkerCmd::Resize { cols, rows, cell_w_px, cell_h_px } => {
            screen.core.resize(cols, rows, cell_w_px, cell_h_px);
        }
        WorkerCmd::Select(op) => {
            screen.core.select(op);
            *shared.selected_text.lock() = screen.core.selected_text();
            screen.note_history_read();
        }
        WorkerCmd::SetTheme(theme) => {
            screen.core.set_theme(theme);
            out_bytes.extend_from_slice(&screen.core.take_pty_writes());
        }
        WorkerCmd::Output(chunk) => {
            shared.cursor.fetch_add(chunk.len() as i64, Ordering::AcqRel);
            screen.core.feed(&chunk);
            out_bytes.extend_from_slice(&screen.core.take_pty_writes());
            dirty.mark_output();
            return true;
        }
        WorkerCmd::Exit(code) => shared.set_status(SessionStatus::Exited { code }),
        WorkerCmd::Find(needle) => screen.core.find(needle.as_deref()),
        WorkerCmd::FindStep(older) => screen.core.find_step(older),
        WorkerCmd::ClearScreen => {
            screen.core.clear_screen();
            *shared.selected_text.lock() = screen.core.selected_text();
        }
    }
    dirty.mark_immediate();
    true
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn run_stream_worker(
    config: TerminalConfig,
    restore: Option<RestoreState>,
    rx: Receiver<WorkerCmd>,
    events: Option<Sender<StreamEvent>>,
    shared: Arc<SharedState>,
    waker: Waker,
) {
    let Ok(core) = build_core(&config, restore.as_ref()) else { return };
    let mut screen = Screen::new(core, true);
    let mut more = false;
    let mut pending_next: Option<WorkerCmd> = None;
    let mut sink = Vec::new();

    loop {
        // Asleep until a command, output, frame hold, or idle scrollback compression step.
        let first = if let Some(cmd) = pending_next.take() {
            Some(cmd)
        } else {
            let wait = more
                .then_some(Duration::ZERO)
                .or_else(|| screen.deadline().map(|at| at.saturating_duration_since(Instant::now())));
            match wait.map(|d| rx.recv_timeout(d)) {
                Some(Ok(cmd)) => Some(cmd),
                Some(Err(RecvTimeoutError::Timeout)) => None,
                Some(Err(RecvTimeoutError::Disconnected)) => return,
                None => match rx.recv() {
                    Ok(cmd) => Some(cmd),
                    Err(_) => return,
                },
            }
        };

        let (mut dirty, mut show, burst, mut fed, mut next) = (DirtyKind::None, None, Instant::now(), 0usize, first);
        more = false;
        sink.clear();
        while let Some(cmd) = next.take() {
            match cmd {
                WorkerCmd::Show(reply) => show = Some(reply),
                WorkerCmd::Resize { mut cols, mut rows, mut cell_w_px, mut cell_h_px } => {
                    while let Ok(queued) = rx.try_recv() {
                        match queued {
                            WorkerCmd::Resize { cols: c, rows: r, cell_w_px: cw, cell_h_px: ch } => {
                                (cols, rows, cell_w_px, cell_h_px) = (c, r, cw, ch);
                            }
                            other => { pending_next = Some(other); break; }
                        }
                    }
                    screen.core.resize(cols, rows, cell_w_px, cell_h_px);
                    if let Some(tx) = &events {
                        tx.send(StreamEvent::Resized { cols, rows }).ok();
                    }
                    dirty.mark_immediate();
                }
                WorkerCmd::Output(mut chunk) => {
                    fed += chunk.len();
                    while fed < COALESCE_MAX_BYTES && burst.elapsed() < COALESCE_BUDGET {
                        match rx.try_recv() {
                            Ok(WorkerCmd::Output(more_bytes))
                                if fed + more_bytes.len() <= COALESCE_MAX_BYTES =>
                            {
                                fed += more_bytes.len();
                                chunk.extend_from_slice(&more_bytes);
                            }
                            Ok(other) => { pending_next = Some(other); break; }
                            Err(_) => break,
                        }
                    }
                    shared.cursor.fetch_add(chunk.len() as i64, Ordering::AcqRel);
                    screen.feed(&chunk, &shared, &waker);
                    drop(screen.core.take_pty_writes());
                    dirty.mark_output();
                }
                WorkerCmd::Exit(code) => {
                    // The stream's end reaches whoever listens through the events channel; the
                    // worker itself keeps running until its tab is removed.
                    if let Some(tx) = &events {
                        tx.send(StreamEvent::Exited { code }).ok();
                    }
                    if !apply_worker_cmd(WorkerCmd::Exit(code), &mut screen, &shared, &mut sink, &mut dirty) {
                        return;
                    }
                }
                cmd => {
                    if !apply_worker_cmd(cmd, &mut screen, &shared, &mut sink, &mut dirty) {
                        return;
                    }
                }
            }
            if fed >= COALESCE_MAX_BYTES || burst.elapsed() >= COALESCE_BUDGET {
                more = true;
                break;
            }
            next = if let Some(cmd) = pending_next.take() {
                Some(cmd)
            } else {
                match rx.try_recv() {
                    Ok(cmd) => Some(cmd),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => return,
                }
            };
        }
        // The turn's encoded input goes to the event receiver instead of being dropped.
        if !sink.is_empty() && let Some(tx) = &events {
            tx.send(StreamEvent::Input(std::mem::take(&mut sink))).ok();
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
    }
}
