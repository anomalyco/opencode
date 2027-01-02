//! Error types, protocol constants, and wire enums for `opencode-p2p`.

use std::fmt;
use std::io;

/// Expected `libblood_p2p` C ABI version (`0x0003_0100` = 3.1.0, `blood-p2p` 0.8.0).
pub const BP_VERSION: u32 = 0x0003_0100;

/// Default signaling and relay WebSocket endpoint.
pub const DEFAULT_RELAY_URL: &str = "wss://p2p.anoma.ly/ws";

/// Default STUN server (`host:port`) for reflexive UDP candidate discovery.
pub const DEFAULT_STUN_ADDR: &str = "p2p.anoma.ly:3478";

/// Maximum application payload bytes per `blood-p2p` carrier frame.
pub const MAX_FRAME_BYTES: usize = 65_497;

/// ALPN protocol identifier for 128-bit token device pairing.
pub const PAIR_ALPN: &str = "opencode-pair-token/2";

/// ALPN protocol identifier for authenticated HTTP/SSE/WS tunneling.
pub const HTTP_ALPN: &str = "opencode-http/1";

/// Close reason codes matching `p2p_conn.CloseReason` / `bp_ep_disconnect`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum CloseReason {
    LocalClose = 0,
    RemoteClose = 1,
    DrainTimeout = 2,
    IdleTimeout = 3,
    IceFailed = 4,
    DtlsFailed = 5,
    SctpFailed = 6,
    IdentityMismatch = 7,
    Aborted = 8,
    Revoked = 9,
    PolicyDenied = 10,
    Transient = 11,
    WrongRole = 12,
    Busy = 13,
    Shutdown = 14,
}

impl CloseReason {
    pub fn from_code(code: u8) -> Self {
        match code {
            0 => Self::LocalClose,
            1 => Self::RemoteClose,
            2 => Self::DrainTimeout,
            3 => Self::IdleTimeout,
            4 => Self::IceFailed,
            5 => Self::DtlsFailed,
            6 => Self::SctpFailed,
            7 => Self::IdentityMismatch,
            8 => Self::Aborted,
            9 => Self::Revoked,
            10 => Self::PolicyDenied,
            11 => Self::Transient,
            12 => Self::WrongRole,
            13 => Self::Busy,
            14 => Self::Shutdown,
            _ => Self::Aborted,
        }
    }

    pub fn is_retryable(self) -> bool {
        matches!(
            self,
            Self::DrainTimeout
                | Self::IdleTimeout
                | Self::IceFailed
                | Self::DtlsFailed
                | Self::SctpFailed
                | Self::Aborted
                | Self::Transient
                | Self::Busy
                | Self::Shutdown
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocalClose => "local_close",
            Self::RemoteClose => "remote_close",
            Self::DrainTimeout => "drain_timeout",
            Self::IdleTimeout => "idle_timeout",
            Self::IceFailed => "ice_failed",
            Self::DtlsFailed => "dtls_failed",
            Self::SctpFailed => "sctp_failed",
            Self::IdentityMismatch => "identity_mismatch",
            Self::Aborted => "aborted",
            Self::Revoked => "revoked",
            Self::PolicyDenied => "policy_denied",
            Self::Transient => "transient",
            Self::WrongRole => "wrong_role",
            Self::Busy => "busy",
            Self::Shutdown => "shutdown",
        }
    }
}

impl fmt::Display for CloseReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Typed `io::Error` payload attached when a remote peer rejects a P2P connection with
/// [`CloseReason::Revoked`] or [`CloseReason::PolicyDenied`].
///
/// Match on this via [`P2pAuthRejected::is_io`] instead of mapping every OS
/// `io::ErrorKind::PermissionDenied` (such as Windows `WSAEACCES` firewall blocks) to HTTP 401.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct P2pAuthRejected {
    pub reason: CloseReason,
}

impl P2pAuthRejected {
    /// Finds a [`P2pAuthRejected`] in `err`, inspecting nested `io::Error` payloads as well as
    /// the `Error::source` chain (`io::Error::source` skips its own `get_ref()` payload).
    pub fn find_in(err: &(dyn std::error::Error + 'static)) -> Option<Self> {
        let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(err);
        while let Some(e) = cur {
            if let Some(&rejected) = e.downcast_ref::<Self>() {
                return Some(rejected);
            }
            if let Some(io_err) = e.downcast_ref::<io::Error>()
                && let Some(inner) = io_err.get_ref()
            {
                cur = Some(inner);
                continue;
            }
            cur = e.source();
        }
        None
    }

    /// Returns `true` if `err` carries a [`P2pAuthRejected`] payload or source.
    pub fn is_io(err: &io::Error) -> bool {
        Self::find_in(err).is_some()
    }
}

impl fmt::Display for P2pAuthRejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "p2p connection closed ({})", self.reason)
    }
}

impl std::error::Error for P2pAuthRejected {}

/// Active transport path selected by `blood-p2p`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PathMode {
    #[default]
    None,
    Relay,
    DirectV4,
    DirectV6,
    DirectLan,
}

impl PathMode {
    pub fn from_byte(b: u8) -> Self {
        match b {
            1 => Self::Relay,
            2 => Self::DirectV4,
            3 => Self::DirectV6,
            4 => Self::DirectLan,
            _ => Self::None,
        }
    }

    pub fn is_direct(self) -> bool {
        matches!(self, Self::DirectV4 | Self::DirectV6 | Self::DirectLan)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Relay => "relay",
            Self::DirectV4 => "direct-v4",
            Self::DirectV6 => "direct-v6",
            Self::DirectLan => "direct-lan",
        }
    }
}

/// Lifecycle phase of a `blood-p2p` connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConnPhase {
    Init,
    Connecting,
    RelayOnly,
    Connected,
    Draining,
    Closed,
}

impl ConnPhase {
    pub fn from_code(code: i32) -> Self {
        match code {
            0 => Self::Init,
            1 => Self::Connecting,
            2 => Self::RelayOnly,
            3 => Self::Connected,
            4 => Self::Draining,
            _ => Self::Closed,
        }
    }
}

/// Pairing rendezvous record status on the signaling relay.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PairStatus {
    Open,
    Used,
    Closed,
}

impl PairStatus {
    pub fn wire_byte(self) -> u8 {
        match self {
            Self::Open => 0x01,
            Self::Used => 0x02,
            Self::Closed => 0x03,
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "open" => Some(Self::Open),
            "used" => Some(Self::Used),
            "closed" => Some(Self::Closed),
            _ => None,
        }
    }
}

/// Error returned by `opencode-p2p` pairing, connection, and stream operations.
#[derive(Debug)]
pub enum P2pError {
    /// `libblood_p2p` dynamic library could not be found or loaded.
    LibraryUnavailable { tried: Vec<String> },
    /// Loaded `libblood_p2p` reported an incompatible ABI version.
    AbiMismatch { expected: u32, got: u32 },
    /// Required native symbol was missing from `libblood_p2p`.
    MissingSymbol(&'static str),
    /// Pairing code is malformed or not a valid canonical 22-character base64url token.
    InvalidCode(String),
    /// No active pairing invitation was found on the relay(s) for this code.
    NotFound,
    /// Signaling relay could not be reached before a pairing record was resolved (nothing was sent to the host).
    RelayUnavailable(String),
    /// Pairing code was already redeemed or cancelled on the host.
    CodeUnavailable(PairStatus),
    /// Token pairing or enrollment handshake failed.
    PairFailed(String),
    /// Relay signaling error or authentication rejection.
    Signal { code: String, message: String },
    /// Connection failed before reaching `Connected`.
    ConnectFailed(String),
    /// Connection closed or aborted with a protocol reason.
    Closed { reason: CloseReason, retryable: bool },
    /// Stream was reset by the peer or locally.
    StreamReset { stream_id: u16, code: u16 },
    /// Operation exceeded its deadline.
    Timeout(&'static str),
    /// Invalid input argument or malformed wire payload.
    InvalidArgument(String),
    /// Underlying OS I/O error.
    Io(io::Error),
}

impl P2pError {
    pub fn is_library_unavailable(&self) -> bool {
        matches!(self, Self::LibraryUnavailable { .. })
    }

    pub fn to_io_error(&self) -> io::Error {
        match self {
            Self::Timeout(msg) => io::Error::new(io::ErrorKind::TimedOut, *msg),
            Self::Closed { reason: reason @ (CloseReason::Revoked | CloseReason::PolicyDenied), .. } => {
                io::Error::new(io::ErrorKind::PermissionDenied, P2pAuthRejected { reason: *reason })
            }
            Self::Closed { reason: CloseReason::IdentityMismatch, .. } => {
                io::Error::new(io::ErrorKind::InvalidData, self.to_string())
            }
            Self::Closed { .. } => io::Error::new(io::ErrorKind::ConnectionReset, self.to_string()),
            Self::StreamReset { .. } => io::Error::new(io::ErrorKind::ConnectionReset, self.to_string()),
            Self::Io(err) => {
                if let Some(rejected) = P2pAuthRejected::find_in(err) {
                    io::Error::new(io::ErrorKind::PermissionDenied, rejected)
                } else {
                    io::Error::new(err.kind(), err.to_string())
                }
            }
            _ => io::Error::other(self.to_string()),
        }
    }
}

impl fmt::Display for P2pError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LibraryUnavailable { tried } => {
                write!(f, "blood-p2p native library unavailable (tried: {})", tried.join(", "))
            }
            Self::AbiMismatch { expected, got } => {
                write!(f, "blood-p2p ABI mismatch: expected 0x{expected:08x}, got 0x{got:08x}")
            }
            Self::MissingSymbol(sym) => write!(f, "blood-p2p missing symbol: {sym}"),
            Self::InvalidCode(msg) => write!(f, "invalid pairing code: {msg}"),
            Self::NotFound => write!(f, "pairing code not found or expired"),
            Self::RelayUnavailable(msg) => write!(f, "{msg}"),
            Self::CodeUnavailable(PairStatus::Used) => write!(f, "pairing code was already used"),
            Self::CodeUnavailable(PairStatus::Closed) => write!(f, "pairing code was cancelled or closed"),
            Self::CodeUnavailable(PairStatus::Open) => write!(f, "pairing code unavailable"),
            Self::PairFailed(msg) => write!(f, "pairing failed: {msg}"),
            Self::Signal { code, message } => {
                if message.is_empty() {
                    write!(f, "signal error: {code}")
                } else {
                    write!(f, "signal error ({code}): {message}")
                }
            }
            Self::ConnectFailed(msg) => write!(f, "p2p connect failed: {msg}"),
            Self::Closed { reason, .. } => write!(f, "p2p connection closed ({reason})"),
            Self::StreamReset { stream_id, code } => {
                write!(f, "p2p stream {stream_id} reset (code {code})")
            }
            Self::Timeout(op) => write!(f, "p2p operation timed out: {op}"),
            Self::InvalidArgument(msg) => write!(f, "invalid argument: {msg}"),
            Self::Io(err) => write!(f, "p2p I/O error: {err}"),
        }
    }
}

impl std::error::Error for P2pError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for P2pError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}