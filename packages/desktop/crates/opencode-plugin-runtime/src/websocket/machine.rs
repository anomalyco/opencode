//! Explicit WebSocket lifecycle state machine and the JS payloads it produces.

use rune_psychoscript::bridge::{HostCtx, Val};

use crate::js::record;

/// Explicit lifecycle phase of a plugin WebSocket connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WsPhase {
    Connecting,
    Open,
    Closing,
    Closed,
}

impl WsPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Open => "open",
            Self::Closing => "closing",
            Self::Closed => "closed",
        }
    }
}

/// Inputs driving [`step`].
#[derive(Debug)]
pub enum WsEvent {
    Connected,
    MessageText(String),
    MessageBinary(Vec<u8>),
    CloseRequested { code: u16, reason: String },
    PeerClosed { code: u16, reason: String },
    Failed(String),
    Abort,
}

/// Effects emitted by [`step`] for the caller to execute.
#[derive(Debug)]
pub enum WsEffect {
    EmitOpened,
    EmitMessage { text: Option<String>, bytes: Option<Vec<u8>>, binary: bool },
    EmitError(String),
    EmitClosed { code: u16, reason: String },
    SendClose { code: u16, reason: String },
}

/// Pure transition function for a WebSocket connection's explicit state machine.
pub fn step(phase: &mut WsPhase, event: WsEvent) -> Vec<WsEffect> {
    match (*phase, event) {
        (WsPhase::Connecting | WsPhase::Open | WsPhase::Closing, WsEvent::Abort) => {
            *phase = WsPhase::Closed;
            Vec::new()
        }
        (WsPhase::Connecting, WsEvent::Connected) => {
            *phase = WsPhase::Open;
            vec![WsEffect::EmitOpened]
        }
        (WsPhase::Connecting | WsPhase::Open, WsEvent::CloseRequested { code, reason }) => {
            *phase = WsPhase::Closing;
            vec![WsEffect::SendClose { code, reason }]
        }
        (WsPhase::Open, WsEvent::MessageText(text)) => {
            vec![WsEffect::EmitMessage { text: Some(text), bytes: None, binary: false }]
        }
        (WsPhase::Open, WsEvent::MessageBinary(bytes)) => {
            vec![WsEffect::EmitMessage { text: None, bytes: Some(bytes), binary: true }]
        }
        (WsPhase::Connecting | WsPhase::Open | WsPhase::Closing, WsEvent::PeerClosed { code, reason }) => {
            *phase = WsPhase::Closed;
            vec![WsEffect::EmitClosed { code, reason }]
        }
        (WsPhase::Connecting | WsPhase::Open | WsPhase::Closing, WsEvent::Failed(message)) => {
            *phase = WsPhase::Closed;
            vec![WsEffect::EmitError(message.clone()), WsEffect::EmitClosed { code: 1006, reason: message }]
        }
        _ => Vec::new(),
    }
}

/// Signal payload ready to marshal directly into JS (preserving native `Uint8Array` for binary frames).
pub enum WsPayload {
    Empty,
    Message { text: Option<String>, bytes: Option<Vec<u8>>, binary: bool },
    Closed { code: i64, reason: String },
    Error { message: String },
}

impl WsPayload {
    pub fn into_js_args(&self, ctx: &mut HostCtx<'_>) -> Vec<Val> {
        match self {
            Self::Empty => Vec::new(),
            Self::Message { text, bytes, binary } => vec![record(ctx, 3, |t| {
                t.bool("binary", *binary);
                t.opt_str("text", text.as_deref());
                if let Some(b) = bytes {
                    t.bytes("bytes", b);
                }
            })],
            Self::Closed { code, reason } => vec![record(ctx, 2, |t| {
                t.int("code", *code);
                t.str("reason", reason);
            })],
            Self::Error { message } => vec![record(ctx, 1, |t| {
                t.str("message", message);
            })],
        }
    }
}
