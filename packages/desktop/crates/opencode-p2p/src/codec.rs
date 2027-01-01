//! Binary wire codecs for `blood-p2p` TLV configuration, poll-batch actions, and
//! `opencode-pair-token/1` enrollment payloads.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

use crate::error::{CloseReason, ConnPhase, P2pError, PathMode};

// `bp_conn_new_ex` TLV configuration tags.
const BP_CFG_MAX_STREAM_RX_BYTES: u8 = 4;
const BP_CFG_IDLE_TIMEOUT_MS: u8 = 7;
const BP_CFG_PROTOCOL: u8 = 17;
const BP_CFG_MANUAL_RX_CREDIT: u8 = 18;

// `bp_conn_poll_batch` action kinds.
const BP_ACT_SEND_UDP: u8 = 1;
const BP_ACT_SEND_RELAY: u8 = 2;
const BP_ACT_EVENT_CONNECTED: u8 = 3;
const BP_ACT_EVENT_PATH_CHANGED: u8 = 4;
const BP_ACT_EVENT_FRAME: u8 = 5;
const BP_ACT_EVENT_HALF_CLOSED: u8 = 6;
const BP_ACT_EVENT_CLOSED: u8 = 7;
const BP_ACT_EVENT_NEED_ICE_RESTART: u8 = 8;
const BP_ACT_SEND_SIGNAL: u8 = 9;
const BP_ACT_EVENT_STREAM_OPENED: u8 = 10;
const BP_ACT_EVENT_STREAM_HALF_CLOSED: u8 = 11;
const BP_ACT_EVENT_STREAM_RESET: u8 = 12;

const BP_POLL_HDR_LEN: usize = 7;

/// Validates an authenticated protocol / ALPN identifier (`1..=64` printable non-whitespace ASCII).
pub(crate) fn is_valid_protocol(proto: &str) -> bool {
    let bytes = proto.as_bytes();
    !bytes.is_empty() && bytes.len() <= 64 && bytes.iter().all(|&b| (0x21..=0x7e).contains(&b))
}

/// Optional connection configuration encoded into `bp_conn_new_ex`'s TLV buffer.
#[derive(Clone, Debug, Default)]
pub(crate) struct ConnConfig<'a> {
    pub protocol: Option<&'a str>,
    pub max_stream_rx_bytes: Option<u64>,
    pub manual_rx_credit: Option<bool>,
    pub idle_timeout_ms: Option<u64>,
}

/// Encodes `ConnConfig` into `[tag: u8][len: u16_le][val]*` TLV bytes.
pub(crate) fn encode_conn_config(cfg: &ConnConfig<'_>) -> Result<Vec<u8>, P2pError> {
    let mut out = Vec::with_capacity(64);
    if let Some(v) = cfg.max_stream_rx_bytes {
        out.push(BP_CFG_MAX_STREAM_RX_BYTES);
        out.extend_from_slice(&8u16.to_le_bytes());
        out.extend_from_slice(&v.to_le_bytes());
    }
    if let Some(v) = cfg.idle_timeout_ms {
        out.push(BP_CFG_IDLE_TIMEOUT_MS);
        out.extend_from_slice(&8u16.to_le_bytes());
        out.extend_from_slice(&v.to_le_bytes());
    }
    if let Some(proto) = cfg.protocol
        && !proto.is_empty()
    {
        if !is_valid_protocol(proto) {
            return Err(P2pError::InvalidArgument(format!("invalid p2p protocol: {proto}")));
        }
        let raw = proto.as_bytes();
        out.push(BP_CFG_PROTOCOL);
        out.extend_from_slice(&(raw.len() as u16).to_le_bytes());
        out.extend_from_slice(raw);
    }
    if let Some(manual) = cfg.manual_rx_credit {
        out.push(BP_CFG_MANUAL_RX_CREDIT);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.push(u8::from(manual));
    }
    Ok(out)
}

/// One decoded action record emitted by `bp_conn_poll_batch`.
pub(crate) enum PollAction<'a> {
    SendUdp { to: SocketAddr, data: &'a [u8] },
    SendRelay(&'a [u8]),
    SendSignal { kind: &'a str, value: &'a str },
    Connected { peer_key: Option<[u8; 32]> },
    PathChanged,
    Frame { stream_id: u16, data: &'a [u8] },
    StreamOpened,
    StreamHalfClosed { stream_id: u16 },
    StreamReset { stream_id: u16, code: u16 },
    HalfClosed,
    Closed { reason: CloseReason, retryable: bool },
    NeedIceRestart,
}

/// Decodes `[kind: u8][stream_id: u16_le][len: u32_le][payload]*` from `buf` and invokes `visit`.
pub(crate) fn decode_poll_batch<'a>(
    buf: &'a [u8],
    mut visit: impl FnMut(PollAction<'a>),
) -> Result<usize, P2pError> {
    let mut pos = 0usize;
    let mut count = 0usize;
    while pos < buf.len() {
        if buf.len() - pos < BP_POLL_HDR_LEN {
            return Err(P2pError::InvalidArgument("truncated poll batch header".into()));
        }
        let kind = buf[pos];
        let stream_id = u16::from_le_bytes([buf[pos + 1], buf[pos + 2]]);
        let len = u32::from_le_bytes([buf[pos + 3], buf[pos + 4], buf[pos + 5], buf[pos + 6]]) as usize;
        let start = pos + BP_POLL_HDR_LEN;
        let end = start
            .checked_add(len)
            .filter(|&e| e <= buf.len())
            .ok_or_else(|| P2pError::InvalidArgument("truncated poll batch payload".into()))?;
        let payload = &buf[start..end];
        pos = end;
        count += 1;

        match kind {
            BP_ACT_SEND_UDP => {
                if let Some((to, data)) = decode_send_udp(payload) {
                    visit(PollAction::SendUdp { to, data });
                }
            }
            BP_ACT_SEND_RELAY => visit(PollAction::SendRelay(payload)),
            BP_ACT_EVENT_FRAME => visit(PollAction::Frame { stream_id, data: payload }),
            BP_ACT_EVENT_CONNECTED => {
                if !payload.is_empty() {
                    let peer_key = if payload.len() >= 34 && payload[1] == 1 {
                        let mut k = [0u8; 32];
                        k.copy_from_slice(&payload[2..34]);
                        Some(k)
                    } else {
                        None
                    };
                    visit(PollAction::Connected { peer_key });
                }
            }
            BP_ACT_EVENT_PATH_CHANGED => {
                if payload.len() >= 9 {
                    visit(PollAction::PathChanged);
                }
            }
            BP_ACT_EVENT_STREAM_OPENED => visit(PollAction::StreamOpened),
            BP_ACT_EVENT_STREAM_HALF_CLOSED => visit(PollAction::StreamHalfClosed { stream_id }),
            BP_ACT_EVENT_STREAM_RESET => {
                let code = if payload.len() >= 2 {
                    u16::from_le_bytes([payload[0], payload[1]])
                } else {
                    0
                };
                visit(PollAction::StreamReset { stream_id, code });
            }
            BP_ACT_EVENT_HALF_CLOSED => visit(PollAction::HalfClosed),
            BP_ACT_EVENT_CLOSED => {
                let reason = CloseReason::from_code(payload.first().copied().unwrap_or(8));
                let retryable = payload.get(1).copied().unwrap_or(0) == 1;
                visit(PollAction::Closed { reason, retryable });
            }
            BP_ACT_EVENT_NEED_ICE_RESTART => visit(PollAction::NeedIceRestart),
            BP_ACT_SEND_SIGNAL if payload.len() >= 2 => {
                let klen = usize::from(u16::from_le_bytes([payload[0], payload[1]]));
                if 2 + klen <= payload.len()
                    && let (Ok(sig_kind), Ok(sig_val)) = (
                        std::str::from_utf8(&payload[2..2 + klen]),
                        std::str::from_utf8(&payload[2 + klen..]),
                    )
                {
                    visit(PollAction::SendSignal { kind: sig_kind, value: sig_val });
                }
            }
            _ => {}
        }
    }
    Ok(count)
}

fn decode_send_udp(payload: &[u8]) -> Option<(SocketAddr, &[u8])> {
    if payload.len() < 8 {
        return None;
    }
    match payload[0] {
        4 => {
            let ip = Ipv4Addr::new(payload[1], payload[2], payload[3], payload[4]);
            let port = u16::from_be_bytes([payload[5], payload[6]]);
            let f = 7usize;
            let data_off = match *payload.get(f)? {
                0 => f + 1,
                4 => f + 7,
                6 => f + 19,
                _ => return None,
            };
            (data_off <= payload.len()).then(|| (SocketAddr::V4(SocketAddrV4::new(ip, port)), &payload[data_off..]))
        }
        6 if payload.len() >= 20 => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&payload[1..17]);
            let ip = Ipv6Addr::from(octets);
            let port = u16::from_be_bytes([payload[17], payload[18]]);
            let f = 19usize;
            let data_off = match *payload.get(f)? {
                0 => f + 1,
                6 => f + 19,
                4 => f + 7,
                _ => return None,
            };
            (data_off <= payload.len())
                .then(|| (SocketAddr::V6(SocketAddrV6::new(ip, port, 0, 0)), &payload[data_off..]))
        }
        _ => None,
    }
}

// `opencode-pair-token/1` enrollment body bounds (`PAIRING.md` §3).
const MAX_ROLE_LEN: usize = 64;
const MAX_NAME_LEN: usize = 128;
const MAX_PLATFORM_LEN: usize = 128;
const MAX_DEVICE_ID_LEN: usize = 128;
const MAX_RELAY_URLS: usize = 16;
const MAX_RELAY_URL_LEN: usize = 512;
const MAX_SERVER_NAME_LEN: usize = 128;
const MAX_EXT_LEN: usize = 1024;

pub(crate) const MIN_ENROLL_RESP_BODY_LEN: usize = 32 + 6 + 1;
pub(crate) const MAX_ENROLL_RESP_BODY_LEN: usize = 32
    + 6
    + MAX_DEVICE_ID_LEN
    + MAX_NAME_LEN
    + MAX_RELAY_URLS * (2 + MAX_RELAY_URL_LEN)
    + (2 + MAX_SERVER_NAME_LEN)
    + (2 + MAX_EXT_LEN);

fn push_u16_be_str(
    out: &mut Vec<u8>,
    s: &str,
    min_len: usize,
    max_len: usize,
    label: &str,
) -> Result<(), P2pError> {
    let raw = s.as_bytes();
    if raw.len() < min_len || raw.len() > max_len {
        return Err(P2pError::InvalidArgument(format!(
            "enrollment {label} length {} out of bounds ({min_len}..={max_len})",
            raw.len()
        )));
    }
    out.extend_from_slice(&(raw.len() as u16).to_be_bytes());
    out.extend_from_slice(raw);
    Ok(())
}

/// Encodes an unframed `opencode-pair-token/1` `EnrollReq` body:
/// `ed25519_pub(32) || u16_be_str(role) || u16_be_str(name) || u16_be_str(platform)`.
pub(crate) fn encode_enroll_req(
    ed25519_pub: &[u8; 32],
    role: &str,
    name: &str,
    platform: &str,
) -> Result<Vec<u8>, P2pError> {
    let mut out = Vec::with_capacity(32 + 6 + role.len() + name.len() + platform.len());
    out.extend_from_slice(ed25519_pub);
    push_u16_be_str(&mut out, role, 1, MAX_ROLE_LEN, "role")?;
    push_u16_be_str(&mut out, name, 0, MAX_NAME_LEN, "name")?;
    push_u16_be_str(&mut out, platform, 0, MAX_PLATFORM_LEN, "platform")?;
    Ok(out)
}

/// Decoded `opencode-pair-token/1` `EnrollResp` body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrollResp {
    pub server_pub: [u8; 32],
    pub device_id: String,
    pub assigned_name: String,
    pub relay_urls: Vec<String>,
    pub server_name: Option<String>,
    pub ext: Option<Vec<u8>>,
}

fn read_u16_be_str(
    buf: &[u8],
    pos: &mut usize,
    min_len: usize,
    max_len: usize,
) -> Result<String, P2pError> {
    if buf.len().saturating_sub(*pos) < 2 {
        return Err(P2pError::PairFailed("truncated enrollment response".into()));
    }
    let len = usize::from(u16::from_be_bytes([buf[*pos], buf[*pos + 1]]));
    *pos += 2;
    if len < min_len || len > max_len {
        return Err(P2pError::PairFailed("enrollment string length out of bounds".into()));
    }
    if buf.len().saturating_sub(*pos) < len {
        return Err(P2pError::PairFailed("truncated enrollment string".into()));
    }
    let s = std::str::from_utf8(&buf[*pos..*pos + len])
        .map_err(|_| P2pError::PairFailed("invalid UTF-8 in enrollment response".into()))?
        .to_owned();
    *pos += len;
    Ok(s)
}

/// Decodes an unframed `opencode-pair-token/1` `EnrollResp` body:
/// `server_pub(32) || u16_str(device_id) || u16_str(assigned_name) || u16_be(n) || u16_str(url)*n || [u16_str(server_name) || [u16_bytes(ext)]]`.
///
/// Accepts 0, 1, or 2 trailing fields (`server_name`, `ext`), rejects trailing garbage, and
/// enforces `PAIRING.md` §3 bounds and strict RFC 3629 UTF-8.
pub(crate) fn decode_enroll_resp(buf: &[u8]) -> Result<EnrollResp, P2pError> {
    if !(MIN_ENROLL_RESP_BODY_LEN..=MAX_ENROLL_RESP_BODY_LEN).contains(&buf.len()) {
        return Err(P2pError::PairFailed("enrollment response length out of bounds".into()));
    }
    let mut server_pub = [0u8; 32];
    server_pub.copy_from_slice(&buf[..32]);
    let mut pos = 32usize;
    let device_id = read_u16_be_str(buf, &mut pos, 1, MAX_DEVICE_ID_LEN)?;
    let assigned_name = read_u16_be_str(buf, &mut pos, 0, MAX_NAME_LEN)?;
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
        relay_urls.push(read_u16_be_str(buf, &mut pos, 1, MAX_RELAY_URL_LEN)?);
    }
    let mut server_name = None;
    let mut ext = None;
    if pos < buf.len() {
        let sn = read_u16_be_str(buf, &mut pos, 0, MAX_SERVER_NAME_LEN)?;
        if !sn.is_empty() {
            server_name = Some(sn);
        }
    }
    if pos < buf.len() {
        if buf.len().saturating_sub(pos) < 2 {
            return Err(P2pError::PairFailed("truncated enrollment ext length".into()));
        }
        let elen = usize::from(u16::from_be_bytes([buf[pos], buf[pos + 1]]));
        pos += 2;
        if elen > MAX_EXT_LEN {
            return Err(P2pError::PairFailed("enrollment ext exceeds maximum length".into()));
        }
        if buf.len().saturating_sub(pos) < elen {
            return Err(P2pError::PairFailed("truncated enrollment ext body".into()));
        }
        if elen > 0 {
            ext = Some(buf[pos..pos + elen].to_vec());
        }
        pos += elen;
    }
    if pos != buf.len() {
        return Err(P2pError::PairFailed("trailing bytes in enrollment response".into()));
    }
    Ok(EnrollResp { server_pub, device_id, assigned_name, relay_urls, server_name, ext })
}

/// Snapshot of a connection's active path and RTT decoded from `bp_conn_describe`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathInfo {
    pub mode: PathMode,
    pub phase: ConnPhase,
    pub rtt_ms: u64,
}

/// Decodes the leading header fields of `bp_conn_describe` (`29..=97` bytes).
pub(crate) fn decode_path_info(buf: &[u8]) -> Option<PathInfo> {
    if buf.len() < 29 {
        return None;
    }
    let mode = PathMode::from_byte(buf[0]);
    let phase = ConnPhase::from_code(i32::from(buf[1]));
    let rtt_ms = u64::from_le_bytes([
        buf[2], buf[3], buf[4], buf[5], buf[6], buf[7], buf[8], buf[9],
    ]);
    Some(PathInfo { mode, phase, rtt_ms })
}