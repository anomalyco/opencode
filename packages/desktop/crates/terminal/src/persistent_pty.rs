//! One attachment to an OpenCode session terminal (a persistent PTY), as Desktop's terminal pane
//! makes it: the HTTP snapshot's checkpoint restores the screen, the socket replays what came
//! after, then input and size frames go out at the pane's size. The server owns the grid: the
//! emulator only takes the canonical size it announces (`attached`, `resized`), and it answers
//! terminal queries itself, so the emulator's replies are dropped. An attachment never
//! reconnects; a failure stays on screen until the pane mounts a new one.
//!
//! The attachment and the pane's size are explicit machines (`connection.rs`:
//! `connection-machine.ts`, `pane-machine.ts`), and so is what the UI is owed (`publish.rs`);
//! this worker feeds them and carries out what they return. It sleeps on the socket and its
//! commands together (`inbox.rs`): an idle terminal's thread never runs.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::io::ErrorKind;
#[cfg(not(target_arch = "wasm32"))]
use std::net::TcpStream;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;
use rune_core::time::Instant;

use opencode_kit::client::Server;
use opencode_kit::persistent_pty::PersistentPtySnapshot;
#[cfg(not(target_arch = "wasm32"))]
use opencode_kit::persistent_pty::attachment_id;
use rune_core::Waker;
use rune_core::machine::Effects;
use serde_json::Value;
#[cfg(not(target_arch = "wasm32"))]
use tungstenite::Message;
#[cfg(not(target_arch = "wasm32"))]
use tungstenite::WebSocket;
#[cfg(not(target_arch = "wasm32"))]
use tungstenite::stream::MaybeTlsStream;

use crate::connection::{Connection, Effect, Event, Failure, Size, Sizing};
use crate::VtCore;
#[cfg(not(target_arch = "wasm32"))]
use crate::inbox::{SocketWait, WatchedSocket};
use crate::pty::{
    COALESCE_BUDGET, COALESCE_MAX_BYTES, DirtyKind, Screen, SessionStatus, SharedState,
    TerminalConfig, WorkerCmd, apply_worker_cmd, build_core,
};
use crate::types::{MouseInput, MouseKind, VtEvent};

#[cfg(not(target_arch = "wasm32"))]
pub(crate) type Socket = WebSocket<MaybeTlsStream<TcpStream>>;

// A page's attachment: its own WebSocket, on a task of the page's event loop.
#[cfg(target_arch = "wasm32")]
#[path = "persistent_pty_web.rs"]
pub(crate) mod web;

/// Desktop opens its terminals with a blinking bar (`cursorStyle: "bar"`); a program's own
/// DECSCUSR in the checkpoint or stream still wins.
const DEFAULT_CURSOR: &[u8] = b"\x1b[5 q";

/// Minimum spacing between outbound mouse motion reports (~60 Hz) so high-rate pointer streams
/// cannot flood the PTY or TUI event loop while still flushing the resting cell on timer wake.
const MOUSE_MOVE_INTERVAL: Duration = Duration::from_millis(16);

/// Ctrl+Break as win32-input-mode records (`CSI Vk;Sc;Uc;Kd;Cs;Rc _`): Ctrl down, `VK_CANCEL` on the
/// Pause key's scan code (extended) down and up, Ctrl up. A Windows pseudoconsole takes them and
/// raises `CTRL_BREAK_EVENT`; there is no VT sequence for it.
const CTRL_BREAK: &[u8] = b"\x1b[17;29;0;1;8;1_\x1b[3;70;0;1;264;1_\x1b[3;70;0;0;264;1_\x1b[17;29;0;0;0;1_";

/// Why an attachment stopped, as the pane words it (`terminal.tsx` `failureText`).
pub const DISCONNECTED: &str = "Terminal disconnected";
pub const CONNECTION_FAILED: &str = "Terminal connection failed";
pub const OUTDATED: &str = "This server is too old for terminals; update OpenCode on it";

/// Caps on unencoded input held until `replay_complete` when `head == 0` skips the checkpoint.
const MAX_DEFERRED_INPUT_BYTES: usize = 64 * 1024;
const MAX_DEFERRED_INPUT_ITEMS: usize = 256;

/// Bounded FIFO queue of unencoded input held until replay restores terminal modes (`?2004`).
#[derive(Default)]
struct DeferredInput {
    items: VecDeque<WorkerCmd>,
    bytes: usize,
}

impl DeferredInput {
    fn push(&mut self, cmd: WorkerCmd) {
        let (len, allow_empty) = match &cmd {
            WorkerCmd::WriteRaw(data) => (data.len(), false),
            WorkerCmd::Paste(text) => (text.len(), false),
            WorkerCmd::Key(key) => (key.text.as_ref().map_or(0, String::len), true),
            _ => return,
        };
        if (len == 0 && !allow_empty)
            || self.items.len() >= MAX_DEFERRED_INPUT_ITEMS
            || self.bytes.saturating_add(len) > MAX_DEFERRED_INPUT_BYTES
        {
            return;
        }
        self.bytes += len;
        self.items.push_back(cmd);
    }
}

/// The emulator's grid: the server's canonical size, at the pane's cell size.
struct Grid {
    cell_px: (u32, u32),
    size: Size,
}

impl Grid {
    fn resize(&mut self, core: &mut VtCore, size: Size) {
        self.size = size;
        core.resize(size.0, size.1, self.cell_px.0, self.cell_px.1);
    }
}

/// How a step of the worker ended.
enum Flow {
    /// Sleep up to this duration for socket, command, or deadline wake.
    Wait(Option<std::time::Duration>),
    /// The worker ends with this status (`None`: a shutdown, nothing to say).
    End(Option<(SessionStatus, bool)>),
}

#[allow(clippy::too_many_arguments)]
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn run_persistent_worker(
    server: Server,
    pty_id: String,
    config: TerminalConfig,
    observer: bool,
    cmd_rx: Receiver<WorkerCmd>,
    wait: Arc<SocketWait>,
    shared: Arc<SharedState>,
    waker: Waker,
) {
    let id = attachment_id();
    let (snapshot, url) = match opencode_kit::async_task::block_on_fast(fetch(&server, &pty_id, &id, observer)) {
        Ok(start) => start,
        Err(status) => return finish(&shared, &waker, status),
    };
    let Some(mut worker) = Worker::new(&config, &snapshot, &shared, &waker, &id) else { return };
    let ws = match connect(&url) {
        Ok(socket) => socket,
        // Setting the socket up failed (`socket.errored`).
        Err(_) => return worker.errored(),
    };
    // A keystroke is a few bytes: send it now, not after the last one's ACK (Nagle).
    tcp(&ws).set_nodelay(true).ok();
    let Ok(mut ws) = wait.watch(ws) else {
        return finish(&shared, &waker, failed(Failure::Failed));
    };
    finish(&shared, &waker, (SessionStatus::Connected, false));
    let end = loop {
        // Asleep in the kernel until the socket has data (or room, while a frame waits to go
        // out), a command or a read of the snapshot wakes it, or a deadline passes.
        match worker.step(&cmd_rx, &mut ws) {
            // A coalescing burst or elapsed deadline needs an immediate next step; skip the
            // kernel `poller.modify`/`poller.wait(0)` round-trip when not actually sleeping.
            Flow::Wait(Some(d)) if d.is_zero() => {}
            Flow::Wait(timeout) => ws.wait(worker.unflushed, timeout),
            Flow::End(status) => break status,
        }
    };
    match end {
        Some(status) => {
            drop(ws);
            finish(&shared, &waker, status);
        }
        None => ws.close_blocking(),
    }
}

/// Total deadline covering resolved TCP dial attempts and the TLS/WebSocket handshake.
#[cfg(not(target_arch = "wasm32"))]
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Floor per candidate address when splitting the shared dial deadline across multiple DNS records.
#[cfg(not(target_arch = "wasm32"))]
const MIN_ADDR_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Interleaves IPv4 and IPv6 candidates while preserving the OS's preferred first address family
/// so a blackholed family cannot exhaust the dial budget before the other family is attempted.
#[cfg(not(target_arch = "wasm32"))]
fn interleave_addrs(addrs: Vec<std::net::SocketAddr>) -> Vec<std::net::SocketAddr> {
    let first_v4 = addrs.first().is_some_and(std::net::SocketAddr::is_ipv4);
    let (primary, secondary): (Vec<_>, Vec<_>) = addrs.into_iter().partition(|a| a.is_ipv4() == first_v4);
    let (mut a, mut b) = (primary.into_iter(), secondary.into_iter());
    let mut out = Vec::with_capacity(a.len() + b.len());
    loop {
        match (a.next(), b.next()) {
            (Some(x), Some(y)) => {
                out.push(x);
                out.push(y);
            }
            (Some(x), None) => out.push(x),
            (None, Some(y)) => out.push(y),
            (None, None) => break,
        }
    }
    out
}

/// Opens the attachment's WebSocket as `tungstenite::connect` does, a `wss://` server's
/// certificate checked as the operating system checks it (`net_trust`); a `ws://` one builds no
/// TLS configuration. Bounds dual-stack TCP dial and the TLS/WebSocket handshake under one shared
/// [`CONNECT_TIMEOUT`] deadline, then clears socket timeouts before switching to non-blocking mode
/// for [`SocketWait::watch`].
#[cfg(not(target_arch = "wasm32"))]
fn connect(url: &str) -> tungstenite::Result<Socket> {
    use std::net::ToSocketAddrs as _;
    use tungstenite::client::IntoClientRequest as _;
    let request = url.into_client_request()?;
    let uri = request.uri();
    let host = uri.host().ok_or(tungstenite::Error::Url(tungstenite::error::UrlError::NoHostName))?;
    let host = host.trim_start_matches('[').trim_end_matches(']').to_owned();
    let tls = uri.scheme_str() == Some("wss");
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let addrs = interleave_addrs((host.as_str(), port).to_socket_addrs()?.collect());
    if addrs.is_empty() {
        return Err(tungstenite::Error::Io(std::io::Error::new(
            ErrorKind::AddrNotAvailable,
            "no resolved socket address for terminal host",
        )));
    }
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let total = addrs.len();
    let mut last_err = None;
    let mut dialed = None;
    for (idx, addr) in addrs.into_iter().enumerate() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            last_err = Some(std::io::Error::new(ErrorKind::TimedOut, "terminal connect timed out"));
            break;
        }
        let remaining_addrs = (total - idx) as u32;
        let slice = remaining.checked_div(remaining_addrs).unwrap_or(remaining);
        let attempt_timeout = slice.max(MIN_ADDR_TIMEOUT).min(remaining);
        match TcpStream::connect_timeout(&addr, attempt_timeout) {
            Ok(stream) => {
                dialed = Some(stream);
                break;
            }
            Err(err) => last_err = Some(err),
        }
    }
    let tcp_stream = match dialed {
        Some(stream) => stream,
        None => {
            return Err(tungstenite::Error::Io(last_err.unwrap_or_else(|| {
                std::io::Error::new(ErrorKind::TimedOut, "terminal connect timed out")
            })));
        }
    };
    let handshake_remaining = deadline.saturating_duration_since(Instant::now());
    if handshake_remaining.is_zero() {
        return Err(tungstenite::Error::Io(std::io::Error::new(ErrorKind::TimedOut, "terminal handshake timed out")));
    }
    tcp_stream.set_read_timeout(Some(handshake_remaining))?;
    tcp_stream.set_write_timeout(Some(handshake_remaining))?;
    let socket = match tungstenite::client_tls_with_config(request, tcp_stream, None, tls.then(net_trust::rustls_client_config).flatten().map(tungstenite::Connector::Rustls)) {
        Ok((socket, _)) => socket,
        Err(tungstenite::HandshakeError::Failure(e)) => return Err(e),
        Err(tungstenite::HandshakeError::Interrupted(_)) => return Err(tungstenite::Error::Io(ErrorKind::WouldBlock.into())),
    };
    let raw = tcp(&socket);
    raw.set_read_timeout(None)?;
    raw.set_write_timeout(None)?;
    Ok(socket)
}

/// The server's snapshot of the terminal and the address to attach at (a one-use ticket in it),
/// or how the attachment ends before it starts.
async fn fetch(server: &Server, pty_id: &str, id: &str, observer: bool) -> Result<(PersistentPtySnapshot, String), (SessionStatus, bool)> {
    let snapshot = server.terminal_snapshot(pty_id).await.map_err(|e| gone(&e))?;
    let from = if replays_all(&snapshot) { 0 } else { snapshot.info.tail };
    let url = server.terminal_connect_url(pty_id, from, id, observer).await.map_err(|e| gone(&e))?;
    Ok((snapshot, url))
}

/// Whether the server still has every byte the terminal wrote (`head` 0), so the attachment
/// replays it all instead of starting from the checkpoint. The checkpoint is the server's
/// emulator, whose 2 MiB holds about 1,700 lines of scrollback; its raw output buffer's 2 MiB
/// holds far more, so a terminal reopened after a restart gets back its whole scrollback (up
/// to this window's own cap) until the server first drops output.
fn replays_all(snapshot: &PersistentPtySnapshot) -> bool {
    snapshot.info.head == 0
}

#[cfg(not(target_arch = "wasm32"))]
type WsBytes = tungstenite::Bytes;
#[cfg(target_arch = "wasm32")]
type WsBytes = Vec<u8>;

#[cfg(not(target_arch = "wasm32"))]
type WsText = tungstenite::Utf8Bytes;
#[cfg(target_arch = "wasm32")]
type WsText = String;

/// WebSocket frame delivered to [`Worker::step`].
/// Native targets carry `tungstenite`'s zero-copy buffers; `wasm32` uses plain `Vec<u8>` /
/// `String` so `tungstenite` stays out of the browser bundle.
enum WsMsg {
    Binary(WsBytes),
    Text(WsText),
    /// Peer close frame with its optional WebSocket status code (`4404` when the PTY exited).
    Close(Option<u16>),
    /// Control or raw frame ignored by the worker loop (`Ping`/`Pong`/`Frame` natively).
    #[cfg(not(target_arch = "wasm32"))]
    Ignored,
}

/// Non-blocking outcome of a [`Link`] operation.
enum WsError {
    WouldBlock,
    #[cfg(not(target_arch = "wasm32"))]
    Interrupted,
    Closed,
}

/// The socket a worker reads and writes: tungstenite's natively, the page's in a browser
/// (`persistent_pty_web.rs`). A read with nothing waiting returns `Err(WsError::WouldBlock)`.
trait Link {
    fn read(&mut self) -> Result<WsMsg, WsError>;
    fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), WsError>;
    fn flush(&mut self) -> Result<(), WsError>;
}

#[cfg(not(target_arch = "wasm32"))]
fn map_ws_err(err: tungstenite::Error) -> WsError {
    match err {
        tungstenite::Error::Io(e) if e.kind() == ErrorKind::WouldBlock => WsError::WouldBlock,
        tungstenite::Error::Io(e) if e.kind() == ErrorKind::Interrupted => WsError::Interrupted,
        _ => WsError::Closed,
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Link for WatchedSocket<'_> {
    fn read(&mut self) -> Result<WsMsg, WsError> {
        match WatchedSocket::read(self) {
            Ok(Message::Binary(bytes)) => Ok(WsMsg::Binary(bytes)),
            Ok(Message::Text(text)) => Ok(WsMsg::Text(text)),
            Ok(Message::Close(frame)) => Ok(WsMsg::Close(frame.map(|f| u16::from(f.code)))),
            Ok(_) => Ok(WsMsg::Ignored),
            Err(err) => Err(map_ws_err(err)),
        }
    }
    fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), WsError> {
        WatchedSocket::send(self, Message::Binary(bytes.into())).map_err(map_ws_err)
    }
    fn flush(&mut self) -> Result<(), WsError> {
        WatchedSocket::flush(self).map_err(map_ws_err)
    }
}

struct Worker<'a> {
    conn: Connection,
    sizing: Sizing,
    grid: Grid,
    screen: Screen,
    shared: &'a SharedState,
    waker: &'a Waker,
    id: &'a str,
    /// The terminal is a Windows pseudoconsole: Ctrl+Break can reach it.
    console: bool,
    /// A frame (input, a pong) is queued in the socket: wait for room to send it.
    unflushed: bool,
    /// Latest pointer move held until [`Self::next_move_at`] elapses or a non-move command arrives.
    paced_move: Option<MouseInput>,
    /// Earliest instant the next mouse motion report may be encoded and sent.
    next_move_at: Option<Instant>,
    /// Unencoded input held until `replay_complete` when `head == 0` skips the checkpoint.
    deferred: Option<DeferredInput>,
}

impl<'a> Worker<'a> {
    /// Restores the emulator with the snapshot's checkpoint (unless the whole output replays) at
    /// the server's size, published and ready to attach a socket; `None` when the emulator can't start.
    fn new(config: &TerminalConfig, snapshot: &PersistentPtySnapshot, shared: &'a SharedState, waker: &'a Waker, id: &'a str) -> Option<Self> {
        let core = build_core(config, None).ok()?;
        let mut screen = Screen::new(core, false);
        let mut grid = Grid { cell_px: (config.cell_w_px.max(1), config.cell_h_px.max(1)), size: (config.cols.max(1), config.rows.max(1)) };
        grid.resize(&mut screen.core, snapshot.info.size);
        screen.core.feed(DEFAULT_CURSOR);
        let replays = replays_all(snapshot);
        if !replays {
            screen.core.feed(&snapshot.checkpoint);
        }
        let _ = screen.core.take_pty_writes();
        screen.changed(shared, waker);
        #[cfg(target_arch = "wasm32")]
        if screen.core.failed_error().is_some() { return None; }
        Some(Self {
            conn: Connection::new(),
            sizing: Sizing::Unmeasured,
            grid,
            screen,
            shared,
            waker,
            id,
            // A terminal on a Windows server is a pseudoconsole (opencode-pty asks for win32 input).
            console: opencode_kit::path::windows(&snapshot.info.cwd),
            unflushed: false,
            paced_move: None,
            next_move_at: None,
            deferred: replays.then(DeferredInput::default),
        })
    }

    /// The socket couldn't be set up (`socket.errored`): the connection says how that ends.
    #[cfg(not(target_arch = "wasm32"))]
    fn errored(&mut self) {
        self.deferred = None;
        for effect in self.conn.step(Event::SocketErrored) {
            if let Effect::Fail(failure) = effect {
                return finish(self.shared, self.waker, failed(failure));
            }
        }
    }

    fn encode_mouse_into(&mut self, mouse: MouseInput, now: Instant, input_buf: &mut Vec<u8>) -> bool {
        let encoded = self.screen.core.encode_mouse(mouse);
        if encoded.is_empty() {
            return false;
        }
        self.screen.note_user_input(now);
        input_buf.extend_from_slice(&encoded);
        true
    }

    fn flush_paced_move(&mut self, now: Instant, input_buf: &mut Vec<u8>) {
        if let Some(mouse) = self.paced_move.take()
            && self.encode_mouse_into(mouse, now, input_buf)
        {
            self.next_move_at = Some(now + MOUSE_MOVE_INTERVAL);
        }
    }

    fn handle_mouse_move(&mut self, mouse: MouseInput, now: Instant, input_buf: &mut Vec<u8>) {
        if self.next_move_at.is_none_or(|due| now >= due) {
            if let Some(prev) = self.paced_move.take()
                && prev.button != mouse.button
            {
                let _ = self.encode_mouse_into(prev, now, input_buf);
            }
            if self.encode_mouse_into(mouse, now, input_buf) {
                self.next_move_at = Some(now + MOUSE_MOVE_INTERVAL);
            }
        } else {
            if let Some(prev) = self.paced_move
                && prev.button != mouse.button
            {
                self.paced_move = None;
                let _ = self.encode_mouse_into(prev, now, input_buf);
            }
            self.paced_move = Some(mouse);
        }
    }

    /// Takes every command, then the socket's output up to the coalescing budget.
    fn step(&mut self, cmd_rx: &Receiver<WorkerCmd>, ws: &mut impl Link) -> Flow {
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

    /// Carries out the connection's effects; returns how a failure ends the worker.
    fn carry_out(&mut self, effects: Effects<Effect>, ws: &mut impl Link) -> Option<Flow> {
        for effect in effects {
            match effect {
                Effect::Resize { size, checkpoint, reset } => {
                    let core = &mut self.screen.core;
                    self.grid.resize(core, size);
                    if reset {
                        core.feed(b"\x1bc");
                        core.feed(DEFAULT_CURSOR);
                        core.reset_mouse();
                    }
                    if let Some(checkpoint) = checkpoint {
                        core.feed(&checkpoint);
                    }
                    let _ = core.take_pty_writes();
                }
                Effect::Send { size, input } => match ws.send_binary(frame(size, input.as_deref())) {
                    Ok(()) => {}
                    // Queued in the socket; it goes out once there's room.
                    Err(WsError::WouldBlock) => self.unflushed = true,
                    Err(_) => {
                        self.deferred = None;
                        self.screen.last(self.shared, self.waker);
                        return Some(Flow::End(Some(failed(Failure::Disconnected))));
                    }
                },
                Effect::Fail(failure) => {
                    self.deferred = None;
                    self.screen.last(self.shared, self.waker);
                    return Some(Flow::End(Some(failed(failure))));
                }
            }
        }
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn tcp(ws: &Socket) -> &TcpStream {
    match ws.get_ref() {
        MaybeTlsStream::Plain(tcp) => tcp,
        MaybeTlsStream::Rustls(tls) => tls.get_ref(),
        _ => unreachable!("tungstenite connects plain or rustls streams"),
    }
}

/// A socket message as the connection's event, or `None` for one it doesn't take.
fn message(msg: &Value, id: &str) -> Option<Event> {
    Some(match msg["type"].as_str()? {
        "attached" => Event::Attached {
            controller: msg["role"].as_str() == Some("controller"),
            protocol: msg["inputProtocol"].as_u64(),
            size: size_of(&msg["info"]["size"]),
        },
        "resized" => Event::Resized {
            size: size_of(msg)?,
            checkpoint: msg["checkpoint"].as_str().and_then(opencode_kit::model::base64_decode),
        },
        "replay_complete" => Event::ReplayComplete,
        "controller_changed" => Event::ControllerChanged { ours: msg["attachmentID"].as_str() == Some(id) },
        "exited" => Event::Exited { code: msg["exitCode"].as_u64().and_then(|c| u32::try_from(c).ok()) },
        _ => return None,
    })
}

fn failed(failure: Failure) -> (SessionStatus, bool) {
    let msg = match failure {
        Failure::Disconnected => DISCONNECTED,
        Failure::Failed => CONNECTION_FAILED,
        Failure::Outdated => OUTDATED,
    };
    (SessionStatus::Failed(msg.into()), failure.is_retryable())
}

/// A frame for the server: the pane's size alone takes control; with `data`, it types.
fn frame(size: Size, data: Option<&[u8]>) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + data.map_or(0, <[u8]>::len));
    out.push(u8::from(data.is_some()));
    out.extend_from_slice(&size.0.to_be_bytes());
    out.extend_from_slice(&size.1.to_be_bytes());
    if let Some(d) = data {
        out.extend_from_slice(d);
    }
    out
}

fn size_of(v: &Value) -> Option<Size> {
    let dim = |k: &str| v[k].as_u64().and_then(|n| u16::try_from(n).ok()).filter(|&n| n > 0);
    Some((dim("cols")?, dim("rows")?))
}

fn gone(err: &opencode_kit::wire_error::WireError) -> (SessionStatus, bool) {
    if err.status() == Some(404) {
        (SessionStatus::Exited { code: None }, false)
    } else {
        failed(Failure::Failed)
    }
}

fn finish(shared: &SharedState, waker: &Waker, (status, retryable): (SessionStatus, bool)) {
    shared.set_status_with_retryable(status, retryable);
    waker();
}
