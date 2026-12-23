//! Typed, PII-free diagnostic events emitted by the remote browser tunnel proxy and
//! binary WebSocket multiplexer so desktop hosts can persist crash/rejection causes to disk
//! without leaking paths, credentials, tickets, cookies, or query strings.

use std::sync::Arc;
use std::time::Duration;

use super::super::stream_wire::ResetCode;
use super::super::types::{TunnelUpgradeError, TunnelUpgradeFailureKind};

/// App-agnostic observer invoked on tunnel lifecycle, prewarm retry/failure, and local proxy
/// rejection events. Must be non-blocking (callers run on proxy/mux worker threads).
pub type TunnelDiagSink = Arc<dyn Fn(TunnelDiag) + Send + Sync>;

/// Which phase of binary WebSocket prewarm produced an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpgradePhase {
    Ticket,
    Handshake,
    MuxSpawn,
}

impl UpgradePhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ticket => "ticket",
            Self::Handshake => "handshake",
            Self::MuxSpawn => "mux_spawn",
        }
    }
}

/// Coarse snapshot of the negotiated transport state at the moment a proxy request was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportModeTag {
    Pending,
    Prewarming,
    Retrying,
    Stream,
    Failed,
    Legacy,
    Disposed,
}

impl TransportModeTag {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Prewarming => "prewarming",
            Self::Retrying => "retrying",
            Self::Stream => "stream",
            Self::Failed => "failed",
            Self::Legacy => "legacy",
            Self::Disposed => "disposed",
        }
    }
}

/// HTTP proxy request kind (never contains URL path or query).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyMethod {
    Connect,
    WebSocket,
    Http,
    Unknown,
}

impl ProxyMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Connect => "CONNECT",
            Self::WebSocket => "WS",
            Self::Http => "HTTP",
            Self::Unknown => "UNKNOWN",
        }
    }
}

/// Bounded enum describing why the local loopback proxy rejected a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyRejectCause {
    Suspended,
    AtCapacity,
    TransportFailed,
    TransportTimeout,
    TransportCancelled,
    StreamLimit,
    PolicyDenied,
    ConnectFailed,
    UpstreamWriteFailed,
    BadRequest,
    UnsupportedHeader,
    HeadReadError,
}

impl ProxyRejectCause {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Suspended => "suspended",
            Self::AtCapacity => "at_capacity",
            Self::TransportFailed => "transport_failed",
            Self::TransportTimeout => "transport_timeout",
            Self::TransportCancelled => "transport_cancelled",
            Self::StreamLimit => "stream_limit",
            Self::PolicyDenied => "policy_denied",
            Self::ConnectFailed => "connect_failed",
            Self::UpstreamWriteFailed => "upstream_write_failed",
            Self::BadRequest => "bad_request",
            Self::UnsupportedHeader => "unsupported_header",
            Self::HeadReadError => "head_read_error",
        }
    }
}

/// Bounded structured diagnostic events emitted from `TunnelProxy` and `TransportController`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TunnelDiag {
    PrewarmStarted {
        attempt: u32,
    },
    PrewarmSucceeded {
        attempt: u32,
    },
    PrewarmRetrying {
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        kind: TunnelUpgradeFailureKind,
        phase: UpgradePhase,
        status: Option<u16>,
        cause: &'static str,
    },
    PrewarmFailed {
        attempt: u32,
        kind: TunnelUpgradeFailureKind,
        phase: UpgradePhase,
        status: Option<u16>,
        cause: &'static str,
        retryable: bool,
    },
    StreamClosed {
        code: u16,
        replaced: bool,
    },
    SuspendedChanged {
        suspended: bool,
    },
    ProxyRejected {
        status: u16,
        method: ProxyMethod,
        host: Option<String>,
        port: Option<u16>,
        mode: TransportModeTag,
        suspended: bool,
        cause: ProxyRejectCause,
    },
    StreamReset {
        host: String,
        port: u16,
        code: ResetCode,
    },
}

const RETRY_BASE_MS: u64 = 1_000;
const RETRY_MAX_MS: u64 = 30_000;

/// Whether a prewarm upgrade error is transient and eligible for bounded in-place retry.
pub fn is_retryable_upgrade_error(err: &TunnelUpgradeError) -> bool {
    match err.kind {
        TunnelUpgradeFailureKind::Transport => true,
        TunnelUpgradeFailureKind::Ticket => match err.status_code {
            Some(408 | 429) => true,
            Some(400..=499) => false,
            _ => true,
        },
        TunnelUpgradeFailureKind::Auth
        | TunnelUpgradeFailureKind::Tls
        | TunnelUpgradeFailureKind::Blocked
        | TunnelUpgradeFailureKind::Protocol => false,
    }
}

/// Capped exponential backoff (1..30 s) with small deterministic jitter for transient prewarm retries.
pub fn prewarm_backoff(attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(5);
    let base = RETRY_BASE_MS.saturating_mul(1u64 << shift).min(RETRY_MAX_MS);
    let jitter = u64::from(attempt.wrapping_mul(73) % 250);
    Duration::from_millis((base + jitter).min(RETRY_MAX_MS))
}

/// Clips and sanitizes a short diagnostic token to printable ASCII without control characters.
pub fn sanitize_token(raw: &str, max_len: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_len));
    // Only ASCII bytes survive and no byte of a multi-byte UTF-8 sequence is ASCII, so a byte scan
    // keeps exactly the chars a `char` scan would, without decoding.
    for b in raw.bytes() {
        if out.len() >= max_len {
            break;
        }
        if b.is_ascii_graphic() || b == b' ' {
            out.push(char::from(b));
        }
    }
    // `out` holds only ASCII graphic bytes and `' '`, so `' '` is the only whitespace `trim` would
    // drop: trim in place instead of copying into a second `String`.
    let end = out.trim_end_matches(' ').len();
    out.truncate(end);
    let lead = out.len() - out.trim_start_matches(' ').len();
    out.drain(..lead);
    out
}

/// `hay.to_ascii_lowercase().contains(needle)` for a lowercase ASCII `needle`, without copying the
/// message: non-ASCII bytes never fold onto ASCII ones, and an empty needle matches as `contains`.
fn contains_ignore_ascii_case(hay: &str, needle: &str) -> bool {
    needle.is_empty() || hay.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

/// Maps an internal `open_stream` / pooled HTTP error message to a bounded, path-free cause tag.
pub fn classify_open_error(mode: TransportModeTag, message: &str) -> ProxyRejectCause {
    if mode == TransportModeTag::Failed {
        return ProxyRejectCause::TransportFailed;
    }
    let has = |needle: &str| contains_ignore_ascii_case(message, needle);
    if has("timed out") || has("timeout") {
        ProxyRejectCause::TransportTimeout
    } else if has("cancelled") || has("closed") {
        ProxyRejectCause::TransportCancelled
    } else if has("stream limit") || has("pending connect") {
        ProxyRejectCause::StreamLimit
    } else if has("policy") || has("rebinding") || has("blocked") {
        ProxyRejectCause::PolicyDenied
    } else {
        ProxyRejectCause::ConnectFailed
    }
}

/// Maps an upgrade error message to a bounded static cause token (never logs raw URLs or paths).
pub fn classify_upgrade_cause(kind: TunnelUpgradeFailureKind, status: Option<u16>, message: &str) -> &'static str {
    if let Some(s) = status {
        return match s {
            400 => "http_400",
            401 => "http_401",
            403 => "http_403",
            404 => "http_404",
            405 => "http_405",
            408 => "http_408",
            426 => "http_426",
            429 => "http_429",
            500 => "http_500",
            501 => "http_501",
            502 => "http_502",
            503 => "http_503",
            504 => "http_504",
            _ => "http_other",
        };
    }
    let has = |needle: &str| contains_ignore_ascii_case(message, needle);
    if has("timed out") || has("timeout") {
        "timeout"
    } else if has("connection refused") {
        "connection_refused"
    } else if has("reset") || has("broken pipe") || has("unexpected eof") {
        "connection_reset"
    } else if has("resolve") || has("dns") {
        "dns_failed"
    } else if has("cert") || has("certificate") || has("verify") {
        "tls_verify"
    } else if has("interrupted") {
        "interrupted"
    } else {
        match kind {
            TunnelUpgradeFailureKind::Auth => "auth_rejected",
            TunnelUpgradeFailureKind::Tls => "tls_error",
            TunnelUpgradeFailureKind::Blocked => "upgrade_blocked",
            TunnelUpgradeFailureKind::Protocol => "protocol_error",
            TunnelUpgradeFailureKind::Ticket => "ticket_failed",
            TunnelUpgradeFailureKind::Transport => "transport_error",
        }
    }
}
