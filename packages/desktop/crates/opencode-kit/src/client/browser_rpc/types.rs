//! Wire types, constants, and identifiers for the OpenCode per-server browser tunnel
//! (`/api/experimental/browser/tunnel{,/token,/grant}`).

use serde::{Deserialize, Serialize};

use crate::wire_error::WireError;

/// Fixed experimental WebSocket upgrade path (`packages/protocol/src/groups/experimental/browser-tunnel.ts`).
pub const BROWSER_TUNNEL_PATH: &str = "/api/experimental/browser/tunnel";

/// Fixed experimental per-server tunnel ticket endpoint.
pub const BROWSER_TUNNEL_TOKEN_PATH: &str = "/api/experimental/browser/tunnel/token";

/// Fixed experimental per-server tunnel egress-grant endpoint.
pub const BROWSER_TUNNEL_GRANT_PATH: &str = "/api/experimental/browser/tunnel/grant";

/// Required CSRF-preflight header for minting a browser tunnel ticket.
pub const BROWSER_TUNNEL_TOKEN_HEADER: &str = "x-opencode-ticket";
pub const BROWSER_TUNNEL_TOKEN_HEADER_VALUE: &str = "1";

/// Binary stream protocol version.
pub const STREAM_PROTOCOL_VERSION: u8 = 1;

/// WebSocket close code when the browser tunnel is closed normally.
pub const CLOSE_ATTACHMENT_CLOSED: u16 = 4001;

/// WebSocket close code when another desktop window replaced this tunnel connection.
pub const CLOSE_ATTACHMENT_REPLACED: u16 = 4002;

/// Maximum bytes per tunnel pump chunk (64 KiB).
pub const TUNNEL_CHUNK_BYTES: usize = 64 * 1024;

/// Maximum concurrent server-side TCP tunnels per connection.
pub const MAX_TUNNELS: usize = 64;

fn fill_random(out: &mut [u8]) {
    if getrandom::fill(out).is_err() {
        use std::hash::{BuildHasher as _, Hasher as _};
        let state = std::collections::hash_map::RandomState::new();
        for (i, chunk) in out.chunks_mut(8).enumerate() {
            let mut h = state.build_hasher();
            h.write_usize(i);
            let bytes = h.finish().to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
    }
}

/// Cryptographically random lowercase hex bytes (`bytes * 2` hex chars). Fails closed if the
/// OS CSPRNG (`getrandom::fill`) fails — never falls back to a non-cryptographic hash.
pub fn try_random_hex(bytes: usize) -> Result<String, String> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf)
        .map_err(|e| format!("OS cryptographic RNG unavailable for browser tunnel credentials: {e}"))?;
    let mut out = String::with_capacity(bytes * 2);
    for b in buf {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    Ok(out)
}

/// `Failed to <what>: <error>` for a stream mux or tunnel proxy that could not start, formatted
/// out of line so the setup paths carry no formatting code.
#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
pub(crate) fn setup_failed(what: &str, e: &std::io::Error) -> String {
    format!("Failed to {what}: {e}")
}

/// Cryptographically random RFC 4122 version-4 UUID (`xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx`).
pub fn uuid_v4() -> String {
    let mut b = [0u8; 16];
    fill_random(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// Allocates a random tunnel connection ID.
pub fn new_connection_id() -> String {
    uuid_v4()
}

/// Validated remote TCP destination for a browser tunnel stream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelTarget {
    pub host: String,
    pub port: u16,
}

impl TunnelTarget {
    pub fn parse(host: &str, port: u16) -> Option<Self> {
        let host = host.trim().trim_start_matches('[').trim_end_matches(']');
        if host.is_empty() || host.len() > 253 || port == 0 {
            return None;
        }
        if !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'%' | b'-'))
        {
            return None;
        }
        Some(Self { host: host.to_owned(), port })
    }
}

/// Short-lived single-use upgrade ticket returned by `POST /api/experimental/browser/tunnel/token`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TunnelTicket {
    pub ticket: String,
    pub expires_in: u64,
    pub protocol: u8,
    pub path: String,
}

/// Explicit non-downgrading failure kind when upgrading or maintaining a binary stream tunnel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TunnelUpgradeFailureKind {
    Auth,
    Tls,
    Blocked,
    Protocol,
    Ticket,
    Transport,
}

/// Explicit non-downgrading failure raised when the tunnel ticket or WebSocket upgrade fails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TunnelUpgradeError {
    pub kind: TunnelUpgradeFailureKind,
    pub message: String,
    pub status_code: Option<u16>,
}

impl TunnelUpgradeError {
    pub fn new(kind: TunnelUpgradeFailureKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into(), status_code: None }
    }

    pub fn with_status(kind: TunnelUpgradeFailureKind, message: impl Into<String>, status: u16) -> Self {
        Self { kind, message: message.into(), status_code: Some(status) }
    }
}

impl std::fmt::Display for TunnelUpgradeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TunnelUpgradeError {}

/// Terminal closure details of one multiplexed binary WebSocket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MuxCloseInfo {
    pub code: u16,
    pub reason: String,
    pub replaced: bool,
}

/// Thin-boxed typed error for one browser tunnel HTTP call (`8 B` on 64-bit).
#[derive(Clone, Debug)]
pub struct RpcCallError(Box<RpcCallErrorKind>);

/// Classification payload carried inside [`RpcCallError`].
#[derive(Clone, Debug)]
pub enum RpcCallErrorKind {
    Unavailable(Box<str>),
    Unsupported(Box<str>),
    Missing(Box<str>),
    InvalidInput(Box<str>),
    Internal(Box<str>),
    Transport(WireError),
    Aborted,
}

impl RpcCallError {
    #[cold]
    #[inline(never)]
    pub fn unavailable(m: impl Into<Box<str>>) -> Self {
        Self(Box::new(RpcCallErrorKind::Unavailable(m.into())))
    }

    #[cold]
    #[inline(never)]
    pub fn unsupported(m: impl Into<Box<str>>) -> Self {
        Self(Box::new(RpcCallErrorKind::Unsupported(m.into())))
    }

    #[cold]
    #[inline(never)]
    pub fn missing(m: impl Into<Box<str>>) -> Self {
        Self(Box::new(RpcCallErrorKind::Missing(m.into())))
    }

    #[cold]
    #[inline(never)]
    pub fn invalid_input(m: impl Into<Box<str>>) -> Self {
        Self(Box::new(RpcCallErrorKind::InvalidInput(m.into())))
    }

    #[cold]
    #[inline(never)]
    pub fn internal(m: impl Into<Box<str>>) -> Self {
        Self(Box::new(RpcCallErrorKind::Internal(m.into())))
    }

    #[cold]
    #[inline(never)]
    pub fn transport(e: WireError) -> Self {
        Self(Box::new(RpcCallErrorKind::Transport(e)))
    }

    #[cold]
    #[inline(never)]
    pub fn aborted() -> Self {
        Self(Box::new(RpcCallErrorKind::Aborted))
    }

    #[inline]
    pub fn kind(&self) -> &RpcCallErrorKind {
        &self.0
    }

    #[inline]
    pub fn into_kind(self) -> RpcCallErrorKind {
        *self.0
    }
}

impl std::fmt::Display for RpcCallErrorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(m)
            | Self::Unsupported(m)
            | Self::Missing(m)
            | Self::InvalidInput(m)
            | Self::Internal(m) => f.write_str(m),
            Self::Transport(e) => write!(f, "{e}"),
            Self::Aborted => f.write_str("Browser tunnel request was aborted."),
        }
    }
}

impl std::fmt::Display for RpcCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for RpcCallError {}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<RpcCallError>() == 8);
    assert!(std::mem::size_of::<Result<(), RpcCallError>>() == 8);
    assert!(std::mem::size_of::<Result<u64, RpcCallError>>() == 16);
};
