//! Binary wire codecs for `bp_ep_*` TLV configuration, packed relay/address inputs, `bp_ep_poll`
//! records, and `opencode-pair-token/2` `EnrollResp` bodies.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

use crate::error::{CloseReason, ConnPhase, P2pError, PathMode};

// Per-connection TLV configuration tags (`BP_CFG_*`).
const BP_CFG_MAX_STREAM_RX_BYTES: u8 = 4;
const BP_CFG_MANUAL_RX_CREDIT: u8 = 18;

// Endpoint-level TLV configuration tags (`BP_EP_CFG_*`).
const BP_EP_CFG_MAX_CONNS: u8 = 100;

// `bp_ep_poll` action/event record tags (`[kind: u8][len: u32_le][payload]`).
const ACT_WS_CONNECT: u8 = 1;
const ACT_WS_SEND_TEXT: u8 = 2;
const ACT_WS_SEND_BIN: u8 = 3;
const ACT_WS_CLOSE: u8 = 4;
const ACT_UDP_SEND: u8 = 5;
const ACT_CONNECTED: u8 = 7;
const ACT_DISCONNECTED: u8 = 8;
const ACT_STREAM_DATA: u8 = 11;
const ACT_STREAM_EOF: u8 = 12;
const ACT_STREAM_RESET: u8 = 13;
const ACT_PAIR_DONE: u8 = 15;
const ACT_PAIR_FAILED: u8 = 16;
const ACT_RELAY_STATUS: u8 = 17;

const POLL_HDR_LEN: usize = 5;

// `RELAY_STATUS.state` codes.
pub(crate) const RELAY_STATE_AUTHED: u8 = 2;
pub(crate) const RELAY_STATE_FATAL: u8 = 4;

// `RELAY_STATUS.err_code` codes.
pub(crate) const RELAY_ERR_DISCONNECTED: u8 = 1;
pub(crate) const RELAY_ERR_TIMEOUT: u8 = 2;
pub(crate) const RELAY_ERR_INVALID_AUTHED: u8 = 3;
pub(crate) const RELAY_ERR_AUTH_FAILED: u8 = 4;
pub(crate) const RELAY_ERR_DUPLICATE_LOGIN: u8 = 5;
pub(crate) const RELAY_ERR_PROTOCOL: u8 = 6;

// `PAIR_FAILED.err_code` codes.
pub(crate) const PAIR_ERR_NOT_FOUND: u8 = 1;
pub(crate) const PAIR_ERR_USED: u8 = 2;
pub(crate) const PAIR_ERR_CLOSED: u8 = 3;
pub(crate) const PAIR_ERR_AUTH: u8 = 4;
pub(crate) const PAIR_ERR_IDENTITY: u8 = 5;
pub(crate) const PAIR_ERR_TIMEOUT: u8 = 6;
pub(crate) const PAIR_ERR_CANCELLED: u8 = 7;
pub(crate) const PAIR_ERR_CONN: u8 = 8;
pub(crate) const PAIR_ERR_PROTOCOL: u8 = 9;
pub(crate) const PAIR_ERR_RELAY: u8 = 10;

/// Encodes `bp_ep_new` TLV configuration.
pub(crate) fn encode_ep_config(max_conns: u32) -> [u8; 7] {
    let mut out = [0u8; 7];
    out[0] = BP_EP_CFG_MAX_CONNS;
    out[1..3].copy_from_slice(&4u16.to_le_bytes());
    out[3..7].copy_from_slice(&max_conns.to_le_bytes());
    out
}

/// Encodes per-connection `bp_ep_connect` TLV configuration enabling manual RX flow-control credit.
pub(crate) fn encode_conn_config(max_stream_rx_bytes: u64, manual_rx_credit: bool) -> [u8; 15] {
    let mut out = [0u8; 15];
    out[0] = BP_CFG_MAX_STREAM_RX_BYTES;
    out[1..3].copy_from_slice(&8u16.to_le_bytes());
    out[3..11].copy_from_slice(&max_stream_rx_bytes.to_le_bytes());
    out[11] = BP_CFG_MANUAL_RX_CREDIT;
    out[12..14].copy_from_slice(&1u16.to_le_bytes());
    out[14] = u8::from(manual_rx_credit);
    out
}

/// Encodes relay URLs as packed `[len: u16_le][utf8_url]*` for `bp_ep_set_relays`.
pub(crate) fn encode_relay_urls(urls: &[String]) -> Result<Vec<u8>, P2pError> {
    let total: usize = urls.iter().map(|u| 2 + u.len()).sum();
    let mut out = Vec::with_capacity(total);
    for url in urls {
        let len = u16::try_from(url.len())
            .map_err(|_| P2pError::InvalidArgument(format!("relay URL too long: {url}")))?;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(url.as_bytes());
    }
    Ok(out)
}

/// Encodes a `SocketAddr` into a stack buffer as `[4][ip:4][port:u16_be]` or `[6][ip:16][port:u16_be]`.
pub(crate) fn encode_sockaddr_stack(addr: SocketAddr) -> ([u8; 19], usize) {
    let mut buf = [0u8; 19];
    match addr {
        SocketAddr::V4(v4) => {
            buf[0] = 4;
            buf[1..5].copy_from_slice(&v4.ip().octets());
            buf[5..7].copy_from_slice(&v4.port().to_be_bytes());
            (buf, 7)
        }
        SocketAddr::V6(v6) => {
            buf[0] = 6;
            buf[1..17].copy_from_slice(&v6.ip().octets());
            buf[17..19].copy_from_slice(&v6.port().to_be_bytes());
            (buf, 19)
        }
    }
}

/// Appends a `SocketAddr` to `out` in `bp_ep_*` `sockaddr` encoding.
pub(crate) fn push_sockaddr(out: &mut Vec<u8>, addr: SocketAddr) {
    let (buf, len) = encode_sockaddr_stack(addr);
    out.extend_from_slice(&buf[..len]);
}

/// One decoded action/event record emitted by `bp_ep_poll`.
pub(crate) enum EpAction<'a> {
    WsConnect { relay_idx: u32, url: &'a str },
    WsSendText { relay_idx: u32, text: &'a str },
    WsSendBin { relay_idx: u32, data: &'a [u8] },
    WsClose { relay_idx: u32, code: u16 },
    UdpSend { to: SocketAddr, data: &'a [u8] },
    Connected { conn_id: u64, peer_id: [u8; 32] },
    Disconnected { conn_id: u64, reason: CloseReason, retryable: bool, timed_out: bool },
    StreamData { conn_id: u64, stream_id: u16, data: &'a [u8] },
    StreamEof { conn_id: u64, stream_id: u16 },
    StreamReset { conn_id: u64, stream_id: u16, code: u16 },
    PairDone { op_id: u64, host_peer_id: [u8; 32], body: &'a [u8] },
    PairFailed { op_id: u64, err_code: u8, close_reason: u8 },
    RelayStatus { state: u8, err_code: u8, url: &'a str },
}

#[inline]
fn read_u16_le(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

#[inline]
fn read_u32_le(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

#[inline]
fn read_u64_le(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes([
        b[at],
        b[at + 1],
        b[at + 2],
        b[at + 3],
        b[at + 4],
        b[at + 5],
        b[at + 6],
        b[at + 7],
    ])
}

#[inline]
fn read_32(b: &[u8], at: usize) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(&b[at..at + 32]);
    out
}

/// Decodes `[kind: u8][len: u32_le][payload]*` from `bp_ep_poll` and invokes `visit`.
pub(crate) fn decode_ep_poll<'a>(
    buf: &'a [u8],
    mut visit: impl FnMut(EpAction<'a>),
) -> Result<(), P2pError> {
    let mut pos = 0usize;
    while pos < buf.len() {
        if buf.len() - pos < POLL_HDR_LEN {
            return Err(P2pError::InvalidArgument("truncated bp_ep_poll header".into()));
        }
        let kind = buf[pos];
        let len = read_u32_le(buf, pos + 1) as usize;
        let start = pos + POLL_HDR_LEN;
        let end = start
            .checked_add(len)
            .filter(|&e| e <= buf.len())
            .ok_or_else(|| P2pError::InvalidArgument("truncated bp_ep_poll payload".into()))?;
        let p = &buf[start..end];
        pos = end;

        match kind {
            ACT_WS_CONNECT if p.len() >= 4 => {
                if let Ok(url) = std::str::from_utf8(&p[4..]) {
                    visit(EpAction::WsConnect { relay_idx: read_u32_le(p, 0), url });
                }
            }
            ACT_WS_SEND_TEXT if p.len() >= 4 => {
                if let Ok(text) = std::str::from_utf8(&p[4..]) {
                    visit(EpAction::WsSendText { relay_idx: read_u32_le(p, 0), text });
                }
            }
            ACT_WS_SEND_BIN if p.len() >= 4 => {
                visit(EpAction::WsSendBin { relay_idx: read_u32_le(p, 0), data: &p[4..] });
            }
            ACT_WS_CLOSE if p.len() >= 6 => {
                visit(EpAction::WsClose { relay_idx: read_u32_le(p, 0), code: read_u16_le(p, 4) });
            }
            ACT_UDP_SEND => {
                if let Some((to, data)) = decode_send_udp(p) {
                    visit(EpAction::UdpSend { to, data });
                }
            }
            ACT_CONNECTED if p.len() >= 44 => {
                visit(EpAction::Connected { conn_id: read_u64_le(p, 0), peer_id: read_32(p, 8) });
            }
            ACT_DISCONNECTED if p.len() >= 43 => {
                visit(EpAction::Disconnected {
                    conn_id: read_u64_le(p, 0),
                    reason: CloseReason::from_code(p[40]),
                    retryable: p[41] != 0,
                    timed_out: p[42] != 0,
                });
            }
            ACT_STREAM_DATA if p.len() >= 10 => {
                visit(EpAction::StreamData {
                    conn_id: read_u64_le(p, 0),
                    stream_id: read_u16_le(p, 8),
                    data: &p[10..],
                });
            }
            ACT_STREAM_EOF if p.len() >= 10 => {
                visit(EpAction::StreamEof {
                    conn_id: read_u64_le(p, 0),
                    stream_id: read_u16_le(p, 8),
                });
            }
            ACT_STREAM_RESET if p.len() >= 12 => {
                visit(EpAction::StreamReset {
                    conn_id: read_u64_le(p, 0),
                    stream_id: read_u16_le(p, 8),
                    code: read_u16_le(p, 10),
                });
            }
            ACT_PAIR_DONE if p.len() >= 40 => {
                visit(EpAction::PairDone {
                    op_id: read_u64_le(p, 0),
                    host_peer_id: read_32(p, 8),
                    body: &p[40..],
                });
            }
            ACT_PAIR_FAILED if p.len() >= 10 => {
                visit(EpAction::PairFailed {
                    op_id: read_u64_le(p, 0),
                    err_code: p[8],
                    close_reason: p[9],
                });
            }
            ACT_RELAY_STATUS if p.len() >= 6 => {
                let url = std::str::from_utf8(&p[6..]).unwrap_or("");
                visit(EpAction::RelayStatus { state: p[4], err_code: p[5], url });
            }
            // PATH_CHANGED (9), STREAM_OPENED (10), PAIR_FOUND (14), SRFLX_CHANGED (18), or future.
            _ => {}
        }
    }
    Ok(())
}

fn decode_send_udp(payload: &[u8]) -> Option<(SocketAddr, &[u8])> {
    let (to, f) = match *payload.first()? {
        4 if payload.len() >= 8 => {
            let ip = Ipv4Addr::new(payload[1], payload[2], payload[3], payload[4]);
            let port = u16::from_be_bytes([payload[5], payload[6]]);
            (SocketAddr::V4(SocketAddrV4::new(ip, port)), 7usize)
        }
        6 if payload.len() >= 20 => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&payload[1..17]);
            let port = u16::from_be_bytes([payload[17], payload[18]]);
            (SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::from(octets), port, 0, 0)), 19usize)
        }
        _ => return None,
    };
    let data_off = match *payload.get(f)? {
        0 => f + 1,
        4 => f + 7,
        6 => f + 19,
        _ => return None,
    };
    (data_off <= payload.len()).then(|| (to, &payload[data_off..]))
}

// `opencode-pair-token/2` enrollment body bounds (`PAIRING.md` §3).
const SIG_ALG_ED25519: u8 = 0x01;
const MAX_NAME_LEN: usize = 128;
const MAX_DEVICE_ID_LEN: usize = 128;
const MAX_RELAY_URLS: usize = 16;
const MAX_RELAY_URL_LEN: usize = 512;
const MAX_SERVER_NAME_LEN: usize = 128;
const MAX_EXT_LEN: usize = 1024;

/// Decoded `opencode-pair-token/2` `EnrollResp` body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrollResp {
    pub server_pub: [u8; 32],
    pub device_id: String,
    pub assigned_name: String,
    pub relay_urls: Vec<String>,
    pub server_name: Option<String>,
    pub ext: Option<Vec<u8>>,
}

fn read_u16_be_bytes<'a>(
    buf: &'a [u8],
    pos: &mut usize,
    min_len: usize,
    max_len: usize,
    label: &str,
) -> Result<&'a [u8], P2pError> {
    if buf.len().saturating_sub(*pos) < 2 {
        return Err(P2pError::PairFailed(format!("truncated enrollment {label} length")));
    }
    let len = usize::from(u16::from_be_bytes([buf[*pos], buf[*pos + 1]]));
    *pos += 2;
    if len < min_len || len > max_len {
        return Err(P2pError::PairFailed(format!("enrollment {label} length out of bounds")));
    }
    if buf.len().saturating_sub(*pos) < len {
        return Err(P2pError::PairFailed(format!("truncated enrollment {label}")));
    }
    let slice = &buf[*pos..*pos + len];
    *pos += len;
    Ok(slice)
}

fn read_u16_be_str(
    buf: &[u8],
    pos: &mut usize,
    min_len: usize,
    max_len: usize,
    label: &str,
) -> Result<String, P2pError> {
    let raw = read_u16_be_bytes(buf, pos, min_len, max_len, label)?;
    std::str::from_utf8(raw)
        .map(str::to_owned)
        .map_err(|_| P2pError::PairFailed(format!("invalid UTF-8 in enrollment {label}")))
}

/// Decodes a canonical unframed `opencode-pair-token/2` `EnrollResp` body (`PAIRING.md` §3):
/// `server_sig_alg(1) || u16_bytes(server_pub) || u16_str(device_id) || u16_str(assigned_name)
///  || u16_be(n) || u16_str(url)*n || u16_str(server_name) || u16_bytes(ext)`.
pub(crate) fn decode_enroll_resp(buf: &[u8]) -> Result<EnrollResp, P2pError> {
    let Some(&sig_alg) = buf.first() else {
        return Err(P2pError::PairFailed("empty enrollment response".into()));
    };
    if sig_alg != SIG_ALG_ED25519 {
        return Err(P2pError::PairFailed(format!("unsupported server sig_alg: {sig_alg}")));
    }
    let mut pos = 1usize;
    let raw_pub = read_u16_be_bytes(buf, &mut pos, 32, 32, "server_pub")?;
    let mut server_pub = [0u8; 32];
    server_pub.copy_from_slice(raw_pub);

    let device_id = read_u16_be_str(buf, &mut pos, 1, MAX_DEVICE_ID_LEN, "device_id")?;
    let assigned_name = read_u16_be_str(buf, &mut pos, 0, MAX_NAME_LEN, "assigned_name")?;

    if buf.len().saturating_sub(pos) < 2 {
        return Err(P2pError::PairFailed("truncated relay URL count".into()));
    }
    let url_count = usize::from(u16::from_be_bytes([buf[pos], buf[pos + 1]]));
    pos += 2;
    if url_count > MAX_RELAY_URLS {
        return Err(P2pError::PairFailed("too many relay URLs in enrollment response".into()));
    }
    let mut relay_urls = Vec::with_capacity(url_count);
    for _ in 0..url_count {
        relay_urls.push(read_u16_be_str(buf, &mut pos, 1, MAX_RELAY_URL_LEN, "relay_url")?);
    }

    let sn = read_u16_be_str(buf, &mut pos, 0, MAX_SERVER_NAME_LEN, "server_name")?;
    let server_name = (!sn.is_empty()).then_some(sn);
    let raw_ext = read_u16_be_bytes(buf, &mut pos, 0, MAX_EXT_LEN, "ext")?;
    let ext = (!raw_ext.is_empty()).then(|| raw_ext.to_vec());

    if pos != buf.len() {
        return Err(P2pError::PairFailed("trailing bytes in enrollment response".into()));
    }
    Ok(EnrollResp { server_pub, device_id, assigned_name, relay_urls, server_name, ext })
}

/// Snapshot of a connection's active path and RTT decoded from `bp_ep_conn_describe`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathInfo {
    pub mode: PathMode,
    pub phase: ConnPhase,
    pub rtt_ms: u64,
}

/// Decodes the leading header fields of `bp_ep_conn_describe` (`29..=97` bytes).
pub(crate) fn decode_path_info(buf: &[u8]) -> Option<PathInfo> {
    if buf.len() < 29 {
        return None;
    }
    let mode = PathMode::from_byte(buf[0]);
    let phase = ConnPhase::from_code(i32::from(buf[1]));
    let rtt_ms = read_u64_le(buf, 2);
    Some(PathInfo { mode, phase, rtt_ms })
}