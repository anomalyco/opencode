//! The plugin-facing side of a stream: the events its surface produces, and the spawner that
//! hands the receiver back. [`StreamHandle`](crate::pty::StreamHandle) and the worker live in
//! [`crate::pty`].

use std::sync::mpsc;

use rune_core::Waker;

use crate::pty::{RestoreState, StreamHandle, TerminalConfig, TerminalSession};

/// An event a stream produced for whoever listens to it.
///
/// The handle carries commands into the worker; this is the return path: the bytes the surface
/// encoded as a PTY would receive them, the grid's resizes, the stream's end, and the title its
/// plugin set.
#[derive(Clone, Debug)]
pub enum StreamEvent {
    /// Terminal input (keys, paste, mouse) the surface encoded, as a PTY would receive it.
    Input(Vec<u8>),
    /// The surface's grid resized.
    Resized { cols: u16, rows: u16 },
    /// The stream ended: the code it was told to exit with, if any.
    Exited { code: Option<u32> },
    /// The stream's title changed.
    TitleChanged { title: String },
}

/// Like [`TerminalSession::spawn_stream`], but also returns the receiver of the stream's events
/// and the sender its caller can enqueue on (the desktop enqueues the `TitleChanged` a
/// `SetTitle` produced). Dropping the receiver drops the events.
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_stream_with_events(
    config: TerminalConfig,
    restore: Option<RestoreState>,
    waker: Waker,
) -> Result<(TerminalSession, StreamHandle, mpsc::Receiver<StreamEvent>, mpsc::Sender<StreamEvent>), String> {
    let (event_tx, event_rx) = mpsc::channel();
    let (session, handle) =
        TerminalSession::spawn_stream_inner(config, restore, waker, Some(event_tx.clone()))?;
    Ok((session, handle, event_rx, event_tx))
}
