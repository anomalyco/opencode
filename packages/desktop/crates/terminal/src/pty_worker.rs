//! Terminal session worker command dispatch and headless stream worker loop.

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::time::Duration;

use rune_core::Waker;
use rune_core::time::Instant;

use crate::pty::{
    COALESCE_BUDGET, COALESCE_MAX_BYTES, MAX_PERSIST_SCROLLBACK, PersistedTerminal, RestoreState, Screen,
    SessionStatus, SharedState, TerminalConfig, WorkerCmd, build_core,
};

/// Applies a command that changes the emulator; `false` ends the worker. Encoded input goes to
/// `out_bytes`; `dirty` says the screen changed.
pub(crate) fn apply_worker_cmd(
    cmd: WorkerCmd,
    screen: &mut Screen,
    shared: &SharedState,
    out_bytes: &mut Vec<u8>,
    dirty: &mut bool,
) -> bool {
    let core = &mut screen.core;
    match cmd {
        WorkerCmd::WriteRaw(data) => { out_bytes.extend_from_slice(&data); return true; }
        WorkerCmd::Key(key) => { out_bytes.extend_from_slice(&core.encode_key(&key)); return true; }
        WorkerCmd::Mouse(mouse) => { out_bytes.extend_from_slice(&core.encode_mouse(mouse)); return true; }
        WorkerCmd::Paste(text) => { out_bytes.extend_from_slice(&core.encode_paste(&text)); return true; }
        WorkerCmd::Persist(reply) => {
            let snap = shared.snapshot.lock().clone();
            let buffer = core.serialize_vt_capped(MAX_PERSIST_SCROLLBACK);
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
        WorkerCmd::LinkAt { col, row, reply } => { reply.send(core.hyperlink_at(col, row)).ok(); return true; }
        WorkerCmd::SelectionHtml(reply) => {
            let html = core.selected_html();
            screen.note_history_read();
            reply.send(html).ok();
            return true;
        }
        WorkerCmd::Interact | WorkerCmd::Break | WorkerCmd::Nudge | WorkerCmd::Show(_) => return true,
        WorkerCmd::Shutdown => return false,
        WorkerCmd::Scroll(op) => core.scroll(op),
        WorkerCmd::Resize { cols, rows, cell_w_px, cell_h_px } => core.resize(cols, rows, cell_w_px, cell_h_px),
        WorkerCmd::Select(op) => {
            core.select(op);
            *shared.selected_text.lock() = core.selected_text();
            screen.note_history_read();
        }
        WorkerCmd::SetTheme(theme) => { core.set_theme(theme); out_bytes.extend_from_slice(&core.take_pty_writes()); }
        WorkerCmd::Output(chunk) => {
            shared.cursor.fetch_add(chunk.len() as i64, Ordering::AcqRel);
            core.feed(&chunk);
            out_bytes.extend_from_slice(&core.take_pty_writes());
        }
        WorkerCmd::Exit(code) => shared.set_status(SessionStatus::Exited { code }),
        WorkerCmd::Find(needle) => core.find(needle.as_deref()),
        WorkerCmd::FindStep(older) => core.find_step(older),
        WorkerCmd::ClearScrollback => { core.feed(b"\x1b[3J"); core.trim_row_cache(); }
    }
    *dirty = true;
    true
}

pub(crate) fn run_stream_worker(
    config: TerminalConfig,
    restore: Option<RestoreState>,
    rx: Receiver<WorkerCmd>,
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

        let (mut dirty, mut show, burst, mut fed, mut next) = (false, None, Instant::now(), 0usize, first);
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
                    dirty = true;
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
                    dirty = true;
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
        if dirty {
            screen.changed(&shared, &waker);
        } else {
            screen.woke(&shared, &waker);
        }
        if let Some(reply) = show {
            screen.show(&shared, &waker, reply);
        }
        if !more {
            screen.tick_idle(&shared);
        }
    }
}
