//! The plugin-facing side of a stream: the events its surface produces, and the spawner that
//! hands the receiver back. [`StreamHandle`](crate::pty::StreamHandle) and the worker live in
//! [`crate::pty`].

use std::sync::mpsc;

use rune_core::Waker;

use crate::pty::{RestoreState, StreamHandle, TerminalConfig, TerminalSession};

/// An event a stream's surface produced for whoever listens to it.
///
/// The handle carries commands into the worker; this is the return path: the bytes the surface
/// encoded as a PTY would receive them, and the grid's resizes.
#[derive(Clone, Debug)]
pub enum StreamEvent {
    /// Terminal input (keys, paste, mouse) the surface encoded, as a PTY would receive it.
    Input(Vec<u8>),
    /// The surface's grid resized.
    Resized { cols: u16, rows: u16 },
}

/// Like [`TerminalSession::spawn_stream`], but also returns the receiver of the stream's surface
/// events: the input its surface encoded and the grid resizes it made. Dropping the receiver
/// drops the events.
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_stream_with_events(
    config: TerminalConfig,
    restore: Option<RestoreState>,
    waker: Waker,
) -> Result<(TerminalSession, StreamHandle, mpsc::Receiver<StreamEvent>), String> {
    let (event_tx, event_rx) = mpsc::channel();
    let (session, handle) =
        TerminalSession::spawn_stream_inner(config, restore, waker, Some(event_tx))?;
    Ok((session, handle, event_rx))
}
