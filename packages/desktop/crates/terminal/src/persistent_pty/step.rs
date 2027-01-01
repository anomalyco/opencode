//! One poll step of [`super::Worker`], draining pending commands and bounded socket output.

#![forbid(unsafe_code)]

use std::sync::mpsc::{Receiver, TryRecvError};

use rune_core::time::Instant;
use serde_json::Value;

use super::{CTRL_BREAK, Flow, Link, Worker, WsError, WsMsg, failed, message};
use crate::connection::{Connection, Event, Failure};
use crate::pty::{
    COALESCE_BUDGET, COALESCE_MAX_BYTES, DirtyKind, SessionStatus, WorkerCmd, apply_worker_cmd,
};
use crate::types::{MouseKind, VtEvent};

impl Worker<'_> {
    /// Takes every command, then the socket's output up to the coalescing budget.
    #[inline(never)]
    pub(super) fn step(&mut self, cmd_rx: &Receiver<WorkerCmd>, ws: &mut dyn Link) -> Flow {
        let mut dirty = DirtyKind::None;
        let mut events = Vec::new();
        let mut input_buf = Vec::new();
        let mut show = Vec::new();
        let now = Instant::now();
        let mut pending: Option<WorkerCmd> = None;
        let flush_input = |buf: &mut Vec<u8>, events: &mut Vec<Event>| {
            if !buf.is_empty() {
                events.push(Event::Input(std::mem::take(buf)));
            }
        };
        loop {
            let next_cmd = match pending.take() {
                Some(cmd) => Ok(cmd),
                None => cmd_rx.try_recv(),
            };
            match next_cmd {
                Ok(WorkerCmd::Shutdown) | Err(TryRecvError::Disconnected) => return Flow::End(None),
                Ok(WorkerCmd::MouseMove(seq)) => {
                    if let Some(mouse) = self.shared.take_pending_mouse_move(seq) && self.deferred.is_none() {
                        self.handle_mouse_move(mouse, now, &mut input_buf);
                    }
                }
                Ok(WorkerCmd::Mouse(mouse)) if mouse.kind == MouseKind::Move && self.deferred.is_none() => {
                    self.handle_mouse_move(mouse, now, &mut input_buf);
                }
                Ok(cmd) => {
                    self.flush_paced_move(now, &mut input_buf);
                    match cmd {
                        WorkerCmd::Resize { cols, rows, mut cell_w_px, mut cell_h_px } => {
                            flush_input(&mut input_buf, &mut events);
                            events.extend(self.sizing.sampled((cols.max(1), rows.max(1)), now).map(Event::SizeChanged));
                            let mut drained = false;
                            loop {
                                match cmd_rx.try_recv() {
                                    Ok(WorkerCmd::Shutdown) | Err(TryRecvError::Disconnected) => {
                                        return Flow::End(None);
                                    }
                                    Ok(WorkerCmd::Resize { cols: c, rows: r, cell_w_px: cw, cell_h_px: ch }) => {
                                        cell_w_px = cw;
                                        cell_h_px = ch;
                                        events.extend(self.sizing.sampled((c.max(1), r.max(1)), now).map(Event::SizeChanged));
                                    }
                                    Ok(other) => {
                                        pending = Some(other);
                                        break;
                                    }
                                    Err(TryRecvError::Empty) => {
                                        drained = true;
                                        break;
                                    }
                                }
                            }
                            let next_cell_px = (cell_w_px.max(1), cell_h_px.max(1));
                            if next_cell_px != self.grid.cell_px {
                                self.grid.cell_px = next_cell_px;
                                let size = self.grid.size;
                                self.grid.resize(&mut self.screen.core, size);
                                dirty.mark_immediate();
                            }
                            if drained {
                                break;
                            }
                        }
                        WorkerCmd::SetTheme(theme) => {
                            self.screen.core.set_theme(theme);
                            let _ = self.screen.core.take_pty_writes();
                            dirty.mark_immediate();
                        }
                        WorkerCmd::Interact => {
                            flush_input(&mut input_buf, &mut events);
                            self.screen.note_user_input(now);
                            events.push(Event::Interacted);
                        }
                        WorkerCmd::Break if self.console => if let Some(d) = &mut self.deferred {
                            d.push(WorkerCmd::WriteRaw(CTRL_BREAK.to_vec()));
                        } else {
                            self.screen.note_user_input(now);
                            input_buf.extend_from_slice(CTRL_BREAK);
                        },
                        WorkerCmd::Mouse(_) if self.deferred.is_some() => {}
                        cmd @ (WorkerCmd::WriteRaw(_) | WorkerCmd::Key(_) | WorkerCmd::Paste(_)) if self.deferred.is_some() => {
                            if let Some(d) = &mut self.deferred { d.push(cmd); }
                        }
                        WorkerCmd::Show(reply) => show.push(reply),
                        other => {
                            if !apply_worker_cmd(other, &mut self.screen, self.shared, &mut input_buf, &mut dirty) {
                                return Flow::End(None);
                            }
                        }
                    }
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        if self.paced_move.is_some() && self.next_move_at.is_none_or(|due| now >= due) {
            self.flush_paced_move(now, &mut input_buf);
        }
        flush_input(&mut input_buf, &mut events);
        events.extend(self.sizing.due(now).map(Event::SizeChanged));
        for event in events {
            let effects = self.conn.step(event);
            if let Some(flow) = self.carry_out(effects, ws) {
                return flow;
            }
        }

        let burst = Instant::now();
        let mut fed = 0usize;
        let mut more = false;
        loop {
            if fed >= COALESCE_MAX_BYTES || burst.elapsed() >= COALESCE_BUDGET {
                more = true;
                break;
            }
            let event = match ws.read() {
                Ok(WsMsg::Binary(bytes)) if self.conn.accepts_output() => {
                    fed += bytes.len();
                    self.screen.feed(&bytes, self.shared, self.waker);
                    let _ = self.screen.core.take_pty_writes();
                    dirty.mark_output();
                    continue;
                }
                Ok(WsMsg::Binary(_)) => continue,
                Ok(WsMsg::Text(text)) => {
                    let Ok(msg) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                    if msg["type"].as_str() == Some("title_changed") {
                        let title = msg["title"].as_str().unwrap_or_default().to_owned();
                        self.shared.events.lock().push(VtEvent::TitleChanged(title));
                        dirty.mark_immediate();
                        continue;
                    }
                    // The title the shell set before this attached (a fresh cmd names itself at
                    // once) comes only with the attach: Desktop reads it from the list it loads
                    // after every create (`machine.ts` `create.succeeded` → `refresh`).
                    if msg["type"].as_str() == Some("attached")
                        && let Some(title) = msg["info"]["title"].as_str().filter(|t| !t.is_empty())
                    {
                        self.shared.events.lock().push(VtEvent::TitleChanged(title.to_owned()));
                    }
                    let Some(event) = message(&msg, self.id) else { continue };
                    event
                }
                // The server closes with 4404 when the terminal is gone: it exited.
                Ok(WsMsg::Close(Some(4404))) => Event::Exited { code: None },
                Ok(WsMsg::Close(_)) => Event::SocketClosed,
                #[cfg(not(target_arch = "wasm32"))]
                Ok(WsMsg::Ignored) => continue,
                Err(WsError::WouldBlock) => break,
                #[cfg(not(target_arch = "wasm32"))]
                Err(WsError::Interrupted) => continue,
                // A dropped connection (the server went away) is a close, as Chromium reports it:
                // Desktop says "Terminal disconnected".
                Err(WsError::Closed) => Event::SocketClosed,
            };
            if matches!(event, Event::ReplayComplete)
                && matches!(self.conn, Connection::Replaying { .. })
                && let Some(deferred) = self.deferred.take()
            {
                let mut encoded = Vec::new();
                for cmd in deferred.items {
                    let _ = apply_worker_cmd(cmd, &mut self.screen, self.shared, &mut encoded, &mut dirty);
                }
                if !encoded.is_empty() {
                    let effects = self.conn.step(Event::Input(encoded));
                    if let Some(flow) = self.carry_out(effects, ws) { return flow; }
                }
            }
            let ended = matches!(event, Event::Exited { .. } | Event::SocketClosed);
            let effects = self.conn.step(event);
            dirty.mark_immediate();
            if let Some(flow) = self.carry_out(effects, ws) {
                return flow;
            }
            if let (true, Connection::Exited { code }) = (ended, &self.conn) {
                self.deferred = None;
                let code = *code;
                self.screen.last(self.shared, self.waker);
                #[cfg(target_arch = "wasm32")]
                if let Some(err) = self.screen.core.failed_error() { return Flow::End(Some((SessionStatus::Failed(err.into()), false))); }
                return Flow::End(Some((SessionStatus::Exited { code }, false)));
            }
        }

        if self.unflushed {
            self.unflushed = match ws.flush() {
                Ok(()) => false,
                Err(WsError::WouldBlock) => true,
                Err(_) => {
                    self.deferred = None;
                    return Flow::End(Some(failed(Failure::Disconnected)));
                }
            };
        }

        match dirty {
            DirtyKind::Immediate => self.screen.changed(self.shared, self.waker),
            DirtyKind::Output => self.screen.changed_output(self.shared, self.waker),
            DirtyKind::None => self.screen.woke(self.shared, self.waker),
        }
        for reply in show {
            self.screen.show(self.shared, self.waker, reply);
        }
        let timeout = if more {
            Some(std::time::Duration::ZERO)
        } else {
            self.screen.tick_idle(self.shared);
            [
                self.screen.deadline(),
                self.sizing.deadline(),
                self.paced_move.as_ref().and(self.next_move_at),
            ]
            .into_iter()
            .flatten()
            .min()
            .map(|at| at.saturating_duration_since(Instant::now()))
        };
        #[cfg(target_arch = "wasm32")]
        if let Some(err) = self.screen.core.failed_error() { return Flow::End(Some((SessionStatus::Failed(err.into()), false))); }
        Flow::Wait(timeout)
    }
}
